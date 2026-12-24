use super::{CompiledFlow, VersionedPlan};
use common_flow as core;
use futures::{future::BoxFuture, stream::BoxStream, Stream, StreamExt};
use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

#[cfg(feature = "http")]
use {
    futures::{
        channel::{mpsc, oneshot},
        future::{select, Either},
        stream, SinkExt,
    },
    postman_http::{
        request::{Request, RequestOptions},
        HttpError, HttpResponse, HttpTransport,
    },
    std::sync::Mutex,
};

#[derive(Clone)]
pub struct MultiSession {
    pub inputs: core::FlowInputs,
    pub clock: Arc<dyn core::Clock>,
    pub random: Arc<dyn core::RandomProvider>,
    #[cfg(feature = "http")]
    pub request_options: RequestOptions,
    /// Opt-in for a local desktop inspector with explicit reveal. Remote/reporting
    /// hosts must leave this false; originals are never included in Debug/JSON.
    #[cfg(feature = "http")]
    pub retain_local_http_originals: bool,
    #[cfg(feature = "sql")]
    pub sql: Option<sql_flow::SqlRuntime>,
}
impl Default for MultiSession {
    fn default() -> Self {
        Self {
            inputs: Default::default(),
            clock: Arc::new(core::SystemClock::default()),
            random: Arc::new(core::SystemRandom),
            #[cfg(feature = "http")]
            request_options: Default::default(),
            #[cfg(feature = "http")]
            retain_local_http_originals: false,
            #[cfg(feature = "sql")]
            sql: None,
        }
    }
}
#[derive(Debug)]
pub enum MultiEvent {
    Kernel(core::FlowEvent),
    /// V1 events or sanitized v2 HTTP protocol events between kernel lifecycle events.
    #[cfg(feature = "http")]
    Http(http_flow::FlowEvent),
}
type ClassifiedEvent = (MultiEvent, Option<core::StepErrorKind>);

fn classify(event: MultiEvent) -> ClassifiedEvent {
    let kind = match &event {
        MultiEvent::Kernel(core::FlowEvent::StepFailed { failure }) => Some(failure.kind),
        _ => None,
    };
    (event, kind)
}

pub struct MultiRun<'a> {
    events: BoxStream<'a, Result<ClassifiedEvent, String>>,
    token: Option<core::CancellationToken>,
    #[cfg(feature = "http")]
    inspector: Arc<Mutex<http_flow::protocol::HttpInspector>>,
}
#[cfg(feature = "http")]
impl CompiledFlow {
    /// Identify the first missing declaration before starting execution. Observe
    /// all other bindings so even a preflight diagnostic can redact echoed values.
    pub fn inspect_run_inputs(
        &self,
        inputs: &core::FlowInputs,
        inspector: &mut http_flow::protocol::HttpInspector,
    ) -> Option<(usize, &str)> {
        let mut missing = None;
        match &self.plan {
            VersionedPlan::Legacy(plan) => {
                for (index, spec) in plan.inputs().iter().enumerate() {
                    let provided = inputs.get(&spec.name);
                    let value = provided.map(core::FlowValue::to_legacy_json);
                    if let Some(value) = value.as_ref().or(spec.default.as_ref()) {
                        inspector.observe(
                            value,
                            spec.sensitive
                                || core::sensitive_name(&spec.name)
                                || provided.is_some_and(core::FlowValue::is_sensitive),
                        );
                    } else {
                        missing.get_or_insert((index, spec.name.as_str()));
                    }
                }
            }
            VersionedPlan::Multi { plan, .. } => {
                for (index, spec) in plan.inputs().iter().enumerate() {
                    if let Some(value) = inputs.get(&spec.name).or(spec.default.as_ref()) {
                        inspector.observe(
                            &super::http::wire_value(value),
                            spec.sensitive
                                || core::sensitive_name(&spec.name)
                                || value.is_sensitive(),
                        );
                    } else {
                        missing.get_or_insert((index, spec.name.as_str()));
                    }
                }
            }
        }
        missing
    }
}

