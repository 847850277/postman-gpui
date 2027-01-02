//! Project domain events before they cross the UI mailbox. Values, errors and
//! originals share the existing bounded inspection and explicit reveal contract.
use super::{
    results::NamedValue, CredentialFilter, DiagnosticTarget, HttpEvent, Invocation, Lifecycle,
    Message, RunEvent, SpanId, Status, TraceSpan,
};
use futures::StreamExt;
use postman_flow::{kernel as k, multi as m, protocol::HttpInspector};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) async fn drive<T: postman_http::HttpTransport + 'static>(
    plan: m::CompiledFlow,
    transport: T,
    session: m::MultiSession,
    mut inspector: HttpInspector,
    trace_options: m::TraceOptions,
    mut cancel: oneshot::Receiver<()>,
    sender: mpsc::Sender<Message>,
) {
    let count = plan.step_count();
    for (name, value) in &session.inputs {
        inspector.observe(
            &value.to_json(),
            value.is_sensitive() || k::sensitive_name(name),
        );
    }
    let mut trace = m::ExecutionTraceBuilder::new(&plan, trace_options);
    let finished = match m::execute_document(plan.clone(), transport, session) {
        Err(_) => {
            let _ = sender.send(Message::Diagnostic {
                target: DiagnosticTarget::Run, code: "RunStartFailed".into(),
                value: inspector.inspect_value("error", &serde_json::json!({
                    "code":"RunStartFailed", "message":"Check runtime inputs and datasource configuration."
                }), false),
            }).await;
            trace.finish()
        }
        Ok(mut stream) => {
            trace.attach(&stream);
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            let mut cursor = Cursor::default();
            // The initial snapshot also covers configured datasource
            // credentials, which predate the run-local registry.
            let mut revision = None;
            let cancelled = loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut cancel => break true,
                    event = stream.next() => {
                        let Some(event) = event else { break false };
                        // Account for every polled item, even if cancellation
                        // wins while the mailbox is full. The primary update
                        // follows any child timers closed by cancellation.
                        let span = trace.observe_updates(&event, Some(&stream)).last().and_then(|u| u.span);
                        let current = stream.credential_revision();
                        if revision != Some(current) {
                            // Enqueue invalidation before the request that revealed
                            // the secret, even if its transport never completes.
                            tokio::select! {
                                biased;
                                _ = &mut cancel => break true,
                                sent = sender.send(Message::Reclassify(credential_filter(&stream, &inspector))) =>
                                    if sent.is_err() { return; },
                            }
                            revision = Some(current);
                        }
                        match event {
                            Ok(m::MultiEvent::Http(event)) => {
                                Message::Event(http(inspector.redact_event(event), &stream), cursor.steps.last().cloned())
                            }
                            Ok(m::MultiEvent::Kernel(event)) => {
                                match project(event, span, &mut cursor, count, &stream, &mut inspector) {
                                    Some(message) => message,
                                    None => continue,
                                }
                            }
                            Err(error) => Message::Diagnostic {
                                target: DiagnosticTarget::Run,
                                code: "RunFailed".into(),
                                value: inspector.inspect_value("error", &serde_json::json!({
                                    "code": "RunFailed", "message": error
                                }), false),
                            },
                        }
                    }
                    _ = tick.tick() => Message::Tick,
                };
                tokio::select! {
                    biased;
                    _ = &mut cancel => break true,
                    result = sender.send(message) => if result.is_err() { return; },
                }
            };
            let (finished, filter) = finish_run(
                stream,
                trace,
                &inspector,
                cancelled.then_some(CANCEL_DRAIN_TIMEOUT),
            )
            .await;
            // Final outputs and their names may have arrived after the last
            // revision change. Invalidate them before publishing completion.
            let _ = sender.send(Message::Reclassify(filter)).await;
            finished
        }
    };
    let _ = sender.send(Message::Finished(Box::new(finished))).await;
}

