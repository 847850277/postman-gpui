//! Bounded projection of engine events. Only safe inspection values enter UI/copy state.
use super::{HttpEvent, LoopFinishReason, LoopKind, RunEvent};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Status {
    NotExecuted,
    Running,
    Waiting,
    Stopping,
    Succeeded,
    CompletedWithErrors,
    Failed,
    Skipped,
    Cancelled,
}
impl Status {
    pub(in super::super) fn label(self) -> &'static str {
        match self {
            Self::NotExecuted => "Not executed",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Stopping => "Stopping…",
            Self::Succeeded => "Succeeded",
            Self::CompletedWithErrors => "Completed with errors",
            Self::Failed => "Failed",
            Self::Skipped => "Skipped",
            Self::Cancelled => "Cancelled",
        }
    }
    pub(in super::super) fn active(self) -> bool {
        matches!(self, Self::Running | Self::Waiting | Self::Stopping)
    }
    pub(in super::super) fn completed(self) -> bool {
        matches!(self, Self::Succeeded | Self::CompletedWithErrors)
    }
}

#[derive(Clone)]
pub(in super::super) struct Step {
    pub(in super::super) id: String,
    pub(in super::super) status: Status,
}
#[derive(Clone)]
pub(in super::super) struct Run {
    pub(in super::super) id: u64,
    pub(in super::super) revision: u64,
    pub(in super::super) status: Status,
    pub(in super::super) steps: Vec<Step>,
    pub(in super::super) elapsed: Duration,
    pub(in super::super) output_count: usize,
    pub(in super::super) results: super::results::Results,
    started: Instant,
    loops: Vec<String>,
}
pub(in super::super) struct Feedback {
    pub(in super::super) status: Status,
    pub(in super::super) message: String,
    pub(in super::super) step: Option<String>,
    pub(in super::super) http: Option<super::results::HttpTarget>,
}
impl Run {
    pub(super) fn from_summary(
        id: u64,
        revision: u64,
        summary: &postman_flow::multi::FlowSummary,
    ) -> Self {
        Self {
            id,
            revision,
            results: super::results::Results::from_summary(summary),
            status: Status::Running,
            elapsed: Duration::ZERO,
            started: Instant::now(),
            loops: Vec::new(),
            output_count: 0,
            steps: summary
                .steps
                .iter()
                .map(|s| Step {
                    id: s.id.clone(),
                    status: Status::NotExecuted,
                })
                .collect(),
        }
    }
    pub(in super::super) fn label(&self, revision: u64) -> String {
        format!(
            "{} · {:.1}s{}",
            self.status.label(),
            self.elapsed.as_secs_f32(),
            if revision == self.revision {
                ""
            } else {
                " · Earlier revision"
            }
        )
    }
    pub(super) fn tick(&mut self) {
        if self.status.active() {
            self.elapsed = self.started.elapsed();
        }
    }
    pub(super) fn finish(&mut self, status: Status) {
        self.tick();
        self.status = if self.status == Status::Stopping {
            Status::Cancelled
        } else {
            status
        };
        self.results.finish(self.status);
        for step in &mut self.steps {
            if step.status.active() {
                step.status = if self.status == Status::Cancelled {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
            }
        }
        if !self.status.completed() {
            self.output_count = 0;
        }
    }
    pub(super) fn event(&mut self, event: RunEvent, observed: Instant) -> Option<Feedback> {
        self.tick();
        self.results.event(&event, observed);
        let http = self.results.http_target(&event, self.id);
        let (id, status, message, terminal_step) = match event {
            RunEvent::Started { total_steps, .. } => {
                return Some(Feedback {
                    status: Status::Running,
                    message: format!("Run started · {total_steps} top-level steps."),
                    step: None,
                    http: None,
                })
            }
            RunEvent::StepStarted { step_id, .. } => {
                (step_id, Status::Running, "Step started.".into(), false)
            }
            RunEvent::StepSkipped { step_id, .. } => (
                step_id,
                Status::Skipped,
                "Skipped by run condition.".into(),
                true,
            ),
            RunEvent::Http(HttpEvent::RequestPrepared { step_id, .. }) => (
                step_id,
                Status::Running,
                if http.is_some() {
                    "Request prepared · parameters available in Steps."
                } else {
                    "Request prepared · details omitted (retention limit)."
                }
                .into(),
                false,
            ),
            RunEvent::Http(HttpEvent::ResponseReceived {
                step_id,
                status,
                elapsed_ms,
                ..
            }) => (
                step_id,
                Status::Running,
                format!(
                    "HTTP {status} · {elapsed_ms} ms · {}",
                    if http.is_some() {
                        "response available in Steps."
                    } else {
                        "details omitted (retention limit)."
                    }
                ),
                false,
            ),
            RunEvent::Http(HttpEvent::CheckFinished {
                step_id, success, ..
            }) => (
                step_id,
                if success {
                    Status::Succeeded
                } else {
                    Status::Failed
                },
                if success {
                    "Response check passed."
                } else {
                    "Response check failed."
                }
                .into(),
                false,
            ),
            RunEvent::OutputExported { step_id, .. } => (
                step_id,
                Status::Running,
                "Output extracted · values omitted from logs.".into(),
                false,
            ),
            RunEvent::StepFinished { step_id, success } => {
                if success {
                    (step_id, Status::Succeeded, "Step succeeded.".into(), true)
                } else {
                    (
                        step_id,
                        Status::Failed,
                        "Step failed. Inspect Error for details.".into(),
                        true,
                    )
                }
            }
            RunEvent::LoopStarted {
                step_id,
                kind,
                limit,
            } => {
                self.loops.push(step_id.clone());
                (
                    step_id,
                    Status::Running,
                    format!(
                        "{} started · limit {limit}.",
                        match kind {
                            LoopKind::ForEach => "For each",
                            LoopKind::RepeatUntil => "Repeat until",
                        }
                    ),
                    false,
                )
            }
            RunEvent::IterationStarted { step_id, index } => (
                step_id,
                Status::Running,
                format!("Iteration {} started.", index + 1),
                false,
            ),
            RunEvent::IterationFinished {
                step_id,
                index,
                success,
            } => (
                step_id,
                if success {
                    Status::Succeeded
                } else {
                    Status::Failed
                },
                format!("Iteration {} finished.", index + 1),
                false,
            ),
            RunEvent::LoopWaiting {
                step_id,
                index,
                interval_ms,
            } => (
                step_id,
                Status::Waiting,
                format!("Waiting {interval_ms} ms after iteration {}.", index + 1),
                false,
            ),
            RunEvent::LoopFinished {
                step_id,
                total_executed,
                reason,
            } => {
                let owner = self
                    .loops
                    .first()
                    .cloned()
                    .unwrap_or_else(|| step_id.clone());
                if self.loops.last() == Some(&step_id) {
                    self.loops.pop();
                }
                let status = if matches!(
                    reason,
                    LoopFinishReason::Completed | LoopFinishReason::ConditionMet
                ) {
                    Status::Succeeded
                } else if reason == LoopFinishReason::Cancelled {
                    Status::Cancelled
                } else {
                    Status::Failed
                };
                // The subsequent StepFinished event owns the terminal top-level step state.
                return Some(Feedback {
                    status,
                    step: Some(owner),
                    http: None,
                    message: format!(
                        "Loop finished · {total_executed} iterations · {}.",
                        loop_reason(reason)
                    ),
                });
            }
        };
        let owner = self.loops.first().cloned().unwrap_or_else(|| id.clone());
        if let Some(step) = self.steps.iter_mut().find(|s| s.id == owner) {
            if terminal_step && self.loops.is_empty()
                || matches!(status, Status::Running | Status::Waiting)
            {
                step.status = status;
            }
        }
        Some(Feedback {
            status,
            message,
            step: Some(owner),
            http,
        })
    }
}

pub(super) fn loop_reason(reason: LoopFinishReason) -> &'static str {
    match reason {
        LoopFinishReason::Completed => "Completed",
        LoopFinishReason::ConditionMet => "Condition met",
        LoopFinishReason::FailureCondition => "Failure condition met",
        LoopFinishReason::MaxIterations => "Iteration limit reached",
        LoopFinishReason::Timeout => "Timed out",
        LoopFinishReason::StepFailed => "Step failed",
        LoopFinishReason::Cancelled => "Cancelled",
    }
}
