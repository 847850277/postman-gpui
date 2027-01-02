//! HTTP protocol execution and projection of kernel events onto the stable v1 event API.
//! The transport bridge is polled in the caller's task, including borrowed transports.
use crate::{
    lower::HttpDomain,
    plan::{CompiledCheck, CompiledExport, CompiledStepAction, HttpStepPlan},
    *,
};
use common_flow as core;
pub use core::is_builtin_variable;
use futures::{
    channel::{mpsc, oneshot},
    future::{select, BoxFuture, Either},
    stream, SinkExt, Stream, StreamExt,
};
use postman_http::{
    request::{Request, RequestBody, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Default)]
pub struct FlowSessionEnvironment {
    pub inputs: FlowInputs,
    pub request_options: RequestOptions,
}
impl FlowSessionEnvironment {
    pub fn new(inputs: FlowInputs) -> Self {
        Self {
            inputs,
            request_options: RequestOptions::default(),
        }
    }
    pub fn with_request_options(mut self, request_options: RequestOptions) -> Self {
        self.request_options = request_options;
        self
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    InvariantViolation(String),
    InvalidInputs(String),
}
impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvariantViolation(s) => write!(f, "Flow invariant violation: {s}"),
            Self::InvalidInputs(s) => write!(f, "invalid Flow inputs: {s}"),
        }
    }
}
impl std::error::Error for FlowError {}

enum Operation {
    Event(FlowEvent),
    Request {
        request: Request,
        options: RequestOptions,
        reply: oneshot::Sender<Result<HttpResponse, HttpError>>,
    },
}
#[derive(Clone)]
struct Session {
    sender: mpsc::Sender<Operation>,
    inspection: Arc<Mutex<crate::inspection::Redactor>>,
    host_secret: Arc<crate::inspection::HostSecret>,
    options: RequestOptions,
    scope: Arc<Mutex<Vec<(String, core::FlowValue)>>>,
}
impl core::RunResource for Session {
    fn on_run_drop(&mut self) {}
}
impl core::RunHooks for Session {
    fn on_inspection_context(
        &self,
        inputs: &core::FlowInputs,
        outputs: &BTreeMap<(String, String), core::FlowValue>,
    ) {
        *self.scope.lock().expect("inspection scope lock") = inputs
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .chain(
                outputs
                    .iter()
                    .map(|((_, name), value)| (name.clone(), value.clone())),
            )
            .collect();
    }

    fn on_run_start<'a>(
        &'a self,
        bag: &'a mut core::ResourceBag,
    ) -> BoxFuture<'a, Result<(), core::StepError>> {
        Box::pin(async move {
            bag.insert(self.clone());
            Ok(())
        })
    }
}
impl Session {
    fn contains_host_secret(&self, text: &str) -> bool {
        (self.host_secret)(&core::FlowValue::from(text))
            // HTTP bodies can echo a credential with JSON escapes.
            || (text.contains('\\') && serde_json::from_str(text).is_ok_and(|json| {
                (self.host_secret)(&core::FlowValue::from_legacy_json(json))
            }))
    }

    fn redact(&self, cx: &core::StepContext<'_>, text: &str) -> String {
        if self.contains_host_secret(text) {
            "[REDACTED]".into()
        } else {
            cx.redact(text)
        }
    }

    fn inspect_value(&self, name: &str, value: &Value, sensitive: bool) -> InspectionValue {
        let mut inspection = self.inspection.lock().expect("inspection lock").clone();
        for (name, value) in self.scope.lock().expect("inspection scope lock").iter() {
            let raw = value.to_legacy_json();
            if value.is_legacy_sensitive() || crate::inspection::sensitive_name(name) {
                inspection.remember(&raw);
            }
            inspection.discover(&raw);
        }
        inspection.inspect(name, value, sensitive)
    }

    async fn emit(&mut self, event: FlowEvent) {
        let _ = self.sender.send(Operation::Event(event)).await;
    }
    async fn request(
        &mut self,
        request: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let (reply, receive) = oneshot::channel();
        self.sender
            .send(Operation::Request {
                request,
                options,
                reply,
            })
            .await
            .map_err(|_| HttpError::Cancelled)?;
        receive.await.unwrap_or(Err(HttpError::Cancelled))
    }
}

/// Bind inputs before I/O and return a lazy stream. Drop cancels the kernel and any pending transport.
/// The transport need not be `'static`; the run owns it without spawning a background task.
pub fn execute_flow<T: HttpTransport>(
    plan: FlowPlan,
    http_transport: T,
    session_environment: FlowSessionEnvironment,
) -> Result<impl Stream<Item = Result<FlowEvent, FlowError>> + Send, FlowError> {
    execute_flow_with_cancellation(plan, http_transport, session_environment)
        .map(|(_, events)| events)
}

