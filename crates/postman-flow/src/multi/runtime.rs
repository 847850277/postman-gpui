use super::CompiledFlow;
use common_flow as core;
use futures::{future::BoxFuture, Stream, StreamExt};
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
    /// Sanitized HTTP protocol events between kernel lifecycle events.
    #[cfg(feature = "http")]
    Http(http_flow::HttpEvent),
}
// A fresh attachment point per run, even when sessions share SQL pools.
// The kernel freezes attachment before calling the start hooks.
#[cfg(feature = "sql")]
#[derive(Default)]
pub(super) struct SqlObserverSlot {
    pub(super) observer: std::sync::OnceLock<Arc<dyn sql_flow::SqlObserver>>,
    pub(super) control: Arc<sql_flow::SqlControl>,
}

pub struct MultiRun<'a> {
    pub(super) observer: core::observation::ObserverHandle,
    #[cfg(feature = "sql")]
    pub(super) sql_observer: Arc<SqlObserverSlot>,
    #[cfg(feature = "sql")]
    standalone_observers: bool,
    events: Pin<Box<dyn Stream<Item = Result<MultiEvent, String>> + Send + 'a>>,
    token: core::CancellationToken,
    #[cfg(feature = "http")]
    inspector: Arc<Mutex<http_flow::protocol::HttpInspector>>,
}
impl MultiRun<'_> {
    /// Classify kernel outputs against credentials observed in HTTP exchanges during this run.
    #[cfg(feature = "http")]
    pub fn is_sensitive_output(&self, name: &str, value: &serde_json::Value) -> bool {
        self.inspector
            .lock()
            .expect("HTTP inspection")
            .is_sensitive(name, value)
    }

    /// Revision of the run-local credential set, including stripped URL credentials.
    #[cfg(feature = "http")]
    pub fn credential_revision(&self) -> u64 {
        self.inspector
            .lock()
            .expect("HTTP inspection")
            .credential_revision()
    }

    /// Read-only classifier for a local inspector. It shares only the credential
    /// registry, never execution state, the transport or inspection originals.
    #[cfg(feature = "http")]
    pub fn credential_filter(&self) -> http_flow::protocol::HttpInspector {
        let registry = self.inspector.clone();
        http_flow::protocol::HttpInspector::with_host_secrets(move |value| {
            registry
                .lock()
                .expect("HTTP inspection")
                .is_sensitive("", &value.to_json())
        })
    }

    pub fn cancellation_token(&self) -> core::CancellationToken {
        self.token.clone()
    }
}
impl Stream for MultiRun<'_> {
    type Item = Result<MultiEvent, String>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // An attached trace forwards decisions itself. Standalone SQL
        // observers need the same evidence even with tracing disabled.
        #[cfg(feature = "sql")]
        if std::mem::take(&mut self.standalone_observers)
            && self.sql_observer.observer.get().is_none()
        {
            self.observer.attach(self.sql_observer.control.clone());
        }
        #[cfg_attr(not(feature = "http"), allow(unused_mut))]
        let mut event = self.events.as_mut().poll_next(cx);
        // Final expressions can introduce credentials absent from all earlier
        // bindings. Discover them before any host or Debug consumer inspects
        // sibling outputs or report labels.
        #[cfg(feature = "http")]
        if let Poll::Ready(Some(Ok(MultiEvent::Kernel(core::FlowEvent::FlowFinished { report })))) =
            &mut event
        {
            let mut inspector = self.inspector.lock().expect("HTTP inspection");
            for (name, value) in report.outputs.iter().filter(|(_, v)| v.is_sensitive()) {
                super::http::observe_flow_value(&mut inspector, name, value);
            }
            for (name, value) in &mut report.outputs {
                if !value.is_sensitive() && inspector.is_sensitive(name, &value.to_json()) {
                    *value = value.clone().sensitive();
                }
            }
        }
        event
    }
}

struct Hooks {
    #[cfg(feature = "sql")]
    sql_observer: Arc<SqlObserverSlot>,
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
        for (name, value) in inputs
            .iter()
            .chain(outputs.iter().map(|((_, name), value)| (name, value)))
            .filter(|(_, v)| v.is_sensitive())
        {
            super::http::observe_flow_value(&mut inspector, name, value);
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
                if let Some(observer) = self.sql_observer.observer.get() {
                    sql.clone()
                        .with_observer(observer.clone())
                        .on_run_start(_resources)
                        .await?;
                } else {
                    sql.on_run_start(_resources).await?;
                }
            }
            Ok(())
        })
    }
    #[cfg(feature = "sql")]
    fn on_run_finish_with_failures<'a>(
        &'a self,
        outcome: core::RunOutcome,
        run_failure_count: usize,
        resources: &'a mut core::ResourceBag,
    ) -> BoxFuture<'a, Result<(), core::StepError>> {
        Box::pin(async move {
            if let Some(sql) = &self.sql {
                sql.on_run_finish_with_failures(outcome, run_failure_count, resources)
                    .await?;
            }
            Ok(())
        })
    }
}