pub(super) async fn finish_run(
    mut stream: m::MultiRun<'static>,
    mut trace: m::ExecutionTraceBuilder<'_>,
    inspector: &HttpInspector,
    drain_timeout: Option<Duration>,
) -> (m::ExecutionTrace, CredentialFilter) {
    let mut filter = credential_filter(&stream, inspector);
    let Some(timeout) = drain_timeout else {
        let mut finished = trace.finish();
        finished.reclassify(&stream);
        return (finished, filter);
    };

    // Both polling cancellation and dropping the stream can synchronously
    // wait for SQLite. Keep the timer independent of both, including on quit.
    stream.cancellation_token().cancel();
    let runtime = tokio::runtime::Handle::current();
    let (mut tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        runtime.block_on(async move {
            // After cancellation only queued events and the finish report remain.
            let items = tokio::select! {
                _ = tx.closed() => return,
                items = stream.by_ref().collect::<Vec<_>>() => items,
            };
            let credentials = stream.credential_filter();
            drop(stream);
            let _ = tx.send((items, credentials));
        });
    });
    if let Ok(Ok((items, credentials))) = tokio::time::timeout(timeout, rx).await {
        filter.stream = credentials;
        for item in items {
            trace.observe_updates(&item, None).for_each(drop);
        }
    }
    let mut finished = trace.finish();
    finished
        .summary
        .outcome
        .get_or_insert(k::RunOutcome::Cancelled);
    // The stream is gone or still blocked. Recheck numeric evidence against
    // the last available credential snapshot before projecting it again.
    use m::trace::Attribute::*;
    let keep = |a: &m::trace::Attribute| {
        let n = match *a {
            HttpStatus(n) => u64::from(n),
            HttpElapsedMs(n) | SqlParameterCount(n) | SqlRowCount(n) | SqlColumnCount(n)
            | SqlAffectedRows(n) => n,
            _ => return true,
        };
        !filter.stream.is_sensitive("", &n.into())
    };
    for span in &mut finished.spans {
        span.attributes.retain(keep);
        for event in &mut span.events {
            event.attributes.retain(keep);
        }
    }
    (finished, filter)
}

fn http(event: HttpEvent, stream: &m::MultiRun<'_>) -> RunEvent {
    match event {
        HttpEvent::RequestPrepared { inspection, .. } => RunEvent::Request(inspection),
        HttpEvent::ResponseReceived {
            status,
            elapsed_ms,
            inspection,
            ..
        } => {
            let metadata = u64::try_from(elapsed_ms)
                .ok()
                .filter(|ms| {
                    !stream.is_sensitive_output("", &status.into())
                        && !stream.is_sensitive_output("", &(*ms).into())
                })
                .map(|_| (status, elapsed_ms));
            RunEvent::Response {
                inspection,
                metadata,
            }
        }
        HttpEvent::CheckFinished {
            success,
            inspection,
            ..
        } => {
            let detail = if stream.is_sensitive_output("", &inspection.as_str().into()) {
                "[REDACTED]".into()
            } else {
                inspection
            };
            RunEvent::Check { success, detail }
        }
    }
}

#[derive(Default)]
struct Cursor {
    path: Vec<k::IterationLocation>,
    steps: Vec<Invocation>,
}

impl Cursor {
    fn invocation(&self, step_id: String, span_id: Option<SpanId>) -> Invocation {
        Invocation {
            path: self.path.clone(),
            step_id,
            span_id,
        }
    }
}

fn inspect(
    i: &mut HttpInspector,
    stream: &m::MultiRun<'_>,
    name: &str,
    value: &k::FlowValue,
) -> postman_flow::InspectionValue {
    let raw = value.to_json();
    let sensitive = value.is_sensitive() || stream.is_sensitive_output(name, &raw);
    i.inspect_value(name, &raw, sensitive)
}

fn credential_filter(stream: &m::MultiRun<'_>, desktop: &HttpInspector) -> CredentialFilter {
    CredentialFilter {
        stream: stream.credential_filter(),
        desktop: desktop.clone(),
    }
}

fn display_name(stream: &m::MultiRun<'_>, desktop: &HttpInspector, name: &str) -> String {
    let raw = name.into();
    if desktop.is_sensitive("", &raw) || stream.is_sensitive_output("", &raw) {
        "[REDACTED]".into()
    } else {
        name.to_owned()
    }
}