/// Return the same lazy v1 event stream together with its kernel cancellation token.
pub fn execute_flow_with_cancellation<T: HttpTransport>(
    plan: FlowPlan,
    http_transport: T,
    session_environment: FlowSessionEnvironment,
) -> Result<
    (
        core::CancellationToken,
        impl Stream<Item = Result<FlowEvent, FlowError>> + Send,
    ),
    FlowError,
> {
    execute_flow_with_host_secrets(plan, http_transport, session_environment, |_| false)
}

/// Run a v1 plan with an additional host credential check for HTTP snapshots,
/// reports and tracing. Credentials stay outside the plan and its declared inputs.
pub fn execute_flow_with_host_secrets<T: HttpTransport>(
    plan: FlowPlan,
    http_transport: T,
    session_environment: FlowSessionEnvironment,
    host_secret: impl Fn(&core::FlowValue) -> bool + Send + Sync + 'static,
) -> Result<
    (
        core::CancellationToken,
        impl Stream<Item = Result<FlowEvent, FlowError>> + Send,
    ),
    FlowError,
> {
    execute_flow_with_metadata(plan, http_transport, session_environment, host_secret, None)
}

/// Optional side channel for hosts that need the kernel outcome before the
/// stable v1 projection reduces it to a success flag. Use one per run.
#[derive(Clone, Default)]
pub struct RunMetadata {
    outcome: Arc<OnceLock<core::RunOutcome>>,
    observer: Arc<OnceLock<core::observation::ObserverHandle>>,
}

impl RunMetadata {
    /// Available after stream construction, before polling the v1 projection.
    pub fn observer_handle(&self) -> Option<core::observation::ObserverHandle> {
        self.observer.get().cloned()
    }

    /// Available when the stream yields its terminal item.
    pub fn outcome(&self) -> Option<core::RunOutcome> {
        self.outcome.get().copied()
    }
}

/// Same stream and cancellation semantics as [`execute_flow_with_host_secrets`].
/// Pass a clone of the run's metadata to observe completion without a callback.
pub fn execute_flow_with_metadata<T: HttpTransport>(
    plan: FlowPlan,
    http_transport: T,
    session_environment: FlowSessionEnvironment,
    host_secret: impl Fn(&core::FlowValue) -> bool + Send + Sync + 'static,
    run_metadata: Option<RunMetadata>,
) -> Result<
    (
        core::CancellationToken,
        impl Stream<Item = Result<FlowEvent, FlowError>> + Send,
    ),
    FlowError,
