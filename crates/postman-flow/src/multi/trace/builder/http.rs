use super::*;
use http_flow::{FlowEvent as H, LoopFinishReason as LegacyReason, StepOutcome};

impl ExecutionTraceBuilder<'_> {
    pub(super) fn http(&mut self, event: &H, run: Option<&MultiRun<'_>>) -> Option<SpanId> {
        let frame = self.active();
        let id = frame.span;
        match event {
            H::RequestPrepared {
                step_id,
                inspection,
            } => {
                if frame.step != Some(step_id) {
                    return None;
                }
                // Read only the sanitized method field. Neither the inspection
                // object nor any of its strings are retained.
                let method = inspection.value()?.get("method")?.as_str()?;
                let method = match method {
                    "GET" => "GET",
                    "PUT" => "PUT",
                    "POST" => "POST",
                    "PATCH" => "PATCH",
                    "DELETE" => "DELETE",
                    "OPTIONS" => "OPTIONS",
                    "HEAD" => "HEAD",
                    _ => return None,
                };
                self.recorder.attribute(id, Attribute::HttpMethod(method));
                id
            }
            H::ResponseReceived {
                step_id,
                status,
                elapsed_ms,
                ..
            } => {
                if frame.step != Some(step_id) {
                    return None;
                }
                self.recorder.attribute(id, Attribute::HttpStatus(*status));
                self.recorder.attribute(
                    id,
                    Attribute::HttpElapsedMs(u64::try_from(*elapsed_ms).unwrap_or(u64::MAX)),
                );
                id
            }
            H::CheckFinished {
                step_id, success, ..
            } => {
                if frame.step != Some(step_id) {
                    return None;
                }
                // Both http-flow's executor and multi::http::Executable::checks
                // emit one event per declared check in source order, including
                // the expected-transport-error path. Never parse descriptions.
                self.frames[self.depth].checks += 1;
                self.frames[self.depth].check_failed |= !success;
                self.recorder.event(
                    id,
                    "flow.http.check",
                    &[
                        Attribute::CheckIndex(frame.checks),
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
                // A failed enclosing loop propagates its child's failure.
                if !success && self.recorder.trace.summary.failure_count == frame.failures_at_start
                {
                    let category = if frame.check_failed {
                        "http_check"
                    } else {
                        "step"
                    };
                    self.failure(id, None, category);
                }
                self.pop(success)
            }
            H::LoopStarted { limit, .. } => self.loop_start(*limit),
            H::IterationStarted { step_id, index } => self.push(step_id, Some(*index)),
            H::IterationFinished { outcome, .. } => {
                self.pop(matches!(outcome, StepOutcome::Succeeded))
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
                self.loop_end(loop_reason(*reason), *total_executed)
            }
            H::FlowFinished { success, outputs } => {
                let outcome = if *success {
                    RunOutcome::Succeeded
                } else if self.cancelled
                    || run
                        .and_then(MultiRun::cancellation_token)
                        .is_some_and(|token| token.is_cancelled())
                {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Failed
                };
                self.complete(outcome, None, outputs.len())
            }
        }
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