fn project(
    event: k::FlowEvent,
    span: Option<&TraceSpan>,
    cursor: &mut Cursor,
    count: usize,
    stream: &m::MultiRun<'_>,
    i: &mut HttpInspector,
) -> Option<Message> {
    use k::FlowEvent as K;
    let id = span.map(|s| s.span_id);
    let snapshot = || span.cloned().map(Box::new);
    let lifecycle = |state| RunEvent::Lifecycle(state, snapshot());
    let mut active = cursor.steps.last().cloned();
    let event = match event {
        K::FlowStarted { .. } => RunEvent::Started {
            total_steps: count,
            root: id,
        },
        K::OutputExported { name, value, .. } => RunEvent::OutputExported {
            value: inspect(i, stream, &name, &value),
            name: display_name(stream, i, &name),
        },
        K::Log { value, .. } => RunEvent::OutputExported {
            name: "Log".into(),
            value: inspect(i, stream, "log", &value),
        },
        K::StepFailed { failure } => {
            // An earlier invocation can be replayed while a child error propagates.
            if failure.iteration != cursor.path {
                return None;
            }
            if cursor.steps.len() == cursor.path.len() {
                // A guard can fail before StepStarted.
                cursor
                    .steps
                    .push(cursor.invocation(failure.failed_step.clone(), id));
            }
            let owner = cursor
                .steps
                .last()
                .filter(|s| s.step_id == failure.failed_step)?;
            let raw = serde_json::to_value(&failure).expect("failure JSON");
            let value = i.inspect_value("error", &raw, stream.is_sensitive_output("error", &raw));
            // Codes are categorical. Never display untrusted driver messages in Logs.
            let code = failure
                .code
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(80)
                .collect();
            return Some(Message::Diagnostic {
                target: DiagnosticTarget::Step(owner.clone(), snapshot()),
                code,
                value,
            });
        }
        K::LoopWaiting {
            index, interval_ms, ..
        } => RunEvent::LoopWaiting { index, interval_ms },
        K::StepStarted { step_id } => {
            let step = cursor.invocation(step_id, id);
            cursor.steps.push(step.clone());
            active = Some(step);
            lifecycle(Lifecycle::Step(Status::Running))
        }
        K::StepSkipped { step_id } => {
            active = Some(cursor.invocation(step_id, id));
            lifecycle(Lifecycle::Step(Status::Skipped))
        }
        K::StepFinished { success, .. } => {
            cursor.steps.pop();
            lifecycle(Lifecycle::Step(if success {
                Status::Succeeded
            } else {
                Status::Failed
            }))
        }
        K::LoopStarted { limit, .. } => lifecycle(Lifecycle::LoopStarted(limit)),
        K::LoopFinished {
            total_executed,
            reason,
            ..
        } => lifecycle(Lifecycle::LoopFinished(total_executed, reason)),
        K::IterationStarted { step_id, index } => {
            cursor.path.push(k::IterationLocation { step_id, index });
            lifecycle(Lifecycle::Iteration(index, Status::Running))
        }
        K::IterationFinished {
            index, failures, ..
        } => {
            cursor.path.pop();
            lifecycle(Lifecycle::Iteration(
                index,
                if failures.is_empty() {
                    Status::Succeeded
                } else {
                    Status::Failed
                },
            ))
        }
        K::FlowFinished { report } => {
            // Discover sibling secrets before projecting any final value, regardless
            // of declaration/key order (including literal sensitive outputs).
            for (name, value) in &report.outputs {
                i.observe(
                    &value.to_json(),
                    value.is_sensitive() || k::sensitive_name(name),
                );
            }
            // Run-level failures have no step invocation to inspect.
            if let Some(failure) = report
                .failures
                .iter()
                .find(|f| f.origin != k::FailureOrigin::Step)
            {
                let raw = serde_json::to_value(failure).expect("failure JSON");
                return Some(Message::Diagnostic {
                    target: DiagnosticTarget::Run,
                    code: failure.code.clone(),
                    value: i.inspect_value(
                        "error",
                        &raw,
                        stream.is_sensitive_output("error", &raw),
                    ),
                });
            }
            let mut bytes = 0usize;
            let values = report
                .outputs
                .iter()
                .take(128)
                .map(|(name, v)| NamedValue {
                    name: display_name(stream, i, name),
                    value: inspect(i, stream, name, v),
                })
                .take_while(|v| {
                    bytes += v.value.retained_byte_len();
                    bytes <= 2 * 1024 * 1024
                })
                .collect();
            return Some(Message::Outputs(values, report.outputs.len()));
        }
    };
    Some(Message::Event(event, active))
}
