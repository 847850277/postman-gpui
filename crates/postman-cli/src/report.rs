use std::{collections::BTreeMap, fmt, time::Instant};

use postman_flow::{
    files::FileKind,
    kernel::{self, LoopFinishReason, LoopKind},
    multi::{CompiledFlow, MultiRun, StepInfo, StepKind},
    HttpEvent,
};
use serde::{Serialize, Serializer};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<kernel::RunOutcome>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepSummary {
    pub step_id: String,
    pub kind: StepKind,
    pub status: StepStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub loop_path: Vec<LoopIteration>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Succeeded,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestReport {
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
    // ActiveLoop retains its internal ID for matching kernel events. Only
    // the projected labels are exposed to live callbacks and final reports.
    fn mask_labels(&mut self, run: &MultiRun<'_>) {
        mask(run, &mut self.step_id);
        mask(run, &mut self.name);
        for frame in &mut self.loop_path {
            mask(run, &mut frame.step_id);
        }
        for name in &mut self.captures {
            mask(run, name);
        }
        if let Some(error) = &mut self.error {
            mask(run, error);
        }
    }

    pub fn display_name(&self) -> String {
        display_name(&self.loop_path, &self.name)
    }

    pub fn summary(&self) -> String {
        let marker = if self.skipped {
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
    sql: Option<postman_flow::sql::SqlRuntime>,
    report: RunReport,
    steps: BTreeMap<String, StepInfo>,
    step_errors: BTreeMap<String, String>,
    loop_specs: BTreeMap<String, (LoopKind, usize)>,
    requests: BTreeMap<String, RequestReport>,
    active_loops: Vec<ActiveLoop>,
}

struct ActiveLoop {
    // Keep the execution ID separate from the label exposed to progress callbacks.
    step_id: String,
    report_index: usize,
    started_at: Instant,
    iteration_started_at: Option<Instant>,
    waiting_since: Option<Instant>,
}

impl ReportBuilder {
    pub(crate) fn new(plan: &CompiledFlow, sql: Option<postman_flow::sql::SqlRuntime>) -> Self {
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
            sql,
            ..Self::default()
        }
    }

    fn protected(&self, label: &str) -> bool {
        self.sql
            .as_ref()
            .is_some_and(|sql| sql.contains_secret(&kernel::FlowValue::from(label)))
    }

    fn redact(&self, text: String) -> String {
        if self.protected(&text) {
            "[REDACTED]".into()
        } else {
            text
        }
    }

    // Rename before recording sensitive outputs so the map and redacted_outputs
    // agree. Never overwrite a public key or a previously masked output.
    fn display_outputs<T>(
        &self,
        mut outputs: BTreeMap<String, T>,
        run: &MultiRun<'_>,
    ) -> BTreeMap<String, T> {
        let private: Vec<_> = outputs
            .keys()
            .filter(|key| self.protected(key) || private_label(run, key))
            .cloned()
            .collect();
        let mut aliases = std::iter::once_with(|| "[REDACTED]".to_owned())
            .chain((2..).map(|n| format!("[REDACTED {n}]")));
        for key in private {
            let alias = aliases
                .find(|name| !outputs.contains_key(name))
                .expect("unbounded aliases");
            let value = outputs.remove(&key).expect("existing output");
            outputs.insert(alias, value);
        }
        outputs
    }

    fn summary(&mut self, id: &str, status: StepStatus) {
        self.report.steps.push(StepSummary {
            step_id: self.redact(id.to_owned()),
            kind: self.steps[id].kind,
            status,
            loop_path: self.path(id),
        });
    }
    pub(crate) fn record_kernel(
        &mut self,
        event: kernel::FlowEvent,
        kind: FileKind,
        run: &MultiRun<'_>,
        progress: &mut impl FnMut(LoopProgress<'_>),
    ) {
        use kernel::FlowEvent as E;
        match event {
            E::StepStarted { step_id } => {
                self.step_errors.remove(&step_id);
                self.start_step(step_id);
            }
            E::StepSkipped { step_id } => {
                if kind == FileKind::Flow {
                    self.summary(&step_id, StepStatus::Skipped);
                }
                let name = self.steps[&step_id].name.clone();
                let reason = "condition evaluated to false";
                if let Some(&(kind, limit)) = self.loop_specs.get(&step_id) {
                    let index = self.new_loop(&step_id, name, kind, limit);
                    let report = &mut self.report.loops[index];
                    report.skipped = true;
                    report.success = true;
                    report.error = Some(format!("Skipped: {reason}"));
                    report.mask_labels(run);
                    progress(LoopProgress::Finished(report));
                } else if self.steps[&step_id].kind == StepKind::Http {
                    let mut request = self.new_request(&step_id, &name);
                    request.success = true;
                    request.skipped = true;
                    request.error = Some(format!("Skipped: {reason}"));
                    self.report.requests.push(request);
                }
            }
            E::StepFailed { failure } => {
                self.step_errors
                    .insert(failure.failed_step, failure.message);
            }
            E::StepFinished { step_id, success } => {
                if kind == FileKind::Flow {
                    self.summary(
                        &step_id,
                        if success {
                            StepStatus::Succeeded
                        } else {
                            StepStatus::Failed
                        },
                    );
                }

                if !self.requests.contains_key(&step_id) && self.active_loop(&step_id).is_none() {
                    self.start_step(step_id.clone());
                }
                let error = (!success).then(|| {
                    let message = self
                        .step_errors
                        .remove(&step_id)
                        .unwrap_or_else(|| "step failed".into());
                    self.redact(message)
                });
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
                    report.mask_labels(run);
                    progress(LoopProgress::Finished(report));
                } else if let Some(mut request) = self.requests.remove(&step_id) {
                    if success {
                        // The kernel verifies the complete export contract, then
                        // emits values in map order. Keep the author's order here.
                        request.captures = self.steps[&step_id].http_exports.clone();
                    }
                    request.success = success;
                    request.error = error;
                    self.report.requests.push(request);
                }
            }
            E::IterationStarted { step_id, index } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    self.finish_wait(active_index);
                    let active = &mut self.active_loops[active_index];
                    active.iteration_started_at = Some(Instant::now());
                    let report = &mut self.report.loops[active.report_index];
                    report.iterations.push(IterationReport {
                        iteration: index + 1,
                        success: false,
                        elapsed_ms: 0,
                        error: None,
                        wait_interval_ms: None,
                        wait_elapsed_ms: None,
                    });
                    report.mask_labels(run);
                    progress(LoopProgress::IterationStarted {
                        report,
                        iteration: index + 1,
                    });
                }
            }
            E::IterationFinished {
                step_id,
                index,
                failures,
            } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    let error = failures.first().map(|f| self.redact(f.message.clone()));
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
                        iteration.success = error.is_none();
                        iteration.error = error;
                    }
                }
            }
            E::LoopWaiting {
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
                    report.mask_labels(run);
                    progress(LoopProgress::Waiting {
                        report,
                        iteration: index + 1,
                        interval_ms,
                    });
                }
            }
            E::LoopFinished {
                step_id,
                total_executed,
                reason,
            } => {
                if let Some(active_index) = self.active_loop(&step_id) {
                    self.finish_wait(active_index);
                    let report =
                        &mut self.report.loops[self.active_loops[active_index].report_index];
                    report.total_executed = total_executed;
                    report.reason = Some(reason);
                }
            }
            E::OutputExported { step_id, name, .. } => {
                self.capture(&step_id, name);
            }
            E::FlowFinished { report } => {
                self.report.success = report.outcome == kernel::RunOutcome::Succeeded;
                // Plain request files expose request errors, without Flow-only metadata.
                if kind == FileKind::Flow {
                    self.report.outcome = Some(report.outcome);
                    for mut failure in report.failures {
                        failure.failed_step = self.redact(failure.failed_step);
                        failure.message = self.redact(failure.message);
                        for frame in &mut failure.iteration {
                            frame.step_id = self.redact(std::mem::take(&mut frame.step_id));
                        }
                        self.report.failures.push(failure);
                    }
                } else if !self.report.success {
                    return;
                }
                for (name, value) in self.display_outputs(report.outputs, run) {
                    let mut output = match kind {
                        FileKind::Http if !value.is_sensitive() => value.to_plain_json(),
                        _ => value.inspection(),
                    };
                    if value.is_sensitive()
                        || run.is_sensitive_output(&name, &output)
                        || self
                            .sql
                            .as_ref()
                            .is_some_and(|runtime| runtime.contains_secret(&value))
                    {
                        self.report.redacted_outputs.push(name.clone());
                        output = Value::from("[REDACTED]");
                    }
                    self.report.outputs.insert(name, output);
                }
            }
            E::LoopStarted { .. } | E::Log { .. } | E::FlowStarted { .. } => (),
        }
    }
    fn start_step(&mut self, step_id: String) {
        let name = self.steps[&step_id].name.clone();
        if let Some(&(kind, limit)) = self.loop_specs.get(&step_id) {
            let report_index = self.new_loop(&step_id, name, kind, limit);
            self.active_loops.push(ActiveLoop {
                step_id,
                report_index,
                started_at: Instant::now(),
                iteration_started_at: None,
                waiting_since: None,
            });
        } else if self.steps[&step_id].kind == StepKind::Http {
            let request = self.new_request(&step_id, &name);
            self.requests.insert(step_id, request);
        }
    }
    fn capture(&mut self, step_id: &str, name: String) {
        let name = self.redact(name);
        if let Some(active_index) = self.active_loop(step_id) {
            self.report.loops[self.active_loops[active_index].report_index]
                .captures
                .push(name);
        }
    }

    fn path(&self, id: &str) -> Vec<LoopIteration> {
        self.active_loops
            .iter()
            .filter(|active| active.step_id != id)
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
            .position(|active| active.step_id == step_id)
    }

    fn finish_wait(&mut self, active_index: usize) {
        let active = &mut self.active_loops[active_index];
        if let Some(started) = active.waiting_since.take() {
            if let Some(iteration) = self.report.loops[active.report_index].iterations.last_mut() {
                iteration.wait_elapsed_ms = Some(started.elapsed().as_millis());
            }
        }
    }

    fn new_loop(&mut self, id: &str, name: String, kind: LoopKind, limit: usize) -> usize {
        let report = LoopReport {
            name: self.redact(step_name(id, &name)),
            step_id: self.redact(id.to_owned()),
            kind,
            limit,
            loop_path: self.path(id),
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
            name: self.redact(step_name(id, name)),
            success: false,
            skipped: false,
            status: None,
            elapsed_ms: None,
            assertions: Vec::new(),
            captures: Vec::new(),
            error: None,
            loop_path: self.path(id),
        }
    }

    pub(crate) fn record_http(&mut self, event: HttpEvent) {
        match event {
            HttpEvent::RequestPrepared { .. } => {}
            HttpEvent::ResponseReceived {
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
            HttpEvent::CheckFinished {
                step_id,
                check,
                success,
                message,
                ..
            } => {
                let expression = self.redact(check);
                let message = message.map(|text| self.redact(text));
                if let Some(request) = self.requests.get_mut(&step_id) {
                    request.assertions.push(AssertionReport {
                        expression,
                        success,
                        message,
                    });
                }
            }
        }
    }
    pub(crate) fn finish(mut self, run: &MultiRun<'_>) -> RunReport {
        // A later request can identify a credential that was public at the
        // time an earlier step, capture or assertion was recorded.
        let mask = |text: &mut String| mask(run, text);
        let mask_path = |path: &mut Vec<LoopIteration>| {
            for frame in path {
                mask(&mut frame.step_id);
            }
        };
        for step in &mut self.report.steps {
            mask(&mut step.step_id);
            mask_path(&mut step.loop_path);
        }
        for request in &mut self.report.requests {
            mask(&mut request.name);
            mask_path(&mut request.loop_path);
            request.captures.iter_mut().for_each(mask);
            request.error.iter_mut().for_each(mask);
            for assertion in &mut request.assertions {
                mask(&mut assertion.expression);
                assertion.message.iter_mut().for_each(mask);
            }
        }
        for report in &mut self.report.loops {
            report.mask_labels(run);
            for iteration in &mut report.iterations {
                iteration.error.iter_mut().for_each(mask);
            }
        }
        for failure in &mut self.report.failures {
            mask(&mut failure.failed_step);
            mask(&mut failure.message);
            for frame in &mut failure.iteration {
                mask(&mut frame.step_id);
            }
        }
        self.report
    }
}

fn mask(run: &MultiRun<'_>, text: &mut String) {
    if private_label(run, text) {
        *text = "[REDACTED]".into();
    }
}

fn private_label(run: &MultiRun<'_>, label: &str) -> bool {
    // A credential-like field name ("token") is useful metadata. Hide it
    // only if the label itself contains a known credential.
    run.is_sensitive_output("", &Value::from(label))
}
