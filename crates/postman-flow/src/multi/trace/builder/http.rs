use super::*;
use http_flow::{FlowEvent as H, LoopFinishReason as LegacyReason, StepOutcome};

#[derive(Clone, Copy, Default)]
pub(super) struct HttpFrame {
    continues: bool,
    checks: usize,
    check_failed: bool,
    failed_child: bool,
    reason: Option<LoopFinishReason>,
}

impl HttpFrame {
    pub(super) fn new(continues: bool) -> Self {
        Self {
            continues,
            ..Default::default()
        }
    }

    fn propagates_child(self) -> bool {
        // Continue recovers every v1 iteration failure except cancellation.
        // Even identical inner and outer MaxIterations can be independent.
        self.failed_child
            && self
                .reason
                .is_some_and(|reason| !self.continues || reason == LoopFinishReason::Cancelled)
    }

    fn category(self) -> &'static str {
        match self.reason {
            Some(LoopFinishReason::MaxIterations) => "max_iterations",
            Some(LoopFinishReason::Timeout) => "timeout",
            Some(LoopFinishReason::FailureCondition) => "failure_condition",
            Some(LoopFinishReason::Cancelled) => "cancelled",
            _ if self.check_failed => "http_check",
            _ => "step",
        }
    }
}

impl ExecutionTraceBuilder<'_> {
    pub(super) fn http(&mut self, event: &H, run: Option<&MultiRun<'_>>) -> Projection {
        let frame = self.active();
        let id = frame.span;
        let span = match event {
            H::RequestPrepared {
                step_id,
                inspection,
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // Read only the sanitized method field. Neither the inspection
                // object nor any of its strings are retained.
                let Some(method) = inspection.value().and_then(|v| v.get("method")?.as_str())
                else {
                    return Projection::NoChange;
                };
                let method = match method {
                    "GET" => "GET",
                    "PUT" => "PUT",
                    "POST" => "POST",
                    "PATCH" => "PATCH",
                    "DELETE" => "DELETE",
                    "OPTIONS" => "OPTIONS",
                    "HEAD" => "HEAD",
                    _ => return Projection::NoChange,
                };
                self.recorder.attribute(id, Attribute::HttpMethod(method));
                id
            }
            H::ResponseReceived {
                step_id,
                inspection,
                ..
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // Credentials can match numeric scalars. Read each field only
                // from the inspected projection, even for local reveal runs.
                let Some(safe) = inspection.value() else {
                    return Projection::NoChange;
                };
                let status = safe["status"].as_u64().and_then(|n| u16::try_from(n).ok());
                let elapsed = safe["elapsed_ms"].as_u64();
                if status.is_none() && elapsed.is_none() {
                    return Projection::NoChange;
                }
                if let Some(status) = status {
                    self.recorder.attribute(id, Attribute::HttpStatus(status));
                }
                if let Some(ms) = elapsed {
                    self.recorder.attribute(id, Attribute::HttpElapsedMs(ms));
                }
                id
            }
            H::CheckFinished {
                step_id, success, ..
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // Both http-flow's executor and multi::http::Executable::checks
                // emit one event per declared check in source order, including
                // the expected-transport-error path. Never parse descriptions.
                self.frames[self.depth].http.checks += 1;
                self.frames[self.depth].http.check_failed |= !success;
                self.recorder.event(
                    id,
                    "flow.http.check",
                    &[
                        Attribute::CheckIndex(frame.http.checks),
                        Attribute::CheckSuccess(*success),
                    ],
                );
                id
            }
            // Only v1 emits the remaining lifecycle variants.
            H::FlowStarted { .. } => self.frames[0].span,
            H::StepStarted { step_id, .. } => self.push(step_id, None),
            H::StepSkipped { step_id, .. } => self.skip(step_id),
            H::OutputExported { name, value, .. } => self.legacy_output(name, value),
            H::StepFinished { outcome, .. } => {
                let success = matches!(outcome, StepOutcome::Succeeded);
                if !success && !frame.http.propagates_child() {
                    self.failure(id, FailureOrigin::Step, frame.http.category(), None);
                }
                let span = self.pop(success);
                if let Some(parent) = self.frames.get_mut(self.depth) {
                    parent.http.failed_child = !success;
                }
                span
            }
            H::LoopStarted { limit, .. } => self.loop_start(*limit),
            H::IterationStarted { step_id, index } => self.push(step_id, Some(*index)),
            H::IterationFinished { outcome, .. } => {
                let success = matches!(outcome, StepOutcome::Succeeded);
                let span = self.pop(success);
                // Only a failed direct child in the final iteration can
                // propagate through a loop. Discard evidence from prior iterations.
                if let Some(parent) = self.frames.get_mut(self.depth) {
                    parent.http.failed_child = !success && frame.http.failed_child;
                }
                span
            }
            H::LoopWaiting {
                index, interval_ms, ..
            } => self.wait(*index, *interval_ms),
            H::LoopFinished {
                reason,
                total_executed,
                ..
            } => {
                self.cancelled |= *reason == LegacyReason::Cancelled;
                let reason = loop_reason(*reason);
                if let Some(frame) = self.frames.get_mut(self.depth) {
                    frame.http.reason = Some(reason);
                }
                self.loop_end(reason, *total_executed)
            }
            H::FlowFinished { success, outputs } => {
                let outcome = if let Some(outcome) = run.and_then(MultiRun::legacy_outcome) {
                    outcome
                } else if *success {
                    RunOutcome::Succeeded
                } else if self.cancelled {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Failed
                };
                self.complete(outcome, None, outputs.len())
            }
        };
        Projection::for_span(span)
    }
}

fn loop_reason(reason: LegacyReason) -> LoopFinishReason {
    match reason {
        LegacyReason::Completed => LoopFinishReason::Completed,
        LegacyReason::ConditionMet => LoopFinishReason::ConditionMet,
        LegacyReason::FailureCondition => LoopFinishReason::FailureCondition,
        LegacyReason::MaxIterations => LoopFinishReason::MaxIterations,
        LegacyReason::Timeout => LoopFinishReason::Timeout,
        LegacyReason::StepFailed => LoopFinishReason::StepFailed,
        LegacyReason::Cancelled => LoopFinishReason::Cancelled,
    }
}