> {
    let host_secret = Arc::new(host_secret);
    let mut inspection = crate::inspection::Redactor::with_host_secret(host_secret.clone());
    let mut inputs = core::FlowInputs::new();
    for name in session_environment.inputs.values.keys() {
        if !plan.inputs.iter().any(|v| &v.name == name) {
            return Err(FlowError::InvalidInputs(format!(
                "input `{name}` is not declared by the plan"
            )));
        }
    }
    for input in &plan.inputs {
        let value = session_environment
            .inputs
            .get(&input.name)
            .cloned()
            .or_else(|| input.default.clone())
            .ok_or_else(|| {
                FlowError::InvalidInputs(format!("required input `{}` is missing", input.name))
            })?;
        let sensitive =
            input.sensitive || session_environment.inputs.sensitive.contains(&input.name);
        if sensitive || crate::inspection::sensitive_name(&input.name) {
            inspection.remember(&value);
        }
        inspection.discover(&value);
        let mut value = core::FlowValue::from_legacy_json(value);
        if sensitive {
            value = value.sensitive();
        }
        inputs.insert(input.name.clone(), value);
    }
    let (sender, receiver) = mpsc::channel(0);
    let session = Session {
        sender,
        host_secret,
        inspection: Arc::new(Mutex::new(inspection)),
        options: session_environment.request_options,
        scope: Default::default(),
    };
    let kernel = core::execute_flow(
        plan.kernel.clone(),
        core::FlowSessionEnvironment {
            inputs,
            hooks: Arc::new(session.clone()),
            ..Default::default()
        },
    )
    .map_err(|e| FlowError::InvalidInputs(e.to_string()))?;
    if let Some(metadata) = &run_metadata {
        let _ = metadata.observer.set(kernel.observer_handle());
    }
    let mut metadata = BTreeMap::new();
    fn visit(steps: &[HttpStepPlan], result: &mut BTreeMap<String, (String, bool)>) {
        for s in steps {
            result.insert(
                s.id.clone(),
                (
                    s.name.clone(),
                    matches!(s.action, CompiledStepAction::Http { .. }),
                ),
            );
            match &s.action {
                CompiledStepAction::ForEach(l) => visit(&l.steps, result),
                CompiledStepAction::RepeatUntil(l) => visit(&l.steps, result),
                _ => {}
            }
        }
    }
    visit(&plan.steps, &mut metadata);
    let token = kernel.cancellation_token();
    let state = Pump {
        kernel,
        run_metadata,
        receiver,
        transport: http_transport,
        session,
        metadata,
        errors: BTreeMap::new(),
        total_steps: plan.step_count(),
        finished: false,
    };
    let events = stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        loop {
            let event = match select(state.kernel.next(), state.receiver.next()).await {
                Either::Left((event, _)) => event?,
                Either::Right((Some(Operation::Event(event)), _)) => {
                    return Some((Ok(event), state))
                }
                Either::Right((
                    Some(Operation::Request {
                        request,
                        options,
                        reply,
                    }),
                    _,
                )) => {
                    // Keep polling the kernel deadline while transport is pending. The losing
                    // future is dropped synchronously; no task can outlive the owning stream.
                    match select(
                        Box::pin(state.transport.execute(request, options)),
                        state.kernel.next(),
                    )
                    .await
                    {
                        Either::Left((response, _)) => {
                            let _ = reply.send(response);
                            continue;
                        }
                        Either::Right((event, _)) => event?,
                    }
                }
                Either::Right((None, _)) => state.kernel.next().await?,
            };
            if let Some(event) = state.project(event) {
                return Some((event, state));
            }
        }
    });
    Ok((token, events))
}
struct Pump<T> {
    kernel: core::RunStream,
    run_metadata: Option<RunMetadata>,
    receiver: mpsc::Receiver<Operation>,
    transport: T,
    session: Session,
    metadata: BTreeMap<String, (String, bool)>,
    errors: BTreeMap<String, String>,
    total_steps: usize,
    finished: bool,
}
impl<T> Pump<T> {
    fn project(&mut self, event: core::FlowEvent) -> Option<Result<FlowEvent, FlowError>> {
        Some(Ok(match event {
            core::FlowEvent::FlowStarted { name } => FlowEvent::FlowStarted {
                name,
                total_steps: self.total_steps,
            },
            core::FlowEvent::StepStarted { step_id } => {
                self.errors.remove(&step_id);
                FlowEvent::StepStarted {
                    name: self.metadata[&step_id].0.clone(),
                    step_id,
                }
            }
            core::FlowEvent::StepSkipped { step_id } => FlowEvent::StepSkipped {
                name: self.metadata[&step_id].0.clone(),
                step_id,
                reason: "condition evaluated to false".into(),
            },
            core::FlowEvent::StepFailed { failure } => {
                let message = if self.session.contains_host_secret(&failure.message) {
                    "[REDACTED]".into()
                } else {
                    failure.message
                };
                self.errors.insert(failure.failed_step, message);
                return None;
            }
            core::FlowEvent::StepFinished { step_id, success } => FlowEvent::StepFinished {
                outcome: if success {
                    StepOutcome::Succeeded
                } else {
                    StepOutcome::Failed {
                        message: self
                            .errors
                            .remove(&step_id)
                            .unwrap_or_else(|| "step failed".into()),
                    }
                },
                step_id,
            },
            core::FlowEvent::OutputExported {
                step_id,
                name,
                value,
            } => {
                if self.metadata[&step_id].1 {
                    return None;
                } // HTTP exports are emitted in source order by the domain.
                let value = self.session.inspect_value(
                    &name,
                    &value.to_legacy_json(),
                    value.is_legacy_sensitive() || (self.session.host_secret)(&value),
                );
                FlowEvent::OutputExported {
                    step_id,
                    name,
                    value,
                }
            }
            core::FlowEvent::LoopStarted {
                step_id,
                kind,
                limit,
            } => FlowEvent::LoopStarted {
                step_id,
                kind: match kind {
                    core::LoopKind::ForEach => LoopKind::ForEach,
                    core::LoopKind::RepeatUntil => LoopKind::RepeatUntil,
                },
                limit,
            },
            core::FlowEvent::IterationStarted { step_id, index } => {
                FlowEvent::IterationStarted { step_id, index }
            }
            core::FlowEvent::IterationFinished {
                step_id,
                index,
                failures,
            } => FlowEvent::IterationFinished {
                outcome: if failures.is_empty() {
                    StepOutcome::Succeeded
                } else {
                    StepOutcome::Failed {
                        message: if failures
                            .iter()
                            .any(|e| e.code == "ConditionFailed" && e.failed_step == step_id)
                        {
                            "condition evaluation failed".into()
                        } else {
                            "iteration failed".into()
                        },
                    }
                },
                step_id,
                index,
            },
            core::FlowEvent::LoopWaiting {
                step_id,
                index,
                interval_ms,
            } => FlowEvent::LoopWaiting {
                step_id,
                index,
                interval_ms,
            },
            core::FlowEvent::LoopFinished {
                step_id,
                total_executed,
                reason,
            } => FlowEvent::LoopFinished {
                step_id,
                total_executed,
                success: matches!(
                    reason,
                    core::LoopFinishReason::Completed | core::LoopFinishReason::ConditionMet
                ),
                reason: loop_reason(reason),
            },
            core::FlowEvent::FlowFinished { report } => {
                self.finished = true;
                if let Some(metadata) = &self.run_metadata {
                    let _ = metadata.outcome.set(report.outcome);
                }
                if let Some(error) = report
                    .failures
                    .iter()
                    .find(|e| e.origin == core::FailureOrigin::FlowOutput)
                {
                    return Some(Err(FlowError::InvariantViolation(error.message.clone())));
                }
                let success = report.outcome == core::RunOutcome::Succeeded;
                let outputs = if success {
                    report
                        .outputs
                        .into_iter()
                        .map(|(name, value)| {
                            let raw = value.to_legacy_json();
                            let sensitive =
                                value.is_legacy_sensitive() || (self.session.host_secret)(&value);
                            (
                                name.clone(),
                                FlowValue {
                                    inspection: self.session.inspect_value(&name, &raw, sensitive),
                                    value: raw,
                                    sensitive,
                                },
                            )
                        })
                        .collect()
                } else {
                    FlowOutputs::new()
                };
                FlowEvent::FlowFinished { success, outputs }
            }
            core::FlowEvent::Log { .. } => return None,
        }))
    }
}
fn loop_reason(r: core::LoopFinishReason) -> LoopFinishReason {
    match r {
        core::LoopFinishReason::Completed => LoopFinishReason::Completed,
        core::LoopFinishReason::ConditionMet => LoopFinishReason::ConditionMet,
        core::LoopFinishReason::FailureCondition => LoopFinishReason::FailureCondition,
        core::LoopFinishReason::MaxIterations => LoopFinishReason::MaxIterations,
        core::LoopFinishReason::Timeout => LoopFinishReason::Timeout,
        core::LoopFinishReason::StepFailed => LoopFinishReason::StepFailed,
        core::LoopFinishReason::Cancelled => LoopFinishReason::Cancelled,
    }
}
impl core::StepExecutor for HttpDomain {
    fn lazy_reads(&self) -> bool {
        true
    }
    fn execute<'a>(
        &'a self,
        mut cx: core::StepContext<'a>,
    ) -> BoxFuture<'a, Result<core::FlowOutputs, core::StepError>> {
        Box::pin(async move {
            let mut session = cx
                .resources
                .get_mut::<Session>()
                .expect("HTTP session installed by run hook")
                .clone();
            self.execute_http(&mut cx, &mut session).await
        })
    }
}
impl HttpDomain {
    async fn execute_http(
        &self,
        cx: &mut core::StepContext<'_>,
        session: &mut Session,
    ) -> Result<core::FlowOutputs, core::StepError> {
        let failure = |message| core::StepError::new("HttpStepFailed", message);
        let request = self.prepare(cx).map_err(failure)?;
        let snapshot = {
            let mut r = session.inspection.lock().expect("inspection lock");
            r.url(&request.url);
            r.headers(&request.headers);
            r.body(&request.body);
            if let Some(AuthTemplate::HmacSha256 { param, .. }) = &self.request.template.auth {
                if let Ok(url) = url::Url::parse(&request.url) {
                    let body = match &request.body {
                        RequestBody::UrlEncoded(v) => v.as_str(),
                        _ => "",
                    };
                    for source in [url.query().unwrap_or_default(), body] {
                        for (_, v) in url::form_urlencoded::parse(source.as_bytes())
                            .filter(|(k, _)| k == param)
                        {
                            r.remember(&Value::String(v.into_owned()));
                        }
                    }
                }
            }
            r.request(&request)
        };
        session
            .emit(FlowEvent::RequestPrepared {
                step_id: self.id.clone(),
                inspection: snapshot,
            })
            .await;
        let mut options = session.options;
        let overrides = self.request.template.options;
        if let Some(v) = overrides.timeout_ms {
            options.timeout_ms = Some(v);
        }
        if let Some(v) = overrides.redirect_policy {
            options.redirect_policy = v;
        }
        if let Some(v) = overrides.max_redirect_hops {
            options.max_redirect_hops = v;
        }
        if let Some(ms) = cx.remaining_ms {
            options.timeout_ms = Some(
                options
                    .timeout_ms
                    .filter(|v| *v > 0)
                    .map_or(ms.max(1), |v| v.min(ms.max(1))),
            );
        }
        tracing::info!(target:"postman_flow::runtime", step_id=%self.id,method=%request.method,url=%session.redact(cx, &sanitize_url_for_log(&request.url)),"executing HTTP step");
        for (name, value) in &request.headers {
            tracing::debug!(target:"postman_flow::runtime",step_id=%self.id,header=%session.redact(cx, name),value=%if redact_log_field(name) {"[REDACTED]".into()} else {session.redact(cx, value)},"request header");
        }
        if let Some(body) = request.body.as_text().filter(|v| !v.is_empty()) {
            tracing::debug!(target:"postman_flow::runtime",step_id=%self.id,body=%session.redact(cx, body),"request body");
        }
        let response = match session.request(request, options).await {
            Ok(r) => r,
            Err(error) => {
                if self
                    .checks
                    .iter()
                    .any(|c| matches!(c, CompiledCheck::Error(_)))
                {
                    let mut success = true;
                    for check in &self.checks {
                        let result = evaluate_error_check(check, &error);
                        success &= result.success;
                        session
                            .emit(FlowEvent::CheckFinished {
                                step_id: self.id.clone(),
                                check: result.description,
                                inspection: inspect_check(check, None),
                                success: result.success,
                                message: result.message.map(|m| session.redact(cx, &m)),
                            })
                            .await;
                    }
                    if success && self.exports.is_empty() {
                        return Ok(BTreeMap::new());
                    }
                }
                tracing::error!(target:"postman_flow::runtime",step_id=%self.id,error=%session.redact(cx, &error.to_string()),"HTTP step execution error");
                let mut failure = failure(error.to_string());
                failure.kind = match error {
                    HttpError::Cancelled => core::StepErrorKind::Cancelled,
                    HttpError::Timeout { .. } => core::StepErrorKind::Timeout,
                    _ => core::StepErrorKind::Failure,
                };
                return Err(failure);
            }
        };
        tracing::info!(target:"postman_flow::runtime",step_id=%self.id,status=response.status,elapsed_ms=response.elapsed_ms,"HTTP response received");
        for (name, value) in &response.headers {
            tracing::debug!(target:"postman_flow::runtime",step_id=%self.id,header=%session.redact(cx, name),value=%if redact_log_field(name) {"[REDACTED]".into()} else {session.redact(cx, value)},"response header");
        }
        if !response.body.is_empty() {
            tracing::debug!(target:"postman_flow::runtime",step_id=%self.id,body=%session.redact(cx, &response.body),"response body");
        }
        let snapshot = {
            let mut r = session.inspection.lock().expect("inspection lock");
            r.headers(&response.headers);
            if let Ok(body) = serde_json::from_str::<Value>(&response.body) {
                r.discover(&body);
            }
            for export in &self.exports {
                if export.sensitive || crate::inspection::sensitive_name(&export.name) {
                    if let Ok(v) = extract_output(export, &response) {
                        r.remember(&v);
                    }
                }
            }
            r.response(&response)
        };
        session
            .emit(FlowEvent::ResponseReceived {
                step_id: self.id.clone(),
                status: response.status,
                elapsed_ms: response.elapsed_ms,
                inspection: snapshot,
            })
            .await;
        let mut success = true;
        for (i, check) in self.checks.iter().enumerate() {
            let result = evaluate_check(check, &response, || {
                cx.resolve(&format!("check.{i}"))
                    .map(|v| v.to_legacy_json())
            });
            success &= result.success;
            session
                .emit(FlowEvent::CheckFinished {
                    step_id: self.id.clone(),
                    check: result.description,
                    inspection: inspect_check(check, Some(&response)),
                    success: result.success,
                    message: result.message.map(|m| session.redact(cx, &m)),
                })
                .await;
        }
        if !success {
            return Err(failure("one or more response checks failed".into()));
        }
        let staged = self
            .exports
            .iter()
            .map(|e| extract_output(e, &response).map(|v| (e, v)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(failure)?;
        {
            let mut r = session.inspection.lock().expect("inspection lock");
            for (e, v) in &staged {
                if e.sensitive || crate::inspection::sensitive_name(&e.name) {
                    r.remember(v);
                }
                r.discover(v);
            }
        }
        let mut outputs = core::FlowOutputs::new();
        for (export, value) in staged {
            let mut value = core::FlowValue::from_legacy_json(value);
            let sensitive = export.sensitive || (session.host_secret)(&value);
            let inspection =
                session.inspect_value(&export.name, &value.to_legacy_json(), sensitive);
            if sensitive {
                value = value.sensitive();
            }
            // The inspection includes sibling exports and credentials from the
            // exchange. A truncated preview cannot establish that a value is safe.
            let private = inspection.is_truncated() || !inspection.redacted_paths().is_empty();
            outputs.insert(export.name.clone(), value.taint_inspection(private));
            session
                .emit(FlowEvent::OutputExported {
                    step_id: self.id.clone(),
                    name: export.name.clone(),
                    value: inspection,
                })
                .await;
        }
        Ok(outputs)
    }
    fn prepare(&self, cx: &core::StepContext<'_>) -> Result<Request, String> {
        let text = |name: &str| cx.resolve(name).map(|v| v.legacy_text());
        let url = text("url")?;
        if url.trim().is_empty() {
            return Err("rendered request URL is empty".into());
        }
        let mut request = Request::new(self.request.template.method, url);
        for i in 0..self.request.template.headers.len() {
            request.add_header(
                text(&format!("header.{i}.name"))?,
                text(&format!("header.{i}.value"))?,
            );
        }
        request.body = match &self.request.template.body {
            BodyTemplate::None => RequestBody::None,
            BodyTemplate::Json(_) => RequestBody::Json(text("body")?),
            BodyTemplate::JsonValue(_) => {
                RequestBody::Json(cx.resolve("body")?.to_legacy_json().to_string())
            }
            BodyTemplate::Raw(_) => RequestBody::Raw(text("body")?),
            BodyTemplate::UrlEncoded(_) => RequestBody::UrlEncoded(text("body")?),
            BodyTemplate::File(_) => RequestBody::File(text("body")?.into()),
        };
        if let RequestBody::Json(v) = &request.body {
            serde_json::from_str::<Value>(v)
                .map_err(|e| format!("rendered JSON request body is invalid: {e}"))?;
        }
        if let Some(AuthTemplate::HmacSha256 { param, .. }) = &self.request.template.auth {
            sign_request(&mut request, &text("secret")?, param)?;
        }
        Ok(request)
    }
}
pub fn sign_request(request: &mut Request, secret: &str, param: &str) -> Result<(), String> {
    crate::model::validate_signature_param(param)?;
    let mut url =
        url::Url::parse(&request.url).map_err(|error| format!("invalid signing URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("signing requires an absolute HTTP(S) URL".into());
    }
    // The transport uses the same URL serialization. Do not decode/re-encode query pairs,
    // reorder parameters or include a fragment, which is never sent over HTTP.
    url.set_fragment(None);
    let body = match &request.body {
        RequestBody::None => "",
        RequestBody::UrlEncoded(body) => body.as_str(),
        _ => return Err("hmac_sha256 requires an empty or url_encoded body".into()),
    };
    if url.query_pairs().any(|(name, _)| name == param)
        || url::form_urlencoded::parse(body.as_bytes()).any(|(name, _)| name == param)
    {
        return Err("request already contains the configured signature parameter".into());
    }
    // Binance-style totalParams is query + form body, with no added separator.
    let payload = format!("{}{body}", url.query().unwrap_or(""));
    let signature = compute_hmac_sha256(secret, &payload);
    if let RequestBody::UrlEncoded(body) = &mut request.body {
        if !body.is_empty() {
            body.push('&');
        }
        body.push_str(&format!("{param}={signature}"));
        if !request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            request.add_header("Content-Type", "application/x-www-form-urlencoded");
        }
    } else {
        let query = match url.query() {
            Some(query) if !query.is_empty() => format!("{query}&{param}={signature}"),
            _ => format!("{param}={signature}"),
        };
        url.set_query(Some(&query));
    }
    request.url = url.to_string();
    Ok(())
}

pub struct CheckResult {
    pub description: String,
    pub success: bool,
    pub message: Option<String>,
}

pub fn inspect_check<J, T>(check: &CompiledCheck<J, T>, response: Option<&HttpResponse>) -> String {
    match check {
        CompiledCheck::Status(expected) => response.map_or_else(
            || format!("HTTP status · Expected {expected} · Response unavailable"),
            |r| format!("HTTP status · Expected {expected} · Actual {}", r.status),
        ),
        CompiledCheck::Redirects(expected) => response.map_or_else(
            || format!("Redirect count · Expected {expected} · Response unavailable"),
            |r| {
                format!(
                    "Redirect count · Expected {expected} · Actual {}",
                    r.redirect_chain
                        .iter()
                        .filter(|h| (300..400).contains(&h.status) && h.location.is_some())
                        .count()
                )
            },
        ),
        CompiledCheck::HeaderExists { .. } => "Header exists".into(),
        CompiledCheck::HeaderContains { .. } => "Header contains expected value".into(),
        CompiledCheck::BodyContains { .. } => "Body contains expected value".into(),
        CompiledCheck::JsonValue { .. } => "JSON value equals expected value".into(),
        CompiledCheck::Error(expected) => format!(
            "Transport error · Expected {}{}",
            expected_error_name(*expected),
            if response.is_some() {
                " · Received HTTP response"
            } else {
                ""
            }
        ),
    }
}

pub fn evaluate_check<J, T>(
    check: &CompiledCheck<J, T>,
    response: &HttpResponse,
    expected: impl Fn() -> Result<Value, String>,
) -> CheckResult {
    match check {
        CompiledCheck::Status(expected) => {
            let success = response.status == *expected;
            CheckResult {
                description: format!("status == {expected}"),
                success,
                message: (!success).then(|| {
                    format!(
                        "response status was {}, expected {expected}",
                        response.status
                    )
                }),
            }
        }
        CompiledCheck::Redirects(expected) => {
            let count = response
                .redirect_chain
                .iter()
                .filter(|hop| (300..400).contains(&hop.status) && hop.location.is_some())
                .count();
            let success = count == *expected;
            CheckResult {
                description: format!("redirects == {expected}"),
                success,
                message: (!success)
                    .then(|| format!("response redirect count was {count}, expected {expected}")),
            }
        }
        CompiledCheck::HeaderExists { name } => {
            let success = response
                .headers
                .iter()
                .any(|(actual_name, _)| actual_name.eq_ignore_ascii_case(name));
            CheckResult {
                description: format!("header \"{name}\" exists"),
                success,
                message: (!success).then(|| format!("response header \"{name}\" was not present")),
            }
        }
        CompiledCheck::HeaderContains { name, .. } => {
            let description = format!("header \"{name}\" contains expected value");
            let outcome = (|| {
                let expected = value_as_text(&expected()?);
                let matches = response.headers.iter().any(|(actual_name, value)| {
                    actual_name.eq_ignore_ascii_case(name) && value.contains(&expected)
                });
                if matches {
                    Ok(())
                } else {
                    Err("response header did not contain the expected value".to_owned())
                }
            })();
            CheckResult {
                description,
                success: outcome.is_ok(),
                message: outcome.err(),
            }
        }
        CompiledCheck::BodyContains { .. } => {
            let description = "body contains expected value".to_owned();
            let outcome = (|| {
                let expected = value_as_text(&expected()?);
                if response.body.contains(&expected) {
                    Ok(())
                } else {
                    Err("response body did not contain the expected value".to_owned())
                }
            })();
            CheckResult {
                description,
                success: outcome.is_ok(),
                message: outcome.err(),
            }
        }
        CompiledCheck::Error(expected) => CheckResult {
            description: format!("error == {}", expected_error_name(*expected)),
            success: false,
            message: Some("request completed without the expected transport error".to_owned()),
        },
        CompiledCheck::JsonValue { path, .. } => evaluate_json_check(path, response, || {
            let expected = expected()?;
            Ok(move |actual: &Value| actual == &expected)
        }),
    }
}

/// Resolve a JSONPath check using the host's value comparison semantics.
pub fn evaluate_json_check<C: FnOnce(&Value) -> bool>(
    path: &crate::json_path::JsonPath,
    response: &HttpResponse,
    comparison: impl FnOnce() -> Result<C, String>,
) -> CheckResult {
    let description = format!("jsonpath {:?} == expected value", path.source());
    let outcome = (|| {
        let compare = comparison()?;
        let body = serde_json::from_str::<Value>(&response.body)
            .map_err(|_| "response body is not valid JSON".to_owned())?;
        let actual = path.resolve(&body)?;
        if compare(actual) {
            Ok(())
        } else {
            Err("JSONPath value did not equal the expected value".to_owned())
        }
    })();
    CheckResult {
        description,
        success: outcome.is_ok(),
        message: outcome.err(),
    }
}

pub fn evaluate_error_check<J, T>(check: &CompiledCheck<J, T>, error: &HttpError) -> CheckResult {
    match check {
        CompiledCheck::Error(expected) => {
            let success = expected_error_matches(*expected, error);
            CheckResult {
                description: format!("error == {}", expected_error_name(*expected)),
                success,
                message: (!success).then(|| {
                    "transport error kind did not equal the expected error kind".to_owned()
                }),
            }
        }
        check => CheckResult {
            description: check_description(check),
            success: false,
            message: Some(
                "request failed before this response check could be evaluated".to_owned(),
            ),
        },
    }
}

fn expected_error_matches(expected: ExpectedError, actual: &HttpError) -> bool {
    matches!(
        (expected, actual),
        (ExpectedError::Timeout, HttpError::Timeout { .. })
            | (
                ExpectedError::RedirectLimit,
                HttpError::RedirectLimitExceeded { .. }
            )
            | (ExpectedError::Network, HttpError::Network(_))
            | (
                ExpectedError::InvalidRequest,
                HttpError::EmptyUrl | HttpError::InvalidRequest(_)
            )
            | (
                ExpectedError::InvalidResponse,
                HttpError::InvalidResponse(_)
            )
            | (
                ExpectedError::ResponseTooLarge,
                HttpError::ResponseTooLarge { .. }
            )
            | (ExpectedError::Cancelled, HttpError::Cancelled)
    )
}

fn expected_error_name(error: ExpectedError) -> &'static str {
    match error {
        ExpectedError::Timeout => "timeout",
        ExpectedError::RedirectLimit => "redirect-limit",
        ExpectedError::Network => "network",
        ExpectedError::InvalidRequest => "invalid-request",
        ExpectedError::InvalidResponse => "invalid-response",
        ExpectedError::ResponseTooLarge => "response-too-large",
        ExpectedError::Cancelled => "cancelled",
    }
}

fn check_description<J, T>(check: &CompiledCheck<J, T>) -> String {
    match check {
        CompiledCheck::Status(expected) => format!("status == {expected}"),
        CompiledCheck::Redirects(expected) => format!("redirects == {expected}"),
        CompiledCheck::HeaderExists { name } => format!("header \"{name}\" exists"),
        CompiledCheck::HeaderContains { name, .. } => {
            format!("header \"{name}\" contains expected value")
        }
        CompiledCheck::BodyContains { .. } => "body contains expected value".to_owned(),
        CompiledCheck::JsonValue { path, .. } => {
            format!("jsonpath {:?} == expected value", path.source())
        }
        CompiledCheck::Error(expected) => format!("error == {}", expected_error_name(*expected)),
    }
}

fn extract_output(export: &CompiledExport, response: &HttpResponse) -> Result<Value, String> {
    let body = serde_json::from_str::<Value>(&response.body)
        .map_err(|_| format!("output '{}' requires a JSON response body", export.name))?;
    export
        .path
        .resolve(&body)
        .cloned()
        .map_err(|message| format!("output '{}' could not be exported: {message}", export.name))
}

fn compute_hmac_sha256(secret: &str, data: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC can take key of any size");
    mac.update(data.as_bytes());
    let result = mac.finalize();
    hex::encode(result.into_bytes())
}

fn redact_log_field(name: &str) -> bool {
    if name.eq_ignore_ascii_case("access-control-allow-credentials") {
        return false;
    }
    // Keep v1 tracing's conservative match for vendor and versioned credential names.
    let compact: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    crate::inspection::sensitive_name(name)
        || ["token", "secret", "password", "credential", "apikey"]
            .iter()
            .any(|word| compact.contains(word))
}

fn sanitize_url_for_log(value: &str) -> String {
    if let Ok(url) = url::Url::parse(value) {
        if let Some(host) = url.host_str() {
            let mut output = format!("{}://{host}", url.scheme());
            if let Some(port) = url.port() {
                output.push_str(&format!(":{port}"));
            }
            output.push_str(url.path());
            sanitize_query_and_fragment(&url, &mut output);
            return output;
        }
    } else if let Ok(base) = url::Url::parse("http://dummy.invalid") {
        if let Ok(url) = base.join(value) {
            let mut output = url.path().to_string();
            sanitize_query_and_fragment(&url, &mut output);
            return output;
        }
    }
    value.to_string()
}

fn sanitize_query_and_fragment(url: &url::Url, output: &mut String) {
    let query = url
        .query_pairs()
        .map(|(name, value)| {
            let value = if redact_log_field(&name) {
                "[REDACTED]".to_string()
            } else {
                value.into_owned()
            };
            format!("{name}={value}")
        })
        .collect::<Vec<_>>();
    if !query.is_empty() {
        output.push('?');
        output.push_str(&query.join("&"));
    }
    if url.fragment().is_some() {
        output.push_str("#[REDACTED]");
    }
}

fn value_as_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracing_masks_versioned_credential_fields_and_keeps_cors_policy_visible() {
        assert!(redact_log_field("X-Access-Token-V2"));
        assert!(!redact_log_field("Access-Control-Allow-Credentials"));
        assert_eq!(
            sanitize_url_for_log("https://example.test/?access_token_v2=sample&page=2"),
            "https://example.test/?access_token_v2=[REDACTED]&page=2"
        );
    }
    #[test]
    fn test_sanitize_url_for_log_userinfo_and_query() {
        let url = "https://user:secretpass@example.com/api/v1/users?token=super_secret&page=2&api_key=key123&name=john";
        let sanitized = sanitize_url_for_log(url);
        assert_eq!(
            sanitized,
            "https://example.com/api/v1/users?token=[REDACTED]&page=2&api_key=[REDACTED]&name=john"
        );
        assert!(!sanitized.contains("secretpass"));
        assert!(!sanitized.contains("user:"));
        assert!(!sanitized.contains("super_secret"));
        assert!(!sanitized.contains("key123"));
    }

    #[test]
    fn test_sanitize_url_for_log_fragments_and_relative() {
        let url_with_frag = "https://example.com/docs#sensitive_anchor";
        assert_eq!(
            sanitize_url_for_log(url_with_frag),
            "https://example.com/docs#[REDACTED]"
        );

        let relative = "/api/v1/search?secret_token=topsecret&q=rust";
        assert_eq!(
            sanitize_url_for_log(relative),
            "/api/v1/search?secret_token=[REDACTED]&q=rust"
        );
    }
}
