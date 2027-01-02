//! Bounded projection of engine events. Only safe inspection values enter UI/copy state.
use super::{ExecutionTrace, HttpEvent, LoopFinishReason, Message, RunEvent, SpanId};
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
    pub(super) fn apply(&mut self, message: Message) -> Option<Feedback> {
        match message {
            Message::Tick => self.tick(),
            Message::Outputs(values, count) => {
                self.output_count = count;
                self.results.outputs(values, count);
            }
            Message::Reclassify(reply) => {
                let _ = reply.send(self.results.clone());
            }
            Message::Diagnostic {
                target,
                code,
                value,
            } => {
                let row = self.results.diagnostic(&target, &code, value);
                return Some(Feedback {
                    status: Status::Failed,
                    step: row
                        .filter(|_| !matches!(target, super::DiagnosticTarget::Run))
                        .map(|id| self.results.nodes[id].owner.clone()),
                    http: None,
                    message: format!("{code} · inspect Error in Steps for details."),
                });
            }
            Message::Event(event, span) => return self.event(event, span),
            Message::Finished(trace, retained) => {
                if let Some(results) = retained {
                    self.results = *results;
                }
                self.project(&trace);
            }
        }
        None
    }

    fn project(&mut self, trace: &ExecutionTrace) {
        use postman_flow::kernel::RunOutcome;
        self.results.project(trace);
        let status = match trace.summary.outcome {
            Some(RunOutcome::Succeeded) => Status::Succeeded,
            Some(RunOutcome::CompletedWithErrors) => Status::CompletedWithErrors,
            Some(RunOutcome::Cancelled) => Status::Cancelled,
            Some(RunOutcome::Failed) | None => Status::Failed,
        };
        // A retained span need not have a retained row. Resolve canvas
        // identities using the plan's step table, independently of row limits.
        if let Some(root) = trace.spans.first() {
            for span in &trace.spans {
                if span.parent_span_id == Some(root.span_id) {
                    if let Some(id) = self.results.step_id(span) {
                        if let Some(step) = self.steps.iter_mut().find(|step| step.id == id) {
                            step.status = Status::from_span(span);
                        }
                    }
                }
            }
        }
        self.finish(status);
        if let Some(ms) = trace.spans.first().and_then(|root| root.duration_ms) {
            self.elapsed = Duration::from_millis(ms);
        }
    }

    pub(super) fn finish(&mut self, status: Status) {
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

    pub(super) fn event(&mut self, event: RunEvent, span: Option<SpanId>) -> Option<Feedback> {
        self.tick();
        if let RunEvent::OmittedStep { invocation, status } = &event {
            if invocation.path.is_empty() {
                if let Some(step) = self
                    .steps
                    .iter_mut()
                    .find(|step| step.id == invocation.step_id)
                {
                    step.status = *status;
                }
            }
        }
        let row = self.results.event(&event, span);
        let http = self.results.http_target(&event, self.id, row);
        let node = row.map(|id| &self.results.nodes[id]);
        let owner = node.map(|n| n.owner.clone());
        if let Some(node) = node {
            if let Some(step) = self.steps.iter_mut().find(|s| s.id == node.owner) {
                step.status = if node.parent.is_none() || node.status == Status::Waiting {
                    node.status
                } else {
                    Status::Running
                };
            }
        }
        let (status, message) = match event {
            RunEvent::Started { total_steps } => (
                Status::Running,
                format!("Run started · {total_steps} top-level steps."),
            ),
            RunEvent::OmittedStep { .. } => return None,
            RunEvent::Span(span) => {
                let node = node?;
                let message = if let Some(index) = node.iteration {
                    format!(
                        "Iteration {} {}.",
                        index + 1,
                        if node.status.active() {
                            "started"
                        } else {
                            "finished"
                        }
                    )
                } else if let Some(reason) =
                    span.loop_finish_reason.filter(|_| node.status.active())
                {
                    format!(
                        "Loop finished · {} iterations · {}.",
                        node.executed.unwrap_or_default(),
                        loop_reason(reason)
                    )
                } else {
                    match node.status {
                        Status::Skipped => "Skipped by run condition.".into(),
                        Status::Failed => "Step failed. Inspect Error for details.".into(),
                        Status::Succeeded => "Step succeeded.".into(),
                        _ => match node.limit {
                            Some(limit) => format!("Loop started · limit {limit}."),
                            None => "Step started.".into(),
                        },
                    }
                };
                (node.status, message)
            }
            RunEvent::Http(HttpEvent::RequestPrepared { .. }) => (
                Status::Running,
                if http.is_some() {
                    "Request prepared · parameters available in Steps."
                } else {
                    "Request prepared · details omitted (retention limit)."
                }
                .into(),
            ),
            RunEvent::Http(HttpEvent::ResponseReceived {
                status, elapsed_ms, ..
            }) => (
                Status::Running,
                format!(
                    "HTTP {status} · {elapsed_ms} ms · {}",
                    if http.is_some() {
                        "response available in Steps."
                    } else {
                        "details omitted (retention limit)."
                    }
                ),
            ),
            RunEvent::Http(HttpEvent::CheckFinished { success, .. }) => {
                if success {
                    (Status::Succeeded, "Response check passed.".into())
                } else {
                    (Status::Failed, "Response check failed.".into())
                }
            }
            RunEvent::OutputExported { .. } => (
                Status::Running,
                "Output extracted · values omitted from logs.".into(),
            ),
            RunEvent::LoopWaiting { index, interval_ms } => (
                Status::Waiting,
                format!("Waiting {interval_ms} ms after iteration {}.", index + 1),
            ),
        };
        Some(Feedback {
            status,
            message,
            step: owner,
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
