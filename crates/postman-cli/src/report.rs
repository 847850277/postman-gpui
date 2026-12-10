use std::{collections::BTreeMap, fmt, time::Instant};

use postman_flow::{
    kernel,
    multi::{CompiledFlow, StepInfo, StepKind},
};
use postman_flow::{FlowEvent, LoopFinishReason, LoopKind, StepOutcome};
use serde::{Serialize, Serializer};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<kernel::RunOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<kernel::OutcomeReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<kernel::IterationFailure>,
    pub success: bool,
    pub requests: Vec<RequestReport>,
    /// Each loop invocation, including repeated invocations inside an outer loop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<LoopReport>,
    /// Declared flow returns. Sensitive values are replaced before entering the report.
    pub outputs: BTreeMap<String, serde_json::Value>,
    pub redacted_outputs: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<CleanupReport>,
}
impl RunReport {
    /// Revisit every report projection after the run has discovered all secrets.
    /// The same reason, label or error can appear in several independent views.
    pub(crate) fn redact(&mut self, sensitive: impl Fn(&str, &serde_json::Value) -> bool) {
        let text = |s: &mut String| {
            if sensitive("", &serde_json::Value::String(s.clone())) {
                *s = "[REDACTED]".into();
            }
        };
        let path = |p: &mut Vec<LoopIteration>| {
            for location in p {
                text(&mut location.step_id);
            }
        };
        if let Some(outcomes) = &mut self.outcomes {
            for c in &mut outcomes.steps {
                c.redact_labels(text);
            }
        }
        for step in &mut self.steps {
            text(&mut step.step_id);
            path(&mut step.loop_path);
            step.group_path.iter_mut().for_each(text);
            if let Some(c) = &mut step.classification {
                c.redact_labels(text);
            }
            if let Some(source) = &mut step.source {
                source.redact_labels(text);
            }
        }
        for failure in &mut self.failures {
            text(&mut failure.failed_step);
            text(&mut failure.code);
            text(&mut failure.message);
            for location in &mut failure.iteration {
                text(&mut location.step_id);
            }
        }
        for request in &mut self.requests {
            text(&mut request.name);
            path(&mut request.loop_path);
            request.captures.iter_mut().for_each(text);
            if let Some(error) = &mut request.error {
                text(error);
            }
            for assertion in &mut request.assertions {
                text(&mut assertion.expression);
                if let Some(message) = &mut assertion.message {
                    text(message);
                }
            }
        }
        for loop_report in &mut self.loops {
            text(&mut loop_report.step_id);
            text(&mut loop_report.name);
            path(&mut loop_report.loop_path);
            loop_report.captures.iter_mut().for_each(text);
            if let Some(error) = &mut loop_report.error {
                text(error);
            }
            for iteration in &mut loop_report.iterations {
                if let Some(error) = &mut iteration.error {
                    text(error);
                }
            }
        }
        for cleanup in &mut self.cleanup {
            text(&mut cleanup.step_id);
            cleanup.group_path.iter_mut().for_each(text);
        }
        self.redacted_outputs.iter_mut().for_each(text);
        self.outputs = std::mem::take(&mut self.outputs)
            .into_iter()
            .map(|(mut name, mut value)| {
                if sensitive(&name, &value) {
                    value = serde_json::Value::String("[REDACTED]".into());
                    if !self.redacted_outputs.contains(&name) {
                        self.redacted_outputs.push(name.clone());
                    }
                }
                text(&mut name);
                (name, value)
            })
            .collect();
        self.redacted_outputs.iter_mut().for_each(text);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupReport {
    pub step_id: String,
    pub group_path: Vec<String>,
    pub success: bool,
    pub failure_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepSummary {
    pub step_id: String,
    pub kind: StepKind,
    pub status: StepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification: Option<kernel::StepClassification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<postman_flow::multi::SourceLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub loop_path: Vec<LoopIteration>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_path: Vec<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Succeeded,
    Blocked,
    Xfail,
    Xpass,
    Cancelled,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification: Option<kernel::StepClassificationKind>,
    pub name: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skipped: bool,
    pub status: Option<u16>,
    pub elapsed_ms: Option<u128>,
    pub assertions: Vec<AssertionReport>,
    pub captures: Vec<String>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_path: Vec<LoopIteration>,
}

impl RequestReport {
    pub fn display_name(&self) -> String {
        display_name(&self.loop_path, &self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssertionReport {
    pub expression: String,
    pub success: bool,
    pub message: Option<String>,
}

/// A one-based iteration number identifying an enclosing loop invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoopIteration {
    pub step_id: String,
    pub iteration: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IterationReport {
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocked: bool,
    pub iteration: usize,
    pub success: bool,
    /// Body execution time, excluding the following polling wait.
    pub elapsed_ms: u128,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_interval_ms: Option<u64>,
    /// Actual wait observed by the CLI, including a wait cut short by the loop deadline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_elapsed_ms: Option<u128>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoopReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification: Option<kernel::StepClassificationKind>,
    pub step_id: String,
    pub name: String,
    #[serde(serialize_with = "serialize_loop_kind")]
    pub kind: LoopKind,
    pub limit: usize,
    pub loop_path: Vec<LoopIteration>,
    pub total_executed: usize,
    pub elapsed_ms: u128,
    pub success: bool,
    pub skipped: bool,
    #[serde(serialize_with = "serialize_loop_reason")]
    pub reason: Option<LoopFinishReason>,
    pub iterations: Vec<IterationReport>,
    pub captures: Vec<String>,
    pub error: Option<String>,
}

impl LoopReport {
    pub fn display_name(&self) -> String {
        display_name(&self.loop_path, &self.name)
    }

    pub fn summary(&self) -> String {
        let marker = if self.classification.is_some_and(|c| {
            matches!(
                c,
                kernel::StepClassificationKind::Blocked
                    | kernel::StepClassificationKind::SkippedPrecondition
            )
        }) {
            "BLOCKED"
        } else if self.skipped {
            "SKIPPED"
        } else if self.success {
            "PASS"
        } else {
            "FAIL"
        };
        let reason = self
            .reason
            .map(loop_reason_name)
            .unwrap_or(if self.skipped {
                "skipped"
            } else {
                "unfinished"
            });
        format!(
            "{marker} LOOP {} [{}/{}] — {reason} ({} ms)",
            self.display_name(),
            self.total_executed,
            self.limit,
            self.elapsed_ms
        )
    }
}

/// Live loop progress. Callbacks must return promptly because they run on the event consumer.
#[derive(Debug)]
pub enum LoopProgress<'a> {
    IterationStarted {
        report: &'a LoopReport,
        iteration: usize,
    },
    Waiting {
        report: &'a LoopReport,
        iteration: usize,
        interval_ms: u64,
    },
    Finished(&'a LoopReport),
}

impl fmt::Display for LoopProgress<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IterationStarted { report, iteration } => write!(
                f,
                "LOOP {} [{iteration}/{}] — running",
                report.display_name(),
                report.limit
            ),
            Self::Waiting {
                report,
                iteration,
                interval_ms,
            } => write!(
                f,
                "WAIT {} [{iteration}/{}] — interval {interval_ms} ms",
                report.display_name(),
                report.limit
            ),
            Self::Finished(report) => {
                write!(f, "{}", report.summary())?;
                if let Some(error) = &report.error {
                    write!(f, "\n  {error}")?;
                }
                Ok(())
            }
        }
    }
}

fn display_name(path: &[LoopIteration], name: &str) -> String {
    let mut display = String::new();
    for item in path {
        use fmt::Write;
        let _ = write!(
            display,
            "{}[{}/{}] > ",
            item.step_id, item.iteration, item.limit
        );
    }
    display.push_str(name);
    display
}

fn step_name(id: &str, name: &str) -> String {
    if name.is_empty() || name == id {
        id.to_owned()
    } else {
        format!("{id} ({name})")
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn serialize_loop_kind<S: Serializer>(kind: &LoopKind, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(match kind {
        LoopKind::ForEach => "for_each",
        LoopKind::RepeatUntil => "repeat_until",
    })
}

fn loop_reason_name(reason: LoopFinishReason) -> &'static str {
    match reason {
        LoopFinishReason::Completed => "completed",
        LoopFinishReason::Blocked => "blocked",
        LoopFinishReason::ConditionMet => "condition_met",
        LoopFinishReason::FailureCondition => "failure_condition",
        LoopFinishReason::MaxIterations => "max_iterations",
        LoopFinishReason::Timeout => "timeout",
        LoopFinishReason::StepFailed => "step_failed",
        LoopFinishReason::Cancelled => "cancelled",
    }
}

fn serialize_loop_reason<S: Serializer>(
    reason: &Option<LoopFinishReason>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    reason.map(loop_reason_name).serialize(serializer)
}

#[derive(Default)]
pub(crate) struct ReportBuilder {
    report: RunReport,
    steps: BTreeMap<String, StepInfo>,
    step_errors: BTreeMap<String, String>,
    loop_specs: BTreeMap<String, (LoopKind, usize)>,
    requests: BTreeMap<String, RequestReport>,
    active_loops: Vec<ActiveLoop>,
    groups: Vec<String>,
}

struct ActiveLoop {
    report_index: usize,
    started_at: Instant,
    iteration_started_at: Option<Instant>,
    waiting_since: Option<Instant>,
}

impl ReportBuilder {
    pub(crate) fn new(plan: &CompiledFlow) -> Self {
        let loop_specs = plan
            .steps()
            .iter()
            .filter_map(|(id, info)| {
                let kind = match info.kind {
                    StepKind::ForEach => LoopKind::ForEach,
                    StepKind::RepeatUntil => LoopKind::RepeatUntil,
                    _ => return None,
                };
                Some((id.clone(), (kind, info.limit?)))
            })
            .collect();
        Self {
            steps: plan.steps().clone(),
            loop_specs,
            ..Self::default()
        }
    }

    fn summary(&mut self, id: &str, status: StepStatus) {
        let mut path = self.path();
        path.retain(|item| item.step_id != id);
        self.report.steps.push(StepSummary {
            step_id: id.to_owned(),
            kind: self.steps[id].kind,
            status,
            classification: None,
            source: self.steps[id].source.clone(),
            loop_path: path,
            group_path: self.groups.clone(),
        });
    }
    pub(crate) fn record_kernel(
        &mut self,
        event: kernel::FlowEvent,
        progress: &mut impl FnMut(LoopProgress<'_>),
    ) {
        use kernel::FlowEvent as E;
        // Only HTTP and loops enter the legacy request/loop report fields.
        let legacy_report = |kind| {
            matches!(
                kind,
                StepKind::Http | StepKind::ForEach | StepKind::RepeatUntil
            )
        };
        let projected = match event {
            E::StepClassified { classification } => {
                use kernel::StepClassificationKind as C;
                let kind = classification.outcome;
                if let Some(step) = self
                    .report
                    .steps
                    .iter_mut()
                    .rev()
                    .find(|s| s.step_id == classification.step_id)
                {
                    step.status = match kind {
                        C::Passed => StepStatus::Succeeded,
                        C::Failed => StepStatus::Failed,
                        C::Skipped => StepStatus::Skipped,
                        C::Blocked | C::SkippedPrecondition => StepStatus::Blocked,
                        C::Xfail => StepStatus::Xfail,
                        C::Xpass => StepStatus::Xpass,
                        C::Cancelled => StepStatus::Cancelled,
                    };
                    step.classification = Some(classification.as_ref().clone());
                }
                let accepted = matches!(kind, C::Passed | C::Xfail | C::Xpass | C::Skipped);
                let name = step_name(
                    &classification.step_id,
                    &self.steps[&classification.step_id].name,
                );
                if let Some(request) = self
                    .report
                    .requests
                    .iter_mut()
                    .rev()
                    .find(|r| r.name == name)
                {
                    request.classification = Some(kind);
                    request.success = accepted;
                    if matches!(kind, C::Blocked | C::SkippedPrecondition) {
                        request.error = classification.reason.clone();
                    }
                }
                if let Some(report) = self
                    .report
                    .loops
                    .iter_mut()
                    .rev()
                    .find(|r| r.step_id == classification.step_id)
                {
                    report.classification = Some(kind);
                    report.success = accepted;
                }
                if matches!(kind, C::Blocked | C::SkippedPrecondition) {
                    for location in &classification.iteration {
                        if let Some(index) = self.active_loop(&location.step_id) {
                            if let Some(iteration) = self.report.loops
                                [self.active_loops[index].report_index]
                                .iterations
                                .last_mut()
                            {
                                iteration.blocked = true;
                                iteration.success = false;
                            }
                        }
                    }
                }
                return;
            }
            E::AssertionEvaluated { .. } => return,
            E::GroupStarted { step_id } => {
                self.groups.push(step_id);
                return;
            }
            E::GroupFinished { .. } => {
                self.groups.pop();
                return;
            }
            E::CleanupStarted { .. } => return,
            E::CleanupFinished {
                step_id,
                success,
                failure_count,
            } => {
                self.report.cleanup.push(CleanupReport {
                    step_id,
                    group_path: self.groups.clone(),
                    success,
                    failure_count,
                });
                return;
            }
            E::StepStarted { step_id } => {
                self.step_errors.remove(&step_id);
                let info = &self.steps[&step_id];
                if !legacy_report(info.kind) {
                    return;
                }
                FlowEvent::StepStarted {
                    name: info.name.clone(),
                    step_id,
                }
            }
            E::StepSkipped { step_id } => {
                self.summary(&step_id, StepStatus::Skipped);
                let info = &self.steps[&step_id];
                if !legacy_report(info.kind) {
                    return;
                }
                FlowEvent::StepSkipped {
                    name: info.name.clone(),
                    step_id,
                    reason: "condition evaluated to false".into(),
                }
            }
            E::StepFailed { failure } => {
                self.step_errors
                    .insert(failure.failed_step, failure.message);
                return;
            }
            E::StepFinished { step_id, success } => {
                self.summary(
                    &step_id,
                    if success {
                        StepStatus::Succeeded
                    } else {
                        StepStatus::Failed
                    },
                );
                let info = &self.steps[&step_id];
                if !legacy_report(info.kind) {
                    return;
                }
                if !self.requests.contains_key(&step_id) && self.active_loop(&step_id).is_none() {
                    self.record(
                        FlowEvent::StepStarted {
                            name: info.name.clone(),
                            step_id: step_id.clone(),
                        },
                        progress,
                    );
                }
                let outcome = if success {
                    StepOutcome::Succeeded
                } else {
                    StepOutcome::Failed {
                        message: self
                            .step_errors
                            .remove(&step_id)
                            .unwrap_or_else(|| "step failed".into()),
                    }
                };
                FlowEvent::StepFinished { step_id, outcome }
            }
            E::IterationStarted { step_id, index } => {
                FlowEvent::IterationStarted { step_id, index }
            }
            E::IterationFinished {
                step_id,
                index,
                failures,
            } => FlowEvent::IterationFinished {
                step_id,
                index,
                outcome: failures
                    .first()
                    .map_or(StepOutcome::Succeeded, |f| StepOutcome::Failed {
                        message: f.message.clone(),
                    }),
            },
            E::LoopWaiting {
                step_id,
                index,
                interval_ms,
            } => FlowEvent::LoopWaiting {
                step_id,
                index,
                interval_ms,
            },
            E::LoopFinished {
                step_id,
                total_executed,
                reason,
            } => {
                let reason = match reason {
                    kernel::LoopFinishReason::Completed => LoopFinishReason::Completed,
                    kernel::LoopFinishReason::Blocked => LoopFinishReason::Blocked,
                    kernel::LoopFinishReason::ConditionMet => LoopFinishReason::ConditionMet,
                    kernel::LoopFinishReason::FailureCondition => {
                        LoopFinishReason::FailureCondition
                    }
                    kernel::LoopFinishReason::MaxIterations => LoopFinishReason::MaxIterations,
                    kernel::LoopFinishReason::Timeout => LoopFinishReason::Timeout,
                    kernel::LoopFinishReason::StepFailed => LoopFinishReason::StepFailed,
                    kernel::LoopFinishReason::Cancelled => LoopFinishReason::Cancelled,
                };
                FlowEvent::LoopFinished {
                    step_id,
                    total_executed,
                    reason,
                    success: matches!(
                        reason,
                        LoopFinishReason::Completed | LoopFinishReason::ConditionMet
                    ),
                }
            }
            E::OutputExported { step_id, name, .. } => {
                self.capture(&step_id, name);
                return;
            }
            E::FlowFinished { report } => {
                self.report.success = report.outcome == kernel::RunOutcome::Succeeded;
                self.report.outcome = Some(report.outcome);
                self.report.failures = report.failures;
                self.report.outcomes = report.outcomes;
                for (name, value) in report.outputs {
                    if value.is_sensitive() {
                        self.report.redacted_outputs.push(name.clone());
                    }
                    self.report.outputs.insert(name, value.inspection());
                }
                return;
            }
            E::LoopStarted { .. } | E::Log { .. } | E::FlowStarted { .. } => return,
        };
        self.record(projected, progress);
    }

    fn capture(&mut self, step_id: &str, name: String) {
        if let Some(active_index) = self.active_loop(step_id) {
            self.report.loops[self.active_loops[active_index].report_index]
                .captures
                .push(name);
        } else if let Some(request) = self.requests.get_mut(step_id) {
            request.captures.push(name);
        }
    }

    fn path(&self) -> Vec<LoopIteration> {
        self.active_loops
            .iter()
            .filter_map(|active| {
                let report = &self.report.loops[active.report_index];
                report.iterations.last().map(|iteration| LoopIteration {
                    step_id: report.step_id.clone(),
                    iteration: iteration.iteration,
                    limit: report.limit,
                })
            })
            .collect()
    }

    fn active_loop(&self, step_id: &str) -> Option<usize> {
        self.active_loops
            .iter()
            .position(|active| self.report.loops[active.report_index].step_id == step_id)
    }

    fn finish_wait(&mut self, active_index: usize) {
        let active = &mut self.active_loops[active_index];
        if let Some(started) = active.waiting_since.take() {
            if let Some(iteration) = self.report.loops[active.report_index].iterations.last_mut() {
                iteration.wait_elapsed_ms = Some(started.elapsed().as_millis());
            }
        }
    }

    fn new_loop(&mut self, id: String, name: String, kind: LoopKind, limit: usize) -> usize {
        let report = LoopReport {
            classification: None,
            name: step_name(&id, &name),
            step_id: id,
            kind,
            limit,
            loop_path: self.path(),
            total_executed: 0,
            elapsed_ms: 0,
            success: false,
            skipped: false,
            reason: None,
            iterations: Vec::new(),
            captures: Vec::new(),
            error: None,
        };
        let index = self.report.loops.len();
        self.report.loops.push(report);
        index
    }

    fn new_request(&self, id: &str, name: &str) -> RequestReport {
        RequestReport {
            classification: None,
            name: step_name(id, name),
            success: false,
            skipped: false,
            status: None,
            elapsed_ms: None,
            assertions: Vec::new(),
            captures: Vec::new(),
            error: None,
            loop_path: self.path(),
        }
    }

    pub(crate) fn record(&mut self, event: FlowEvent, progress: &mut impl FnMut(LoopProgress<'_>)) {
        match event {
            FlowEvent::FlowStarted { .. } | FlowEvent::RequestPrepared { .. } => {}
            FlowEvent::StepStarted { step_id, name } => {
                if let Some(&(kind, limit)) = self.loop_specs.get(&step_id) {
                    let report_index = self.new_loop(step_id, name, kind, limit);
                    self.active_loops.push(ActiveLoop {
                        report_index,
                        started_at: Instant::now(),
                        iteration_started_at: None,
                        waiting_since: None,
                    });
                } else {
                    let request = self.new_request(&step_id, &name);
                    self.requests.insert(step_id, request);
                }
            }
            FlowEvent::StepSkipped {
                step_id,
                name,
                reason,
            } => {
                if let Some(&(kind, limit)) = self.loop_specs.get(&step_id) {
                    let index = self.new_loop(step_id, name, kind, limit);
                    let report = &mut self.report.loops[index];
                    report.skipped = true;
                    report.success = true;
                    report.error = Some(format!("Skipped: {reason}"));
                    progress(LoopProgress::Finished(report));
                } else {
                    let mut request = self.new_request(&step_id, &name);
                    request.success = true;
                    request.skipped = true;
                    request.error = Some(format!("Skipped: {reason}"));
                    self.report.requests.push(request);
                }
            }
            FlowEvent::ResponseReceived {
                step_id,
                status,
                elapsed_ms,
                ..
            } => {
                if let Some(request) = self.requests.get_mut(&step_id) {
                    request.status = Some(status);
                    request.elapsed_ms = Some(elapsed_ms);
                }
            }
            FlowEvent::CheckFinished {
                step_id,
                check,
                success,
                message,
                ..
            } => {
                if let Some(request) = self.requests.get_mut(&step_id) {
                    request.assertions.push(AssertionReport {
                        expression: check,
                        success,
                        message,
                    });
                }
            }
            FlowEvent::OutputExported { step_id, name, .. } => self.capture(&step_id, name),
            FlowEvent::StepFinished { step_id, outcome } => {
                let (success, error) = match outcome {
                    StepOutcome::Succeeded => (true, None),
                    StepOutcome::Failed { message } => (false, Some(message)),
                };
                if let Some(active_index) = self.active_loop(&step_id) {
                    self.finish_wait(active_index);
                    let active = self.active_loops.remove(active_index);
                    let report = &mut self.report.loops[active.report_index];
                    report.elapsed_ms = active.started_at.elapsed().as_millis();
                    report.success = success;
                    report.error = error;
                    // Guard or item-resolution failures can precede LoopStarted/LoopFinished.
                    if report.reason.is_none() && !success {
                        report.reason = Some(LoopFinishReason::StepFailed);
                    }
                    progress(LoopProgress::Finished(report));
                } else if let Some(mut request) = self.requests.remove(&step_id) {
                    request.success = success;
                    request.error = error;
                    self.report.requests.push(request);
                }
            }
            FlowEvent::LoopStarted {
                step_id,
                kind,
                limit,
            } => {
                if let Some(index) = self.active_loop(&step_id) {
                    let report = &mut self.report.loops[self.active_loops[index].report_index];
                    report.kind = kind;
                    report.limit = limit;
                }
            }
            FlowEvent::IterationStarted { step_id, index } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    self.finish_wait(active_index);
                    let active = &mut self.active_loops[active_index];
                    active.iteration_started_at = Some(Instant::now());
                    let report = &mut self.report.loops[active.report_index];
                    report.iterations.push(IterationReport {
                        blocked: false,
                        iteration: index + 1,
                        success: false,
                        elapsed_ms: 0,
                        error: None,
                        wait_interval_ms: None,
                        wait_elapsed_ms: None,
                    });
                    progress(LoopProgress::IterationStarted {
                        report,
                        iteration: index + 1,
                    });
                }
            }
            FlowEvent::IterationFinished {
                step_id,
                index,
                outcome,
            } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    let active = &mut self.active_loops[active_index];
                    let elapsed = active
                        .iteration_started_at
                        .take()
                        .map(|start| start.elapsed().as_millis())
                        .unwrap_or(0);
                    if let Some(iteration) = self.report.loops[active.report_index]
                        .iterations
                        .last_mut()
                        .filter(|iteration| iteration.iteration == index + 1)
                    {
                        iteration.elapsed_ms = elapsed;
                        match outcome {
                            StepOutcome::Succeeded => iteration.success = !iteration.blocked,
                            StepOutcome::Failed { message } => iteration.error = Some(message),
                        }
                    }
                }
            }
            FlowEvent::LoopWaiting {
                step_id,
                index,
                interval_ms,
            } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    let active = &mut self.active_loops[active_index];
                    active.waiting_since = Some(Instant::now());
                    let report = &mut self.report.loops[active.report_index];
                    if let Some(iteration) = report.iterations.last_mut() {
                        iteration.wait_interval_ms = Some(interval_ms);
                    }
                    progress(LoopProgress::Waiting {
                        report,
                        iteration: index + 1,
                        interval_ms,
                    });
                }
            }
            FlowEvent::LoopFinished {
                step_id,
                total_executed,
                reason,
                success,
            } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    self.finish_wait(active_index);
                    let report =
                        &mut self.report.loops[self.active_loops[active_index].report_index];
                    report.total_executed = total_executed;
                    report.reason = Some(reason);
                    report.success = success;
                }
            }
            FlowEvent::FlowFinished { success, outputs } => {
                self.report.success = success;
                if success {
                    for (name, output) in outputs {
                        let value = if output.is_sensitive() {
                            self.report.redacted_outputs.push(name.clone());
                            serde_json::Value::String("[REDACTED]".into())
                        } else {
                            output.value().clone()
                        };
                        self.report.outputs.insert(name, value);
                    }
                }
            }
        }
    }

    pub(crate) fn finish(self) -> RunReport {
        self.report
    }
}