impl MultiRun<'_> {
    /// Like StreamExt::next, with the failure kind for a v1 StepFinished or
    /// v2 StepFailed. A loop propagating a child failure may have no kind of its own.
    pub async fn next_with_failure_kind(&mut self) -> Option<Result<ClassifiedEvent, String>> {
        self.events.next().await
    }

    /// Classify kernel outputs against credentials observed in HTTP exchanges during this run.
    #[cfg(feature = "http")]
    pub fn is_sensitive_output(&self, name: &str, value: &serde_json::Value) -> bool {
        self.inspector
            .lock()
            .expect("HTTP inspection")
            .is_sensitive(name, value)
    }

    pub fn cancellation_token(&self) -> Option<core::CancellationToken> {
        self.token.clone()
    }
}
impl Stream for MultiRun<'_> {
    type Item = Result<MultiEvent, String>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events
            .as_mut()
            .poll_next(cx)
            .map(|next| next.map(|result| result.map(|(event, _)| event)))
    }
}

struct Hooks {
    #[cfg(feature = "sql")]
    sql: Option<sql_flow::SqlRuntime>,
    #[cfg(feature = "http")]
    http: HttpSession,
}
impl core::RunHooks for Hooks {
    #[cfg(feature = "http")]
    fn on_inspection_context(
        &self,
        inputs: &core::FlowInputs,
        outputs: &std::collections::BTreeMap<(String, String), core::FlowValue>,
    ) {
        let mut inspector = self.http.inspector.lock().expect("HTTP inspection");
        for value in inputs
            .values()
            .chain(outputs.values())
            .filter(|v| v.is_sensitive())
        {
            inspector.observe(&super::http::wire_value(value), true);
        }
    }
    fn on_run_start<'a>(
        &'a self,
        _resources: &'a mut core::ResourceBag,
    ) -> BoxFuture<'a, Result<(), core::StepError>> {
        Box::pin(async move {
            #[cfg(feature = "http")]
            _resources.insert(self.http.clone());
            #[cfg(feature = "sql")]
            if let Some(sql) = &self.sql {
                sql.on_run_start(_resources).await?;
            }
            Ok(())
        })
    }
    #[cfg(feature = "sql")]
    fn on_run_finish<'a>(
        &'a self,
        outcome: core::RunOutcome,
        resources: &'a mut core::ResourceBag,
    ) -> BoxFuture<'a, Result<(), core::StepError>> {
        Box::pin(async move {
            if let Some(sql) = &self.sql {
                sql.on_run_finish(outcome, resources).await?;
            }
            Ok(())
        })
    }
}

fn start(
    session: MultiSession,
    plan: core::FlowPlan,
    #[cfg(feature = "sql")] datasources: &sql_flow::SqlCompileCatalog,
    #[cfg(feature = "http")] http: HttpSession,
) -> Result<core::RunStream, String> {
    #[cfg(feature = "sql")]
    if !datasources.profiles.is_empty() {
        let runtime = session
            .sql
            .as_ref()
            .ok_or("flow requires configured datasources")?;
        super::sql::validate_datasource_catalog(datasources, &runtime.catalog())
            .map_err(|e| e.to_string())?;
    }
    let hooks = Hooks {
        #[cfg(feature = "sql")]
        sql: session.sql,
        #[cfg(feature = "http")]
        http,
    };
    core::execute_flow(
        plan,
        core::FlowSessionEnvironment {
            inputs: session.inputs,
            clock: session.clock,
            random: session.random,
            hooks: Arc::new(hooks),
            normalize_durations: false,
        },
    )
    .map_err(|e| e.to_string())
}

#[cfg(not(feature = "http"))]
pub fn execute_document(
    compiled: CompiledFlow,
    session: MultiSession,
) -> Result<MultiRun<'static>, String> {
    let VersionedPlan::Multi {
        plan,
        #[cfg(feature = "sql")]
        datasources,
    } = compiled.plan;
    let kernel = start(
        session,
        plan,
        #[cfg(feature = "sql")]
        &datasources,
    )?;
    Ok(MultiRun {
        token: Some(kernel.cancellation_token()),
        events: Box::pin(kernel.map(|e| Ok(classify(MultiEvent::Kernel(e))))),
    })
}