fn start(
    session: MultiSession,
    plan: core::FlowPlan,
    #[cfg(feature = "sql")] datasources: &sql_flow::SqlCompileCatalog,
    #[cfg(feature = "sql")] sql_observer: &Arc<SqlObserverSlot>,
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
    #[cfg(feature = "sql")]
    let sql = session
        .sql
        .map(|runtime| runtime.with_control(sql_observer.control.clone()));
    #[cfg(all(feature = "sql", feature = "http"))]
    let sql = sql.map(|runtime| {
        let inspector = http.inspector.clone();
        runtime.with_observation_secret_matcher(move |value| {
            inspector
                .lock()
                .expect("HTTP inspection")
                .is_sensitive("", &value.to_json())
        })
    });
    let hooks = Hooks {
        #[cfg(feature = "sql")]
        sql_observer: sql_observer.clone(),
        #[cfg(feature = "sql")]
        sql,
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
    #[cfg(feature = "sql")]
    let sql_observer = Arc::new(SqlObserverSlot::default());
    #[cfg(feature = "sql")]
    let standalone_observers = session
        .sql
        .as_ref()
        .is_some_and(sql_flow::SqlRuntime::has_observers);
    let kernel = start(
        session,
        compiled.plan,
        #[cfg(feature = "sql")]
        &compiled.datasources,
        #[cfg(feature = "sql")]
        &sql_observer,
    )?;
    Ok(MultiRun {
        #[cfg(feature = "sql")]
        sql_observer,
        #[cfg(feature = "sql")]
        standalone_observers,
        observer: kernel.observer_handle(),
        token: kernel.cancellation_token(),
        events: Box::pin(kernel.map(|e| Ok(MultiEvent::Kernel(e)))),
    })
}

#[cfg(feature = "http")]
enum Operation {
    Event(http_flow::HttpEvent),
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
    pub async fn emit(&mut self, event: http_flow::HttpEvent) -> Result<(), core::StepError> {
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
    #[cfg(feature = "sql")]
    let host_secret = {
        let sql = session.sql.clone();
        move |value: &core::FlowValue| sql.as_ref().is_some_and(|sql| sql.contains_secret(value))
    };
    #[cfg(not(feature = "sql"))]
    let host_secret = |_: &core::FlowValue| false;
    let (tx, rx) = mpsc::channel(0);
    let http = HttpSession {
        retain_local_originals: session.retain_local_http_originals,
        tx,
        options: session.request_options,
        inspector: Arc::new(Mutex::new(
            http_flow::protocol::HttpInspector::with_host_secrets(host_secret),
        )),
    };
    let inspector = http.inspector.clone();
    #[cfg(feature = "sql")]
    let sql_observer = Arc::new(SqlObserverSlot::default());
    #[cfg(feature = "sql")]
    let standalone_observers = session
        .sql
        .as_ref()
        .is_some_and(sql_flow::SqlRuntime::has_observers);
    let kernel = start(
        session,
        compiled.plan,
        #[cfg(feature = "sql")]
        &compiled.datasources,
        #[cfg(feature = "sql")]
        &sql_observer,
        http,
    )?;
    let observer = kernel.observer_handle();
    let token = kernel.cancellation_token();
    let events = stream::unfold(
        (kernel, rx, transport),
        |(mut kernel, mut rx, transport)| async move {
            let event = loop {
                match select(kernel.next(), rx.next()).await {
                    Either::Left((event, _)) => break MultiEvent::Kernel(event?),
                    Either::Right((Some(Operation::Event(event)), _)) => {
                        break MultiEvent::Http(event)
                    }
                    Either::Right((None, _)) => break MultiEvent::Kernel(kernel.next().await?),
                    Either::Right((Some(Operation::Request(request, options, reply)), _)) => {
                        // Deadlines and explicit cancellation continue to progress during transport I/O.
                        match select(Box::pin(transport.execute(request, options)), kernel.next())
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
            Some((Ok(event), (kernel, rx, transport)))
        },
    );
    Ok(MultiRun {
        #[cfg(feature = "sql")]
        sql_observer,
        #[cfg(feature = "sql")]
        standalone_observers,
        observer,
        events: Box::pin(events),
        token,
        inspector,
    })
}
