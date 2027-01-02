//! Project domain events before they cross the UI mailbox. Values, errors and
//! originals share the existing bounded inspection and explicit reveal contract.
use super::{results::NamedValue, Message, RunEvent, Status};
use futures::StreamExt;
use postman_flow::{kernel as k, multi as m, protocol::HttpInspector};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

pub(super) async fn drive<T: postman_http::HttpTransport>(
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
    let mut status = Status::Failed;
    match m::execute_document(plan, transport, session) {
        Err(_) => {
            let _ = sender.send(Message::Diagnostic {
                step: None, code: "RunStartFailed".into(),
                value: inspector.inspect_value("error", &serde_json::json!({
                    "code":"RunStartFailed", "message":"Check runtime inputs and datasource configuration."
                }), false),
            }).await;
        }
        Ok(mut stream) => {
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut cancel => {
                        stream.cancellation_token().cancel();
                        status = Status::Cancelled;
                        break;
                    }
                    event = stream.next() => match event {
                        Some(Ok(m::MultiEvent::Http(event))) => {
                            Message::Event(RunEvent::Http(inspector.redact_event(event)), Instant::now())
                        }
                        Some(Ok(m::MultiEvent::Kernel(event))) => {
                            match project(event, count, &stream, &mut inspector, &mut status) {
                                Some(message) => message,
                                None => continue,
                            }
                        }
                        Some(Err(error)) => {
                            status = Status::Failed;
                            Message::Diagnostic {
                                step: None,
                                code: "RunFailed".into(),
                                value: inspector.inspect_value("error", &serde_json::json!({
                                    "code": "RunFailed", "message": error
                                }), false),
                            }
                        }
                        None => break,
                    },
                    _ = tick.tick() => Message::Tick,
                };
                tokio::select! {
                    biased;
                    _ = &mut cancel => {
                        stream.cancellation_token().cancel();
                        status = Status::Cancelled;
                        break;
                    }
                    result = sender.send(message) => if result.is_err() { return; },
                }
            }
        }
    } // Drop the stream, including SQL resources, before acknowledging completion.
    let _ = sender.send(Message::Finished(status)).await;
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
    count: usize,
    stream: &m::MultiRun<'_>,
    i: &mut HttpInspector,
    status: &mut Status,
) -> Option<Message> {
    use k::FlowEvent as K;
    let event = match event {
        K::FlowStarted { .. } => RunEvent::Started { total_steps: count },
        K::StepStarted { step_id } => RunEvent::StepStarted { step_id },
        K::StepSkipped { step_id } => RunEvent::StepSkipped { step_id },
        K::OutputExported {
            step_id,
            name,
            value,
        } => RunEvent::OutputExported {
            step_id,
            value: inspect(i, stream, &name, &value),
            name,
        },
        K::Log { step_id, value } => RunEvent::OutputExported {
            step_id,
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
            let step = (failure.origin == k::FailureOrigin::Step).then_some(failure.failed_step);
            return Some(Message::Diagnostic { step, code, value });
        }
        K::StepFinished { step_id, success } => RunEvent::StepFinished { step_id, success },
        K::LoopStarted {
            step_id,
            kind,
            limit,
        } => RunEvent::LoopStarted {
            step_id,
            kind,
            limit,
        },
        K::LoopWaiting {
            step_id,
            index,
            interval_ms,
        } => RunEvent::LoopWaiting {
            step_id,
            index,
            interval_ms,
        },
        K::IterationStarted { step_id, index } => RunEvent::IterationStarted { step_id, index },
        K::IterationFinished {
            step_id,
            index,
            failures,
        } => RunEvent::IterationFinished {
            step_id,
            index,
            success: failures.is_empty(),
        },
        K::LoopFinished {
            step_id,
            total_executed,
            reason,
        } => RunEvent::LoopFinished {
            step_id,
            total_executed,
            reason,
        },
        K::FlowFinished { report } => {
            // Discover sibling secrets before projecting any final value, regardless
            // of declaration/key order (including literal sensitive outputs).
            for (name, value) in &report.outputs {
                i.observe(
                    &value.to_json(),
                    value.is_sensitive() || k::sensitive_name(name),
                );
            }
            *status = match report.outcome {
                k::RunOutcome::Succeeded => Status::Succeeded,
                k::RunOutcome::CompletedWithErrors => Status::CompletedWithErrors,
                k::RunOutcome::Failed => Status::Failed,
                k::RunOutcome::Cancelled => Status::Cancelled,
            };
            // Output resolution happens after all step events.
            if let Some(failure) = report
                .failures
                .iter()
                .find(|f| f.origin == k::FailureOrigin::FlowOutput)
            {
                let raw = serde_json::to_value(failure).expect("failure JSON");
                return Some(Message::Diagnostic {
                    step: None,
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
    Some(Message::Event(event, Instant::now()))
}