#[cfg(feature = "http")]
enum Operation {
    Event(http_flow::FlowEvent),
    Request(
        Request,
        RequestOptions,
        oneshot::Sender<Result<HttpResponse, HttpError>>,
    ),
}
#[cfg(feature = "http")]
#[derive(Clone)]
pub(super) struct HttpSession {
    tx: mpsc::Sender<Operation>,
    pub options: RequestOptions,
    pub inspector: Arc<Mutex<http_flow::protocol::HttpInspector>>,
    pub retain_local_originals: bool,
}
#[cfg(feature = "http")]
impl core::RunResource for HttpSession {
    fn on_run_drop(&mut self) {}
}
#[cfg(feature = "http")]
impl HttpSession {
    pub async fn emit(&mut self, event: http_flow::FlowEvent) -> Result<(), core::StepError> {
        self.tx
            .send(Operation::Event(event))
            .await
            .map_err(|_| core::StepError::cancelled())
    }
    pub async fn request(
        &mut self,
        request: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Operation::Request(request, options, tx))
            .await
            .map_err(|_| HttpError::Cancelled)?;
        rx.await.unwrap_or(Err(HttpError::Cancelled))
    }
}

/// Poll HTTP and kernel futures in the caller's task. Dropping the stream drops both
/// the borrowed transport future and the kernel's transaction guards synchronously.
#[cfg(feature = "http")]
pub fn execute_document<'a, T: HttpTransport + 'a>(
    compiled: CompiledFlow,
    transport: T,
    session: MultiSession,
) -> Result<MultiRun<'a>, String> {
    match compiled.plan {
        VersionedPlan::Legacy(plan) => {
            let mut inputs = http_flow::FlowInputs::new();
            for (name, value) in session.inputs {
                if value.is_sensitive() {
                    inputs.insert_sensitive(name, value.to_legacy_json());
                } else {
                    inputs.insert(name, value.to_legacy_json());
                }
            }
            let env = http_flow::FlowSessionEnvironment::new(inputs)
                .with_request_options(session.request_options);
            let inspector = Arc::new(Mutex::new(http_flow::protocol::HttpInspector::default()));
            let (token, events) = http_flow::protocol::execute_flow_with_inspector(
                plan,
                transport,
                env,
                inspector.clone(),
            )
            .map_err(|e| e.to_string())?;
            Ok(MultiRun {
                token: Some(token),
                inspector,
                events: Box::pin(events.map(|r| {
                    r.map(|(event, kind)| (MultiEvent::Http(event), kind))
                        .map_err(|e| e.to_string())
                })),
            })
        }
        VersionedPlan::Multi {
            plan,
            #[cfg(feature = "sql")]
            datasources,
        } => {
            let (tx, rx) = mpsc::channel(0);
            let http = HttpSession {
                retain_local_originals: session.retain_local_http_originals,
                tx,
                options: session.request_options,
                inspector: Default::default(),
            };
            let inspector = http.inspector.clone();
            let kernel = start(
                session,
                plan,
                #[cfg(feature = "sql")]
                &datasources,
                http,
            )?;
            let token = Some(kernel.cancellation_token());
            let events = stream::unfold(
                (kernel, rx, transport),
                |(mut kernel, mut rx, transport)| async move {
                    let event = loop {
                        match select(kernel.next(), rx.next()).await {
                            Either::Left((event, _)) => break MultiEvent::Kernel(event?),
                            Either::Right((Some(Operation::Event(event)), _)) => {
                                break MultiEvent::Http(event)
                            }
                            Either::Right((None, _)) => {
                                break MultiEvent::Kernel(kernel.next().await?)
                            }
                            Either::Right((
                                Some(Operation::Request(request, options, reply)),
                                _,
                            )) => {
                                // Deadlines and explicit cancellation continue to progress during transport I/O.
                                match select(
                                    Box::pin(transport.execute(request, options)),
                                    kernel.next(),
                                )
                                .await
                                {
                                    Either::Left((result, _)) => {
                                        let _ = reply.send(result);
                                    }
                                    Either::Right((event, _)) => break MultiEvent::Kernel(event?),
                                }
                            }
                        }
                    };
                    Some((Ok(classify(event)), (kernel, rx, transport)))
                },
            );
            Ok(MultiRun {
                events: Box::pin(events),
                token,
                inspector,
            })
        }
    }
}
