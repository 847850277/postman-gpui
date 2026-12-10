//! Project domain events before they cross the UI mailbox. Values, errors and
//! originals share the existing bounded inspection and explicit reveal contract.
use super::{results::NamedValue, Message, Status};
use futures::StreamExt;
use postman_flow::{kernel as k, multi as m, protocol::HttpInspector, FlowEvent as H, StepOutcome};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

pub(super) async fn drive<T: postman_http::HttpTransport>(
    plan: m::CompiledFlow,
    transport: T,
    session: m::MultiSession,
    mut inspector: HttpInspector,
    cancel: oneshot::Receiver<()>,
    sender: mpsc::Sender<Message>,
) {
    let count = plan.step_count();
    let sources: std::collections::BTreeMap<_, _> = plan
        .steps()
        .iter()
        .filter_map(|(id, step)| step.source.clone().map(|s| (id.clone(), s)))
        .collect();
    for (name, value) in &session.inputs {
        inspector.observe(
            &value.to_json(),
            value.is_sensitive() || k::sensitive_name(name),
        );
    }
    let mut status = Status::Failed;
    let mut mailbox = Mailbox::new(sender, cancel);
    match m::execute_document(plan, transport, session) {
        Err(_) => {
            let _ = mailbox.send(Message::Diagnostic {
                step: None, code: "RunStartFailed".into(),
                value: inspector.inspect_value("error", &serde_json::json!({
                    "code":"RunStartFailed", "message":"Check runtime inputs and datasource configuration."
                }), false),
            }, None).await;
        }
        Ok(mut stream) => {
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut mailbox.cancel, if !mailbox.cancelled => {
                        mailbox.begin_cancel(stream.cancellation_token());
                        continue;
                    }
                    event = stream.next() => match event {
                        Some(Ok(m::MultiEvent::Http(event))) => {
                            if let H::FlowFinished { success, .. } = &event {
                                if !mailbox.cancelled {
                                    status = if *success { Status::Succeeded } else { Status::Failed };
                                }
                            }
                            Message::Event(inspector.redact_event(event), Instant::now())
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
                // Keep consuming cleanup and finish events after cooperative cancellation.
                // A closed UI mailbox is a hard drop and uses synchronous resource guards.
                let source = match &message {
                    Message::Event(H::StepStarted { step_id, .. }, _) => {
                        sources.get(step_id).map(|source| {
                            let raw = serde_json::to_value(source).expect("source metadata");
                            let sensitive = stream.is_sensitive_output("", &raw);
                            Message::Event(
                                H::OutputExported {
                                    step_id: step_id.clone(),
                                    name: "Source".into(),
                                    value: inspector.inspect_value(
                                        "module_source",
                                        &raw,
                                        sensitive,
                                    ),
                                },
                                Instant::now(),
                            )
                        })
                    }
                    _ => None,
                };
                if !mailbox.send(message, stream.cancellation_token()).await {
                    return;
                }
                if let Some(source) = source {
                    if !mailbox.send(source, stream.cancellation_token()).await {
                        return;
                    }
                }
            }
        }
    } // Drop the stream, including SQL resources, before acknowledging completion.
    mailbox.finish(status).await;
}

/// Backpressure is cancellable. After cancellation, keep draining the engine
/// independently of the UI and retain at most 64 additional projection messages.
/// Cancelled runs already expose partial evidence; resource release and bounded
/// cleanup must never depend on the consumer making room for that evidence.
struct Mailbox {
    sender: mpsc::Sender<Message>,
    cancel: oneshot::Receiver<()>,
    cancelled: bool,
    truncated: bool,
    pending: std::collections::VecDeque<Message>,
}
impl Mailbox {
    fn new(sender: mpsc::Sender<Message>, cancel: oneshot::Receiver<()>) -> Self {
        Self {
            sender,
            cancel,
            cancelled: false,
            truncated: false,
            pending: Default::default(),
        }
    }
    fn queue(&mut self, message: Message) {
        if matches!(message, Message::Tick) || self.truncated {
            return;
        }
        if self.pending.len() == 64 {
            // Keep an ordered prefix. Resuming projection after dropping a start
            // event could attach a later finish/value to the wrong result node.
            self.truncated = true;
        } else {
            self.pending.push_back(message);
        }
    }
    fn begin_cancel(&mut self, token: Option<k::CancellationToken>) {
        if let Some(token) = token {
            token.cancel();
        }
        self.cancelled = true;
        self.queue(Message::Cancelling);
    }
    fn flush(&mut self) -> bool {
        while let Some(message) = self.pending.pop_front() {
            match self.sender.try_send(message) {
                Ok(()) => (),
                Err(mpsc::error::TrySendError::Full(message)) => {
                    self.pending.push_front(message);
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
            }
        }
        true
    }
    async fn send(&mut self, message: Message, token: Option<k::CancellationToken>) -> bool {
        if self.cancelled {
            self.queue(message);
            return self.flush();
        }
        // Reserve before moving the message, so cancellation can retain it in
        // order before the cancellation marker without waiting for UI capacity.
        let permit = tokio::select! {
            biased;
            _=&mut self.cancel => None,
            permit=self.sender.clone().reserve_owned()=>Some(permit),
        };
        match permit {
            Some(Ok(permit)) => {
                permit.send(message);
                true
            }
            Some(Err(_)) => false,
            None => {
                self.queue(message);
                self.begin_cancel(token);
                self.flush()
            }
        }
    }
    async fn finish(mut self, status: Status) {
        // Called only after the execution stream and its transport/resources drop.
        while let Some(message) = self.pending.pop_front() {
            if self.sender.send(message).await.is_err() {
                return;
            }
        }
        let status = if self.cancelled {
            Status::Cancelled
        } else {
            status
        };
        let _ = self.sender.send(Message::Finished(status)).await;
    }
}

fn outcome(success: bool) -> StepOutcome {
    if success {
        StepOutcome::Succeeded
    } else {
        StepOutcome::Failed {
            message: "Step failed; inspect Error for diagnostic details.".into(),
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
fn project(
    event: k::FlowEvent,
    count: usize,
    stream: &m::MultiRun<'_>,
    i: &mut HttpInspector,
    status: &mut Status,
) -> Option<Message> {
    use k::FlowEvent as K;
    let event = match event {
        K::StepClassified { classification } => {
            let raw = serde_json::to_value(&classification).expect("classification JSON");
            return Some(Message::Classification {
                id: classification.step_id,
                kind: classification.outcome,
                value: i.inspect_value(
                    "classification",
                    &raw,
                    stream.is_sensitive_output("", &raw),
                ),
            });
        }
        K::AssertionEvaluated { step_id, success } => H::CheckFinished {
            step_id,
            check: "Expression assertion".into(),
            inspection: "Pure expression assertion (operands hidden)".into(),
            success,
            message: None,
        },
        K::GroupStarted { .. } | K::GroupFinished { .. } | K::CleanupStarted { .. } => return None,
        K::CleanupFinished {
            step_id,
            success,
            failure_count,
        } => H::OutputExported {
            step_id,
            name: "Cleanup".into(),
            value: i.inspect_value(
                "cleanup",
                &serde_json::json!({"success":success,"failure_count":failure_count}),
                false,
            ),
        },
        K::FlowStarted { name } => H::FlowStarted {
            name,
            total_steps: count,
        },
        K::StepStarted { step_id } => H::StepStarted {
            name: step_id.clone(),
            step_id,
        },
        K::StepSkipped { step_id } => H::StepSkipped {
            name: step_id.clone(),
            step_id,
            reason: "Condition was false".into(),
        },
        K::OutputExported {
            step_id,
            name,
            value,
        } => H::OutputExported {
            step_id,
            value: inspect(i, stream, &name, &value),
            name,
        },
        K::Log { step_id, value } => H::OutputExported {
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
            let step = matches!(
                failure.origin,
                k::FailureOrigin::Step | k::FailureOrigin::Cleanup
            )
            .then_some(failure.failed_step);
            return Some(Message::Diagnostic { step, code, value });
        }
        K::StepFinished { step_id, success } => H::StepFinished {
            step_id,
            outcome: outcome(success),
        },
        K::LoopStarted {
            step_id,
            kind,
            limit,
        } => H::LoopStarted {
            step_id,
            kind: match kind {
                k::LoopKind::ForEach => postman_flow::LoopKind::ForEach,
                k::LoopKind::RepeatUntil => postman_flow::LoopKind::RepeatUntil,
            },
            limit,
        },
        K::LoopWaiting {
            step_id,
            index,
            interval_ms,
        } => H::LoopWaiting {
            step_id,
            index,
            interval_ms,
        },
        K::IterationStarted { step_id, index } => H::IterationStarted { step_id, index },
        K::IterationFinished {
            step_id,
            index,
            failures,
        } => H::IterationFinished {
            step_id,
            index,
            outcome: outcome(failures.is_empty()),
        },
        K::LoopFinished {
            step_id,
            total_executed,
            reason,
        } => {
            let success = matches!(
                reason,
                k::LoopFinishReason::Completed | k::LoopFinishReason::ConditionMet
            );
            let reason = match reason {
                k::LoopFinishReason::Completed => postman_flow::LoopFinishReason::Completed,
                k::LoopFinishReason::Blocked => postman_flow::LoopFinishReason::Blocked,
                k::LoopFinishReason::ConditionMet => postman_flow::LoopFinishReason::ConditionMet,
                k::LoopFinishReason::FailureCondition => {
                    postman_flow::LoopFinishReason::FailureCondition
                }
                k::LoopFinishReason::MaxIterations => postman_flow::LoopFinishReason::MaxIterations,
                k::LoopFinishReason::Timeout => postman_flow::LoopFinishReason::Timeout,
                k::LoopFinishReason::StepFailed => postman_flow::LoopFinishReason::StepFailed,
                k::LoopFinishReason::Cancelled => postman_flow::LoopFinishReason::Cancelled,
            };
            H::LoopFinished {
                step_id,
                total_executed,
                reason,
                success,
            }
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
            *status = match report.outcome {
                k::RunOutcome::Succeeded => Status::Succeeded,
                k::RunOutcome::Blocked => Status::Blocked,
                k::RunOutcome::CompletedWithErrors => Status::CompletedWithErrors,
                k::RunOutcome::Failed => Status::Failed,
                k::RunOutcome::Cancelled => Status::Cancelled,
            };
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
