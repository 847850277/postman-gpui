use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
};

use postman_flow::{
    files::FileKind,
    kernel::{self, LoopFinishReason, LoopKind},
    multi::{
        trace::{Attribute, SpanId, SpanStatus, TraceSpan, TraceUpdate},
        CompiledFlow, ExecutionTrace, MultiEvent, MultiRun, MultiSession, StepInfo, StepKind,
    },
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
    /// Engine wait time, including a wait cut short by the loop deadline.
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
    // Invocation IDs stay separate from the labels exposed to callbacks.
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

    fn mask_all(&mut self, run: &MultiRun<'_>) {
        self.mask_labels(run);
        for iteration in &mut self.iterations {
            if let Some(error) = &mut iteration.error {
                mask(run, error);
            }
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

struct TraceStep<'a> {
    span: &'a TraceSpan,
    path: Vec<LoopIteration>,
    iterations: Vec<(usize, &'a TraceSpan)>,
}

/// Local evidence and fallback state for invocations outside the trace budget.
struct Invocation {
    id: String,
    status: StepStatus,
    parent: Option<(usize, usize)>,
    loop_index: Option<usize>,
    request_index: Option<usize>,
    error: Option<String>,
}

// Track only still-public errors of open loops. Repeated failures share a
// single lookup, even if each iteration handles sensitive input.
#[derive(Default)]
struct ProgressErrors {
    revision: u64,
    probes_left: usize,
    withheld: Vec<(usize, String)>,
    public: HashMap<String, Vec<usize>>,
}

impl ProgressErrors {
    fn remember(&mut self, index: usize, message: &str) {
        if message != "[REDACTED]" {
            // Pay for bucket traversal, including the minimum allocation for
            // a single entry. Defer excess messages to the final pass.
            self.probes_left += 3;
            self.public
                .entry(message.to_owned())
                .or_default()
                .push(index);
        }
    }

    fn refresh(
        &mut self,
        revision: u64,
        iterations: &mut [IterationReport],
        mut sensitive: impl FnMut(&str) -> bool,
    ) {
        if self.revision == revision {
            return;
        }
        self.revision = revision;
        let cost = self.public.capacity();
        if self.probes_left < cost {
            for positions in std::mem::take(&mut self.public).into_values() {
                for index in positions {
                    if let Some(error) = iterations[index].error.replace("[REDACTED]".into()) {
                        self.withheld.push((index, error));
                    }
                }
            }
            return;
        }
        self.probes_left -= cost;
        self.public.retain(|error, positions| {
            if !sensitive(error) {
                return true;
            }
            for &index in positions.iter() {
                iterations[index].error = Some("[REDACTED]".into());
            }
            false
        });
        // HashMap::retain walks empty buckets too. Compact after bulk
        // redaction so later revisions only traverse the remaining history.
        if self.public.len() < cost / 4 {
            self.public.shrink_to_fit();
        }
    }
}

pub(crate) struct ReportBuilder<'a> {
    sql: Option<postman_flow::sql::SqlRuntime>,
    kind: FileKind,
    steps: &'a BTreeMap<String, StepInfo>,
    open: Vec<Invocation>,
    path: Vec<kernel::IterationLocation>,
    progress_errors: Vec<ProgressErrors>,
    completed: Vec<Invocation>,
    failure_slots: HashMap<SpanId, usize>,
    report: RunReport,
}

impl<'a> ReportBuilder<'a> {
    pub(crate) fn new(plan: &'a CompiledFlow, kind: FileKind, session: &MultiSession) -> Self {
        Self {
            steps: plan.steps(),
            kind,
            sql: session.sql.clone(),
            open: Vec::new(),
            path: Vec::new(),
            progress_errors: Vec::new(),
            completed: Vec::new(),
            failure_slots: HashMap::new(),
            report: RunReport::default(),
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

    fn active_loop(&self) -> Option<usize> {
        self.open.last()?.loop_index
    }

    fn path(&self, parent: Option<(usize, usize)>) -> Vec<LoopIteration> {
        let Some((index, iteration)) = parent else {
            return Vec::new();
        };
        let owner = &self.report.loops[index];
        let mut path = owner.loop_path.clone();
        path.push(LoopIteration {
            step_id: owner.step_id.clone(),
            iteration,
            limit: owner.limit,
        });
        path
    }

    fn open_step(&mut self, id: String) {
        let info = &self.steps[&id];
        let parent = self
            .active_loop()
            .map(|i| (i, self.report.loops[i].iterations.len()));
        let name = self.redact(step_name(&id, &info.name));
        let mut invocation = Invocation {
            id,
            parent,
            status: StepStatus::Failed,
            loop_index: None,
            request_index: None,
            error: None,
        };
        match info.kind {
            StepKind::ForEach | StepKind::RepeatUntil => {
                self.progress_errors.push(ProgressErrors::default());
                invocation.loop_index = Some(self.report.loops.len());
                self.report.loops.push(LoopReport {
                    step_id: self.redact(invocation.id.clone()),
                    name,
                    kind: if info.kind == StepKind::ForEach {
                        LoopKind::ForEach
                    } else {
                        LoopKind::RepeatUntil
                    },
                    limit: info.limit.unwrap_or_default(),
                    loop_path: self.path(parent),
                    total_executed: 0,
                    elapsed_ms: 0,
                    success: false,
                    skipped: false,
                    reason: None,
                    iterations: Vec::new(),
                    captures: Vec::new(),
                    error: None,
                });
            }
            StepKind::Http => {
                invocation.request_index = Some(self.report.requests.len());
                self.report.requests.push(RequestReport {
                    name,
                    success: false,
                    skipped: false,
                    status: None,
                    elapsed_ms: None,
                    assertions: Vec::new(),
                    captures: Vec::new(),
                    error: None,
                    loop_path: Vec::new(),
                })
            }
            _ => {}
        }
        self.open.push(invocation);
    }

    fn close_step(
        &mut self,
        fallback: StepStatus,
        span: Option<&TraceSpan>,
        run: &MultiRun<'_>,
        progress: &mut impl FnMut(LoopProgress<'_>),
    ) {
        let mut step = self.open.pop().expect("step invocation");
        step.status = span.map_or(fallback, step_status);
        match step.status {
            StepStatus::Skipped => {
                step.error = Some("Skipped: condition evaluated to false".into())
            }
            StepStatus::Failed if step.error.is_none() => step.error = Some("step failed".into()),
            _ => {}
        }
        if let Some(i) = step.loop_index {
            let report = &mut self.report.loops[i];
            report.success = step.status != StepStatus::Failed;
            report.skipped = step.status == StepStatus::Skipped;
            report.error = step.error.take();
            if let Some(span) = span {
                report.apply_span(span);
            }
            if !report.success && report.reason.is_none() {
                report.reason = Some(LoopFinishReason::StepFailed);
            }
            for (index, error) in self.progress_errors.pop().unwrap().withheld {
                report.iterations[index].error = Some(error);
            }
            report.mask_all(run);
            progress(LoopProgress::Finished(report));
        }
        self.completed.push(step);
    }

    fn progress_report(&mut self, i: usize, run: &MultiRun<'_>) -> &mut LoopReport {
        let report = &mut self.report.loops[i];
        report.mask_labels(run);
        self.progress_errors.last_mut().unwrap().refresh(
            run.credential_revision(),
            &mut report.iterations,
            |error| private_label(run, error),
        );
        report
    }

    pub(crate) fn record(
        &mut self,
        item: Result<MultiEvent, String>,
        trace: &mut postman_flow::multi::ExecutionTraceBuilder<'_>,
        run: &MultiRun<'_>,
        progress: &mut impl FnMut(LoopProgress<'_>),
    ) -> Result<(), String> {
        use kernel::FlowEvent as E;
        let update = trace.observe(&item, Some(run));
        let span = update.and_then(|u| u.span);
        let event = match item? {
            MultiEvent::Kernel(event) => event,
            MultiEvent::Http(event) => {
                self.record_http(event);
                return Ok(());
            }
        };
        match event {
            E::StepStarted { step_id } => self.open_step(step_id),
            E::StepSkipped { step_id } => {
                self.open_step(step_id);
                self.close_step(StepStatus::Skipped, span, run, progress);
            }
            E::StepFailed { failure } => {
                // Propagation can replay a failure from a previous invocation of
                // this step. A missing snapshot alone also occurs at the update cap.
                if failure.iteration != self.path {
                    return Ok(());
                }
                if self.open.len() == self.path.len() {
                    // A guard can fail before StepStarted.
                    self.open_step(failure.failed_step.clone());
                }
                let Some(step) = self.open.last() else {
                    return Ok(());
                };
                if step.id != failure.failed_step || step.error.is_some() {
                    return Ok(());
                }
                // The summary counts each distinct failure once, in the same
                // order as the kernel's final list of exact codes and messages.
                if let Some(TraceUpdate {
                    span: Some(span),
                    summary,
                    ..
                }) = update
                {
                    self.failure_slots
                        .insert(span.span_id, summary.failure_count - 1);
                }
                let message = self.redact(failure.message);
                self.open.last_mut().unwrap().error = Some(message);
            }
            E::StepFinished { success, .. } => {
                self.close_step(
                    if success {
                        StepStatus::Succeeded
                    } else {
                        StepStatus::Failed
                    },
                    span,
                    run,
                    progress,
                );
            }
            E::IterationStarted { step_id, index } => {
                self.path.push(kernel::IterationLocation { step_id, index });
                let iteration = span.and_then(iteration_index).unwrap_or(index) + 1;
                let elapsed = trace.last_completed_wait_ms();
                let i = self.active_loop().expect("active loop");
                let report = self.progress_report(i, run);
                if let Some(previous) = report.iterations.last_mut() {
                    previous.wait_elapsed_ms = elapsed.map(u128::from);
                }
                report.iterations.push(IterationReport {
                    iteration,
                    success: false,
                    elapsed_ms: 0,
                    error: None,
                    wait_interval_ms: None,
                    wait_elapsed_ms: None,
                });
                progress(LoopProgress::IterationStarted { report, iteration });
            }
            E::IterationFinished { failures, .. } => {
                self.path.pop();
                let i = self.active_loop().expect("loop iteration");
                let error = failures.first().map(|f| {
                    let mut message = self.redact(f.message.clone());
                    mask(run, &mut message);
                    self.progress_errors
                        .last_mut()
                        .unwrap()
                        .remember(self.report.loops[i].iterations.len() - 1, &message);
                    message
                });
                let iteration = self.report.loops[i].iterations.last_mut().unwrap();
                iteration.success = error.is_none();
                iteration.error = error;
                if let Some(span) = span {
                    iteration.apply_span(span);
                } else if let Some(ms) = trace.last_completed_iteration_ms() {
                    iteration.elapsed_ms = ms.into();
                }
            }
            E::LoopWaiting {
                index, interval_ms, ..
            } => {
                let i = self.active_loop().expect("active loop");
                let report = self.progress_report(i, run);
                report.iterations[index].wait_interval_ms = Some(interval_ms);
                progress(LoopProgress::Waiting {
                    report,
                    iteration: index + 1,
                    interval_ms,
                });
            }
            E::LoopFinished {
                total_executed,
                reason,
                ..
            } => {
                let i = self.active_loop().expect("loop invocation");
                let report = &mut self.report.loops[i];
                report.total_executed = total_executed;
                report.reason = Some(reason);
            }
            E::OutputExported { name, .. } => {
                if let Some(i) = self.active_loop() {
                    let name = self.redact(name);
                    self.report.loops[i].captures.push(name);
                }
            }
            E::FlowFinished { report } => self.returns(report, run),
            E::LoopStarted { .. } | E::Log { .. } | E::FlowStarted { .. } => {}
        }
        Ok(())
    }

    fn returns(&mut self, report: kernel::RunReport, run: &MultiRun<'_>) {
        if self.kind == FileKind::Flow {
            for mut failure in report.failures {
                failure.failed_step = self.redact(failure.failed_step);
                failure.message = self.redact(failure.message);
                for frame in &mut failure.iteration {
                    frame.step_id = self.redact(std::mem::take(&mut frame.step_id));
                }
                self.report.failures.push(failure);
            }
        } else if report.outcome != kernel::RunOutcome::Succeeded {
            return;
        }
        for (name, value) in self.display_outputs(report.outputs, run) {
            let mut output = match self.kind {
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

    fn record_http(&mut self, event: HttpEvent) {
        let Some(index) = self.open.last().and_then(|step| step.request_index) else {
            return;
        };
        match event {
            HttpEvent::RequestPrepared { .. } => {}
            HttpEvent::ResponseReceived {
                status, elapsed_ms, ..
            } => {
                // A truncated HTTP inspection may not have scalar attributes.
                let request = &mut self.report.requests[index];
                request.status = Some(status);
                request.elapsed_ms = Some(elapsed_ms);
            }
            HttpEvent::CheckFinished {
                check,
                success,
                message,
                ..
            } => {
                let expression = self.redact(check);
                let message = message.map(|text| self.redact(text));
                self.report.requests[index]
                    .assertions
                    .push(AssertionReport {
                        expression,
                        success,
                        message,
                    });
            }
        }
    }

    /// Resolve public step ordinals locally. The same DSL step can be called
    /// many times, but never recursively, so its invocations complete in order.
    /// Keep paths and timings tied to span IDs, even for nested loops.
    fn trace_steps<'t>(
        &self,
        trace: &'t ExecutionTrace,
    ) -> HashMap<&'a str, VecDeque<TraceStep<'t>>> {
        let ordinals: Vec<_> = self.steps.iter().collect();
        let mut steps: HashMap<&str, VecDeque<TraceStep>> = HashMap::new();
        let mut loops = HashMap::new();
        let mut paths = HashMap::new();
        for span in &trace.spans {
            let Some(parent) = span.parent_span_id else {
                paths.insert(span.span_id, Vec::new());
                continue;
            };
            if let Some(index) = iteration_index(span) {
                let Some(&(id, limit)) = loops.get(&parent) else {
                    continue;
                };
                let Some(owner) = steps.get_mut(id).and_then(VecDeque::back_mut) else {
                    continue;
                };
                owner.iterations.push((index, span));
                let mut path = owner.path.clone();
                path.push(LoopIteration {
                    step_id: self.redact(String::from(id)),
                    iteration: index + 1,
                    limit,
                });
                paths.insert(span.span_id, path);
                continue;
            }
            let Some(&(id, info)) = span.attributes.iter().find_map(|attr| match attr {
                Attribute::StepId(index) => ordinals.get(*index),
                _ => None,
            }) else {
                continue;
            };
            let Some(path) = paths.get(&parent) else {
                continue;
            };
            if let Some(limit) = info.limit {
                let limit = span
                    .attributes
                    .iter()
                    .find_map(|a| match a {
                        Attribute::LoopLimit(n) => Some(*n),
                        _ => None,
                    })
                    .unwrap_or(limit);
                loops.insert(span.span_id, (id.as_str(), limit));
            }
            steps.entry(id).or_default().push_back(TraceStep {
                span,
                path: path.clone(),
                iterations: Vec::new(),
            });
        }
        steps
    }

    fn project(&mut self, trace: &ExecutionTrace) {
        self.report.success = trace.summary.outcome == Some(kernel::RunOutcome::Succeeded);
        if self.kind == FileKind::Flow {
            self.report.outcome = trace.summary.outcome;
        }
        let mut rows = self.trace_steps(trace);
        for step in std::mem::take(&mut self.completed) {
            // Final snapshots also contain updates suppressed by the live byte budget.
            let mut row = rows.get_mut(step.id.as_str()).and_then(VecDeque::pop_front);
            let (status, path) = if let Some(row) = &mut row {
                if let Some(failure) = self
                    .failure_slots
                    .get(&row.span.span_id)
                    .and_then(|&index| self.report.failures.get_mut(index))
                {
                    // Keep the kernel's zero-based failure wire format, even
                    // though request and step paths are one-based.
                    failure.iteration = row
                        .path
                        .iter()
                        .map(|at| kernel::IterationLocation {
                            step_id: at.step_id.clone(),
                            index: at.iteration - 1,
                        })
                        .collect();
                }
                (step_status(row.span), std::mem::take(&mut row.path))
            } else {
                (step.status, self.path(step.parent))
            };
            let info = &self.steps[&step.id];
            if self.kind == FileKind::Flow {
                self.report.steps.push(StepSummary {
                    step_id: self.redact(step.id.clone()),
                    kind: info.kind,
                    status,
                    loop_path: path.clone(),
                });
            }
            if let Some(i) = step.loop_index {
                let report = &mut self.report.loops[i];
                report.loop_path = path;
                if let Some(row) = row {
                    report.apply_span(row.span);
                    for (index, span) in row.iterations {
                        if let Some(iteration) = report.iterations.get_mut(index) {
                            iteration.apply_span(span);
                        }
                    }
                }
            } else if let Some(i) = step.request_index {
                let request = &mut self.report.requests[i];
                request.loop_path = path;
                if let Some(row) = row {
                    request.apply_span(row.span);
                }
                request.success = status != StepStatus::Failed;
                request.skipped = status == StepStatus::Skipped;
                request.error = step.error;
                if status == StepStatus::Succeeded {
                    request.captures = info.http_exports.clone();
                }
            }
        }
    }

    pub(crate) fn finish(mut self, trace: &ExecutionTrace, run: &MultiRun<'_>) -> RunReport {
        self.project(trace);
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
            request.status = request
                .status
                .filter(|n| !run.is_sensitive_output("", &Value::from(*n)));
            request.elapsed_ms = request.elapsed_ms.filter(|n| {
                u64::try_from(*n).is_ok_and(|n| !run.is_sensitive_output("", &Value::from(n)))
            });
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
            report.mask_all(run);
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

fn step_status(span: &TraceSpan) -> StepStatus {
    if span.skipped {
        StepStatus::Skipped
    } else if span.status == SpanStatus::Ok {
        StepStatus::Succeeded
    } else {
        StepStatus::Failed
    }
}

fn iteration_index(span: &TraceSpan) -> Option<usize> {
    span.attributes.iter().find_map(|a| match a {
        Attribute::Iteration(index) => Some(*index),
        _ => None,
    })
}

impl IterationReport {
    fn apply_span(&mut self, span: &TraceSpan) {
        self.success = span.status == SpanStatus::Ok;
        self.elapsed_ms = span.duration_ms.unwrap_or_default().into();
    }
}

impl LoopReport {
    fn apply_span(&mut self, span: &TraceSpan) {
        self.success = span.skipped || span.status == SpanStatus::Ok;
        self.skipped = span.skipped;
        self.elapsed_ms = span.duration_ms.unwrap_or_default().into();
        self.reason = span.loop_finish_reason.or(self.reason);
        for attr in &span.attributes {
            match attr {
                Attribute::LoopLimit(limit) => self.limit = *limit,
                Attribute::Executed(count) => self.total_executed = *count,
                _ => {}
            }
        }
        // Only retained engine measurements belong in a completed report.
        for iteration in &mut self.iterations {
            iteration.wait_elapsed_ms = None;
        }
        for event in &span.events {
            if event.name == "flow.loop.wait" {
                let mut index = None;
                let mut interval = None;
                let mut wait = None;
                for attr in &event.attributes {
                    match attr {
                        Attribute::Iteration(i) => index = Some(*i),
                        Attribute::IntervalMs(ms) => interval = Some(*ms),
                        Attribute::WaitMs(ms) => wait = Some(u128::from(*ms)),
                        _ => {}
                    }
                }
                if let Some(iteration) = index.and_then(|i| self.iterations.get_mut(i)) {
                    iteration.wait_interval_ms = interval.or(iteration.wait_interval_ms);
                    iteration.wait_elapsed_ms = wait;
                }
            }
        }
    }
}

impl RequestReport {
    fn apply_span(&mut self, span: &TraceSpan) {
        for attr in &span.attributes {
            match attr {
                Attribute::HttpStatus(code) => self.status = Some(*code),
                Attribute::HttpElapsedMs(ms) => self.elapsed_ms = Some((*ms).into()),
                _ => {}
            }
        }
        for event in &span.events {
            if event.name != "flow.http.check" {
                continue;
            }
            if let [Attribute::CheckIndex(i), Attribute::CheckSuccess(success)] =
                event.attributes.as_slice()
            {
                if let Some(check) = self.assertions.get_mut(*i) {
                    check.success = *success;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::{FlowEvent as E, RunOutcome};
    use postman_flow::multi::{compile_flow, trace::SpanEvent, ExecutionTraceBuilder};

    #[test]
    fn progress_rechecks_distinct_errors_only_on_credential_changes() {
        let mut history = ProgressErrors::default();
        let mut iterations = Vec::new();
        let mut probes = 0;
        for index in 0..1000 {
            let error = format!("failure {}", index % 2);
            history.remember(index, &error);
            iterations.push(IterationReport {
                iteration: index + 1,
                success: false,
                elapsed_ms: 0,
                error: Some(error),
                wait_interval_ms: None,
                wait_elapsed_ms: None,
            });
            history.refresh(0, &mut iterations, |_| {
                probes += 1;
                false
            });
        }
        assert_eq!(probes, 0);
        history.refresh(1, &mut iterations, |text| {
            probes += 1;
            text == "failure 1"
        });
        assert_eq!(probes, 2);
        for pair in iterations.as_chunks::<2>().0 {
            assert_eq!(pair[0].error.as_deref(), Some("failure 0"));
            assert_eq!(pair[1].error.as_deref(), Some("[REDACTED]"));
        }
        history.refresh(1, &mut iterations, |_| panic!("registry unchanged"));
        history.refresh(2, &mut iterations, |text| {
            assert_eq!(text, "failure 0");
            true
        });
        assert!(history.public.is_empty());
    }

    #[test]
    fn progress_bulk_redaction_compacts_and_charges_sparse_history() {
        let mut history = ProgressErrors::default();
        let mut iterations = Vec::new();
        for index in 0..4096 {
            let message = format!("failure {index}");
            history.remember(index, &message);
            iterations.push(IterationReport {
                iteration: index + 1,
                success: false,
                elapsed_ms: 0,
                error: Some(message),
                wait_interval_ms: None,
                wait_elapsed_ms: None,
            });
        }
        let capacity = history.public.capacity();
        let budget = history.probes_left;
        history.refresh(1, &mut iterations, |text| text != "failure 0");
        assert_eq!(history.probes_left, budget - capacity);
        assert_eq!(history.public.len(), 1);
        assert!(history.public.capacity() < 16);
        assert_eq!(iterations[1].error.as_deref(), Some("[REDACTED]"));
        let mut visited = capacity;
        for revision in 2..4096 {
            visited += history.public.capacity();
            history.refresh(revision, &mut iterations, |_| false);
        }
        // At most one final traversal to withhold the remaining history.
        assert!(visited <= budget + 16);
        assert_eq!(iterations[0].error.as_deref(), Some("[REDACTED]"));
        assert_eq!(history.withheld, [(0, "failure 0".to_owned())]);
    }

    #[test]
    fn unique_progress_errors_have_linear_probe_cost_even_with_constant_churn() {
        for churn in [false, true] {
            let mut history = ProgressErrors::default();
            let mut iterations = Vec::new();
            let mut probes = 0;
            for index in 0..1000 {
                let message = format!("error-{index}");
                history.remember(index, &message);
                iterations.push(IterationReport {
                    iteration: index + 1,
                    success: false,
                    elapsed_ms: 0,
                    error: Some(message),
                    wait_interval_ms: None,
                    wait_elapsed_ms: None,
                });
                history.refresh(
                    if churn { index as u64 + 1 } else { 0 },
                    &mut iterations,
                    |_| {
                        probes += 1;
                        false
                    },
                );
            }
            assert!(probes <= 2000);
            if !churn {
                assert_eq!(probes, 0);
                history.refresh(1, &mut iterations, |text| {
                    probes += 1;
                    text == "error-314"
                });
                assert_eq!(probes, 1000);
                assert_eq!(iterations[314].error.as_deref(), Some("[REDACTED]"));
            }
        }
    }

    #[test]
    fn final_trace_projects_timing_and_status_without_live_updates() {
        let plan = compile_flow(
            include_str!("../tests/fixtures/poll.http.yml"),
            &Default::default(),
        )
        .unwrap();
        let mut trace = ExecutionTraceBuilder::new(&plan, Default::default());
        let owner = "wait-task".to_owned();
        for event in [
            E::StepStarted {
                step_id: owner.clone(),
            },
            E::LoopStarted {
                step_id: owner.clone(),
                kind: LoopKind::RepeatUntil,
                limit: 3,
            },
            E::IterationStarted {
                step_id: owner.clone(),
                index: 0,
            },
            E::StepStarted {
                step_id: "query".into(),
            },
            E::StepFinished {
                step_id: "query".into(),
                success: true,
            },
            E::IterationFinished {
                step_id: owner.clone(),
                index: 0,
                failures: vec![],
            },
            E::LoopFinished {
                step_id: owner.clone(),
                total_executed: 1,
                reason: LoopFinishReason::ConditionMet,
            },
            E::StepFinished {
                step_id: owner.clone(),
                success: true,
            },
            E::FlowFinished {
                report: kernel::RunReport {
                    outcome: RunOutcome::Succeeded,
                    outputs: Default::default(),
                    failures: vec![],
                    elapsed_ms: 90,
                },
            },
        ] {
            trace.observe(&Ok(MultiEvent::Kernel(event)), None);
        }
        let mut trace = trace.finish();
        trace.spans[1].duration_ms = Some(80);
        trace.spans[1].events.extend([
            SpanEvent {
                name: "flow.decision",
                offset_ms: Some(42),
                attributes: vec![
                    Attribute::DecisionRole("until"),
                    Attribute::DecisionResult("false"),
                ],
            },
            SpanEvent {
                name: "flow.loop.wait",
                offset_ms: Some(43),
                attributes: vec![
                    Attribute::Iteration(0),
                    Attribute::IntervalMs(5),
                    Attribute::WaitMs(7),
                ],
            },
        ]);
        trace.spans[2].duration_ms = Some(41);
        trace.spans[3]
            .attributes
            .extend([Attribute::HttpStatus(200), Attribute::HttpElapsedMs(37)]);
        trace.spans[3].events.push(SpanEvent {
            name: "flow.sql.assertion",
            offset_ms: None,
            attributes: vec![],
        });

        // Local evidence has only the presentation slots, no timing or outcome.
        let mut builder = ReportBuilder::new(&plan, FileKind::Flow, &MultiSession::default());
        builder.open_step(owner);
        builder.open_step("query".into());
        builder.report.loops[0].iterations.push(IterationReport {
            iteration: 1,
            success: false,
            elapsed_ms: 0,
            error: None,
            wait_interval_ms: None,
            wait_elapsed_ms: None,
        });
        builder.completed = std::mem::take(&mut builder.open);
        builder.completed.reverse();
        builder.project(&trace);
        let report = builder.report;
        assert!(report.success);
        assert_eq!(report.steps[0].status, StepStatus::Succeeded);
        assert_eq!(report.requests[0].display_name(), "wait-task[1/3] > query");
        assert_eq!(report.requests[0].status, Some(200));
        assert_eq!(report.requests[0].elapsed_ms, Some(37));
        let loop_report = &report.loops[0];
        assert_eq!(loop_report.elapsed_ms, 80);
        assert_eq!(loop_report.reason, Some(LoopFinishReason::ConditionMet));
        let iteration = &loop_report.iterations[0];
        assert!(iteration.success);
        assert_eq!(iteration.elapsed_ms, 41);
        assert_eq!(iteration.wait_elapsed_ms, Some(7));
        assert!(!serde_json::to_string(&report).unwrap().contains("flow."));

        let mut live = loop_report.clone();
        let span = &mut trace.spans[1];
        let wait = span
            .events
            .iter_mut()
            .find(|e| e.name == "flow.loop.wait")
            .unwrap();
        wait.attributes[2] = Attribute::WaitMs(0);
        live.apply_span(span);
        assert_eq!(live.iterations[0].wait_elapsed_ms, Some(0));
        span.events.retain(|e| e.name != "flow.loop.wait");
        live.apply_span(span);
        assert_eq!(live.iterations[0].wait_interval_ms, Some(5));
        assert_eq!(live.iterations[0].wait_elapsed_ms, None);
    }
}
