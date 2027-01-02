//! Project domain events before they cross the UI mailbox. Values, errors and
//! originals share the existing bounded inspection and explicit reveal contract.
use super::{
    results::NamedValue, DiagnosticTarget, Invocation, Message, RunEvent, SpanId, Status, TraceSpan,
};
use futures::StreamExt;
use postman_flow::{kernel as k, multi as m, protocol::HttpInspector};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub(super) async fn drive<T: postman_http::HttpTransport + 'static>(
    plan: m::CompiledFlow,
    transport: T,
    session: m::MultiSession,
    mut inspector: HttpInspector,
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
    let mut trace = m::ExecutionTraceBuilder::new(&plan, Default::default());
    let retained = match m::execute_document(plan.clone(), transport, session) {
        Err(_) => {
            let _ = sender.send(Message::Diagnostic {
                target: DiagnosticTarget::Run, code: "RunStartFailed".into(),
                value: inspector.inspect_value("error", &serde_json::json!({
                    "code":"RunStartFailed", "message":"Check runtime inputs and datasource configuration."
                }), false),
            }).await;
            None
        }
        Ok(mut stream) => {
            trace.attach(&stream);
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            let mut cursor = Cursor::default();
            let cancelled = loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut cancel => break true,
                    event = stream.next() => {
                        let Some(event) = event else { break false };
                        let span = trace.observe(&event, Some(&stream)).and_then(|u| u.span);
                        let id = span.map(|s| s.span_id);
                        match event {
                            Ok(m::MultiEvent::Http(event)) => {
                                Message::Event(RunEvent::Http(inspector.redact_event(event)), id.or(cursor.leaf))
                            }
                            Ok(m::MultiEvent::Kernel(event)) => {
                                if !cursor.advance(&event, id) {
                                    continue;
                                }
                                match project(event, span, &cursor, count, &stream, &mut inspector) {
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
            if cancelled {
                stream.cancellation_token().cancel();
                // Drain cancellation without waiting on the UI mailbox. The
                // kernel closes active timers and performs transaction cleanup.
                while let Some(item) = stream.next().await {
                    trace.observe(&item, Some(&stream));
                }
            }
            // Recheck just the retained inspections, including on cancellation.
            // The worker owns the exhausted stream and its credential registry.
            let (reply, snapshot) = oneshot::channel();
            if sender.send(Message::Reclassify(reply)).await.is_err() {
                return;
            }
            snapshot.await.ok().map(|mut results| {
                let stream = std::sync::Mutex::new(stream);
                let final_inspector = HttpInspector::with_host_secrets(move |value| {
                    stream
                        .lock()
                        .expect("finished run")
                        .is_sensitive_output("", &value.to_json())
                });
                results.reclassify(&final_inspector);
                Box::new(results)
            })
        }
    }; // Drop the stream, including SQL resources, before acknowledging completion.
    let _ = sender
        .send(Message::Finished(Box::new(trace.finish()), retained))
        .await;
}

// Live span snapshots are lossy. Keep the active invocation independently,
// including guards that fail before StepStarted and loops resuming after a child.
#[derive(Default)]
struct Cursor {
    path: Vec<k::IterationLocation>,
    steps: Vec<String>,
    leaf: Option<SpanId>,
}

impl Cursor {
    fn invocation(&self, step_id: String) -> Invocation {
        Invocation {
            path: self.path.clone(),
            step_id,
        }
    }

    fn advance(&mut self, event: &k::FlowEvent, id: Option<SpanId>) -> bool {
        use k::FlowEvent as K;
        match event {
            K::StepStarted { step_id } => {
                self.steps.push(step_id.clone());
                self.leaf = id;
            }
            K::StepFailed { failure } => {
                if failure.iteration != self.path {
                    return false;
                }
                if self.steps.len() == self.path.len() {
                    self.steps.push(failure.failed_step.clone());
                }
                return self.steps.last() == Some(&failure.failed_step);
            }
            K::StepFinished { .. } => {
                self.steps.pop();
                self.leaf = None;
            }
            K::IterationStarted { step_id, index } => self.path.push(k::IterationLocation {
                step_id: step_id.clone(),
                index: *index,
            }),
            K::IterationFinished { .. } => {
                self.path.pop();
            }
            _ => {}
        }
        true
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
fn project(
    event: k::FlowEvent,
    span: Option<&TraceSpan>,
    cursor: &Cursor,
    count: usize,
    stream: &m::MultiRun<'_>,
    i: &mut HttpInspector,
) -> Option<Message> {
    use k::FlowEvent as K;
    let event = match event {
        K::FlowStarted { .. } => RunEvent::Started { total_steps: count },
        K::OutputExported { name, value, .. } => RunEvent::OutputExported {
            value: inspect(i, stream, &name, &value),
            name,
        },
        K::Log { value, .. } => RunEvent::OutputExported {
            name: "Log".into(),
            value: inspect(i, stream, "log", &value),
        },
        K::StepFailed { failure } => {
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
                target: match span {
                    Some(span) => DiagnosticTarget::Span(Box::new(span.clone())),
                    None => DiagnosticTarget::Invocation(cursor.invocation(failure.failed_step)),
                },
                code,
                value,
            });
        }
        K::LoopWaiting {
            index, interval_ms, ..
        } => RunEvent::LoopWaiting { index, interval_ms },
        K::StepStarted { step_id } if span.is_none() => RunEvent::OmittedStep {
            invocation: cursor.invocation(step_id),
            status: Status::Running,
        },
        K::StepSkipped { step_id } if span.is_none() => RunEvent::OmittedStep {
            invocation: cursor.invocation(step_id),
            status: Status::Skipped,
        },
        K::StepFinished { step_id, success } if span.is_none() => RunEvent::OmittedStep {
            invocation: cursor.invocation(step_id),
            status: if success {
                Status::Succeeded
            } else {
                Status::Failed
            },
        },
        K::StepStarted { .. }
        | K::StepSkipped { .. }
        | K::StepFinished { .. }
        | K::LoopStarted { .. }
        | K::LoopFinished { .. }
        | K::IterationStarted { .. }
        | K::IterationFinished { .. } => RunEvent::Span(Box::new(span?.clone())),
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
                    name: name.clone(),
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
    Some(Message::Event(
        event,
        span.map(|s| s.span_id).or(cursor.leaf),
    ))
}
