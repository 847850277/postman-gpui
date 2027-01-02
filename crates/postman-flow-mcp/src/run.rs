mod diagnostic;
#[cfg(test)]
mod tests;

use super::*;
use crate::transport::{HttpEvidence, HttpFailure};
use futures::StreamExt;
use postman_flow::{
    kernel::{self, observation::Field, FlowEvent as K, LoopFinishReason},
    multi::{
        trace::{Attribute, SpanStatus, TraceSpan},
        ExecutionTrace, MultiEvent,
    },
    HttpEvent,
};
use postman_http::HttpTransport;
use std::time::Duration;
use tokio::time::{timeout, Instant};

const MAX_DIAGNOSTICS: usize = 32;
const MAX_DIAGNOSTIC_BYTES: usize = 16 * 1024;

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Debug, Serialize, JsonSchema)]
/// Execution result and redacted outputs for a flow.
pub struct RunFlowOutput {
    /// Final execution outcome, such as succeeded, failed or timed_out.
    pub outcome: String,
    /// Schema version of the executed flow.
    pub schema_version: u64,
    /// Name of the flow, masked if sensitive.
    pub flow_name: String,
    /// Observed step IDs and outcomes in execution order.
    pub steps: Vec<RunStep>,
    /// Named flow outputs, with sensitive values replaced by `[REDACTED]`.
    /// Sensitive names are masked too, so multiple names can share one key.
    pub outputs: BTreeMap<String, Value>,
    /// Names of outputs whose values were redacted, with sensitive names masked.
    pub redacted_outputs: Vec<String>,
    /// Diagnostics for execution failures or timeouts.
    pub diagnostics: Vec<RunDiagnostic>,
    /// Additional diagnostics excluded by the count or serialized byte budget.
    #[serde(skip_serializing_if = "is_zero")]
    pub omitted_diagnostics: usize,
    /// Additional diagnostics were omitted and the count is sensitive.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub omitted_diagnostics_redacted: bool,
}
#[derive(Debug, Serialize, JsonSchema)]
/// Observed result of a single step.
pub struct RunStep {
    /// Step ID, masked if sensitive.
    pub id: String,
    /// Observed step outcome, such as succeeded, failed or skipped.
    pub outcome: String,
}

impl FlowMcpServer {
    pub(super) fn execution_policy(&self) -> Result<&Arc<HostSecurityPolicy>, String> {
        self.policy
            .as_ref()
            .ok_or_else(|| "execution disabled by the host (--disable-run)".into())
    }

    /// The injected transport is still subject to the complete host policy.
    pub async fn run_with_transport<T: HttpTransport>(
        &self,
        args: RunFlowArguments,
        inner: T,
    ) -> Result<RunFlowOutput, String> {
        let policy = self.execution_policy()?;
        let deadline = Instant::now() + Duration::from_millis(policy.budgets.run_timeout_ms);
        let (source, name) = self.source(args.source)?;
        let mut options = self.options.clone();
        // Offline authoring may use just the document's declarations. Execution
        // must have real connections before the first HTTP or SQL step runs.
        options.catalog.get_or_insert_with(|| policy.sql.catalog());
        let (compiled, merged) = self
            .compile(&source, &name, &options)
            .map_err(|diagnostics| {
                serde_json::to_string(&diagnostics).expect("serializable flow diagnostics")
            })?;
        if args
            .inputs
            .keys()
            .any(|name| !compiled.declares_input(name))
        {
            return Err("run inputs contain an undeclared input name".into());
        }
        let session = multi::MultiSession {
            sql: Some(policy.sql.clone()),
            ..Default::default()
        };
        let transport = PolicyHttpTransport::new(inner, policy.clone());
        let mut failures = Failures::default();
        let evidence = transport.evidence.clone();
        let mut trace = multi::ExecutionTraceBuilder::new(&compiled, Default::default());
        let mut out = RunFlowOutput {
            schema_version: compiled.schema_version(),
            flow_name: compiled.name().into(),
            outcome: "failed".into(),
            steps: vec![],
            outputs: BTreeMap::new(),
            redacted_outputs: vec![],
            diagnostics: vec![],
            omitted_diagnostics: 0,
            omitted_diagnostics_redacted: false,
        };
        let mut stream = multi::start_compiled_flow(transport, compiled.clone(), args.inputs, session)
            .map_err(|_| "cannot bind run inputs or datasource profiles (check host connections in --datasources or --policy)")?;
        trace.attach(&stream);
        let until = tokio::time::sleep_until(deadline);
        tokio::pin!(until);
        let expired = loop {
            // A stream of immediately ready kernel events can run without yielding to Tokio.
            if Instant::now() >= deadline {
                break true;
            }
            let event = tokio::select! {
                biased;
                _ = &mut until => break true,
                event = stream.next() => event,
            };
            let Some(item) = event else { break false };
            trace.observe(&item, Some(&stream));
            let Ok(event) = item else {
                failures.interrupted("RunFailed");
                break false;
            };
            failures.observe(&event, &compiled, &evidence);
            let finished = matches!(event, MultiEvent::Kernel(K::FlowFinished { .. }));
            out.observe(event, &stream, policy);
            if finished {
                break false;
            }
        };
        let trace = trace.finish();
        if expired {
            failures.interrupted("RunTimeout");
            stream.cancellation_token().cancel();
            // Poll finish hooks for transaction rollback. Dropping a still-dirty
            // stream also discards its leases and the pending transport future.
            let _ = timeout(Duration::from_millis(250), async {
                while stream.next().await.is_some() {}
            })
            .await;
            out.outcome = "timed_out".into();
        }
        // Later steps, final outputs and cleanup can reveal additional credentials.
        let protected = |value: &Value| {
            policy
                .sql
                .contains_secret(&kernel::FlowValue::from_json(value.clone()))
                || policy.secrets.is_sensitive("", value)
                || stream.is_sensitive_output("", value)
        };
        out.redact_labels(|label| protected(&Value::from(label)));
        failures.finish(&trace, &compiled, &merged, &mut out, protected);
        Ok(out)
    }
}

impl RunFlowOutput {
    fn redact_labels(&mut self, protected: impl Fn(&str) -> bool) {
        let redact = |label: &mut String| {
            if protected(label) {
                *label = "[REDACTED]".into();
            }
        };
        redact(&mut self.flow_name);
        for step in &mut self.steps {
            redact(&mut step.id);
        }
        for name in &mut self.redacted_outputs {
            redact(name);
        }
        self.outputs = std::mem::take(&mut self.outputs)
            .into_iter()
            .map(|(mut name, value)| {
                redact(&mut name);
                (name, value)
            })
            .collect();
    }
    fn step(&mut self, id: String, outcome: &str) {
        self.steps.push(RunStep {
            id,
            outcome: outcome.into(),
        });
    }
    fn output(&mut self, name: String, value: Value, sensitive: bool) {
        if sensitive {
            self.redacted_outputs.push(name.clone());
            self.outputs.insert(name, Value::from("[REDACTED]"));
        } else {
            self.outputs.insert(name, value);
        }
    }
    fn observe(
        &mut self,
        event: multi::MultiEvent,
        stream: &multi::MultiRun<'_>,
        policy: &HostSecurityPolicy,
    ) {
        use multi::MultiEvent::Kernel;
        match event {
            Kernel(K::StepFinished { step_id, success }) => {
                self.step(step_id, if success { "succeeded" } else { "failed" })
            }
            Kernel(K::StepSkipped { step_id }) => self.step(step_id, "skipped"),
            Kernel(K::FlowFinished { report }) => {
                self.outcome = match report.outcome {
                    kernel::RunOutcome::Succeeded => "succeeded",
                    kernel::RunOutcome::Failed => "failed",
                    kernel::RunOutcome::CompletedWithErrors => "completed_with_errors",
                    kernel::RunOutcome::Cancelled => "cancelled",
                }
                .into();
                for (name, value) in report.outputs {
                    let inspected = value.inspection();
                    let sensitive = value.is_sensitive()
                        || policy.sql.contains_secret(&value)
                        || policy.secrets.is_sensitive(&name, &inspected)
                        || stream.is_sensitive_output(&name, &inspected);
                    self.output(name, inspected, sensitive);
                }
            }
            _ => (),
        }
    }
}

#[cfg(not(feature = "http-client"))]
pub(super) struct UnavailableHttp;
#[cfg(not(feature = "http-client"))]
impl HttpTransport for UnavailableHttp {
    async fn execute(
        &self,
        _: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        Err(postman_http::HttpError::invalid_request(
            "HTTP client feature is disabled",
        ))
    }
}

/// Keep the active invocation independent of trace retention. A cancelled run
/// need not emit StepFinished, and a failed guard can precede StepStarted.
#[derive(Default)]
struct Failures {
    active: Vec<ActiveStep>,
    waiting: Option<kernel::IterationLocation>,
    iteration: Vec<kernel::IterationLocation>,
    checks: Checks,
    pending: Vec<Failure>,
    total: usize,
}

struct ActiveStep {
    id: String,
    failed_child: bool,
    end: Option<LoopEnd>,
}

#[derive(Clone, Copy)]
struct LoopEnd {
    reason: LoopFinishReason,
    last_iteration: Option<usize>,
}

#[derive(Default)]
struct Checks {
    seen: usize,
    failed: Vec<usize>,
    failed_count: usize,
    status: Option<u16>,
}

struct Failure {
    code: String,
    category: FailureCategory,
    field: Option<Field>,
    step_id: Option<String>,
    origin: FailureOrigin,
    iteration: Vec<kernel::IterationLocation>,
    end: Option<LoopEnd>,
    transport_error: Option<&'static str>,
    checks: Checks,
}

impl Failures {
    fn observe(&mut self, event: &MultiEvent, plan: &CompiledFlow, evidence: &HttpEvidence) {
        use MultiEvent::Kernel;
        match event {
            Kernel(K::StepStarted { step_id }) => self.active.push(ActiveStep {
                id: step_id.clone(),
                failed_child: false,
                end: None,
            }),
            Kernel(K::StepFinished { step_id, success }) => {
                if self.active.last().is_some_and(|step| step.id == *step_id) {
                    self.active.pop();
                }
                if !success {
                    if let Some(parent) = self.active.last_mut() {
                        parent.failed_child = true;
                    }
                }
                // An expected HTTP error can pass a check. Never reuse it.
                evidence.take();
                self.checks = Checks::default();
            }
            Kernel(K::LoopWaiting { step_id, index, .. }) => {
                self.waiting = Some(kernel::IterationLocation {
                    step_id: step_id.clone(),
                    index: *index,
                });
            }
            Kernel(K::LoopFinished {
                total_executed,
                reason,
                ..
            }) => {
                self.waiting = None;
                // Predicates and deadlines can fire after IterationFinished.
                // Keep one terminal record per active loop, even for private
                // predicates or when the trace has exhausted its event budget.
                if let Some(step) = self.active.last_mut() {
                    step.end = Some(LoopEnd {
                        reason: *reason,
                        last_iteration: total_executed.checked_sub(1),
                    });
                }
            }
            Kernel(K::IterationStarted { step_id, index }) => {
                self.waiting = None;
                self.iteration.push(kernel::IterationLocation {
                    step_id: step_id.clone(),
                    index: *index,
                });
            }
            Kernel(K::IterationFinished { .. }) => {
                self.iteration.pop();
            }
            MultiEvent::Http(HttpEvent::ResponseReceived { inspection, .. }) => {
                self.checks.status = inspection
                    .value()
                    .and_then(|v| u16::try_from(v["status"].as_u64()?).ok());
            }
            MultiEvent::Http(HttpEvent::CheckFinished { success, .. }) => {
                // A long sequence can exhaust the trace before a failing check.
                // Retain only ordinals as a fallback, never descriptions or messages.
                if !success {
                    self.checks.failed_count += 1;
                    if self.checks.failed.len() < MAX_DIAGNOSTICS {
                        self.checks.failed.push(self.checks.seen);
                    }
                }
                self.checks.seen += 1;
            }
            // A propagated loop error can replay a previous invocation's failure.
            Kernel(K::StepFailed { failure }) if failure.iteration == self.iteration => {
                let active = self
                    .active
                    .last()
                    .filter(|step| step.id == failure.failed_step);
                let end = active.and_then(|step| step.end);
                // Fail-fast loops re-emit their child's error. A continuing
                // for_each can still reach its own limit after a child failed.
                if active.is_some_and(|step| step.failed_child) {
                    let local_limit = end
                        .is_some_and(|end| end.reason == LoopFinishReason::MaxIterations)
                        && plan
                            .steps()
                            .get(&failure.failed_step)
                            .is_some_and(|step| step.continue_on_error);
                    if !local_limit {
                        return;
                    }
                }
                self.record(failure, end, Some(evidence));
            }
            Kernel(K::FlowFinished { report }) => {
                // Step failures (including recovered ones) were observed in order.
                for failure in &report.failures {
                    if failure.origin != kernel::FailureOrigin::Step {
                        self.record(failure, None, None);
                    }
                }
                if report.outcome == kernel::RunOutcome::Cancelled && report.failures.is_empty() {
                    self.interrupted("Cancelled");
                }
            }
            _ => {}
        }
    }

    fn record(
        &mut self,
        failure: &kernel::IterationFailure,
        end: Option<LoopEnd>,
        evidence: Option<&HttpEvidence>,
    ) {
        // Expected transport errors may be followed by a kernel deadline
        // during check delivery. Only the terminal failure owns evidence.
        let mut category = FailureCategory::from_code(|code| failure.is_code(code));
        let checks = match category {
            FailureCategory::HttpTransport | FailureCategory::HttpCheck => {
                std::mem::take(&mut self.checks)
            }
            _ => Checks::default(),
        };
        let mut transport_error = None;
        if category == FailureCategory::HttpTransport {
            match evidence.and_then(HttpEvidence::take) {
                Some(HttpFailure::HostPolicy) => category = FailureCategory::HostPolicy,
                Some(HttpFailure::Timeout) => category = FailureCategory::HttpTimeout,
                Some(HttpFailure::Cancelled) => category = FailureCategory::Cancelled,
                Some(HttpFailure::Transport(kind)) => transport_error = Some(kind),
                None => {}
            }
        }
        // Count once, independently of trace retention and both output limits.
        let full = self.total >= MAX_DIAGNOSTICS;
        self.total += checks.failed_count.max(1);
        if full {
            return;
        }
        self.pending.push(Failure {
            code: failure.code.clone(),
            category,
            field: failure.metadata.field,
            step_id: Some(failure.failed_step.clone()),
            origin: match failure.origin {
                kernel::FailureOrigin::Step => FailureOrigin::Step,
                kernel::FailureOrigin::RunStart => FailureOrigin::RunStart,
                kernel::FailureOrigin::RunFinish => FailureOrigin::RunFinish,
                kernel::FailureOrigin::FlowOutput => FailureOrigin::FlowOutput,
            },
            iteration: failure.iteration.clone(),
            end,
            transport_error,
            checks,
        });
    }

    fn interrupted(&mut self, code: &str) {
        // Prioritize the terminal reason even after many recovered failures.
        self.total += 1;
        let step_id = self.active.last().map(|step| step.id.clone());
        let mut iteration = self.iteration.clone();
        iteration.extend(self.waiting.clone());
        self.pending.insert(
            0,
            Failure {
                code: code.into(),
                category: FailureCategory::from_code(|candidate| candidate == code),
                field: None,
                origin: if step_id.is_some() {
                    FailureOrigin::Step
                } else {
                    FailureOrigin::Run
                },
                step_id,
                iteration,
                end: None,
                transport_error: None,
                checks: Checks::default(),
            },
        );
    }

    fn finish(
        self,
        trace: &ExecutionTrace,
        plan: &CompiledFlow,
        merged: &MergedDocument,
        out: &mut RunFlowOutput,
        protected: impl Fn(&Value) -> bool,
    ) {
        let mut bytes = 2; // JSON array brackets
        'failures: for failure in self.pending {
            let evidence = TraceEvidence::read(failure.span(trace, plan));
            // The trace may truncate the checks, or a deadline may interrupt
            // their delivery. Only emit checks owned by this terminal failure.
            let indices = if evidence.checks.len() == failure.checks.failed.len() {
                &evidence.checks
            } else {
                &failure.checks.failed
            };
            // One diagnostic per failed check, or one for the invocation itself.
            let checks = indices
                .iter()
                .copied()
                .map(Some)
                .chain(indices.is_empty().then_some(None));
            for index in checks {
                if out.diagnostics.len() == MAX_DIAGNOSTICS {
                    break 'failures;
                }
                let mut diagnostic = failure.diagnostic(plan, &evidence, index);
                diagnostic.resolve(merged);
                diagnostic.redact(&protected);
                let size = serde_json::to_vec(&diagnostic)
                    .expect("serializable diagnostic")
                    .len()
                    + usize::from(!out.diagnostics.is_empty());
                if bytes + size > MAX_DIAGNOSTIC_BYTES {
                    break 'failures;
                }
                bytes += size;
                out.diagnostics.push(diagnostic);
            }
        }
        let omitted = self.total - out.diagnostics.len();
        if omitted != 0 && protected(&Value::from(omitted)) {
            out.omitted_diagnostics_redacted = true;
        } else {
            out.omitted_diagnostics = omitted;
        }
    }
}

/// Only evidence from the failed invocation can refine its diagnostic.
#[derive(Default)]
struct TraceEvidence {
    status: Option<u16>,
    checks: Vec<usize>,
    assertions: Vec<Value>,
}

impl TraceEvidence {
    fn read(span: Option<&TraceSpan>) -> Self {
        let mut evidence = Self::default();
        let Some(span) = span else {
            return evidence;
        };
        evidence.status = span.attributes.iter().find_map(|attr| match attr {
            Attribute::HttpStatus(status) => Some(*status),
            _ => None,
        });
        for event in &span.events {
            match event.name {
                "flow.http.check" if event.attributes.contains(&Attribute::CheckSuccess(false)) => {
                    if let Some(Attribute::CheckIndex(i)) = event
                        .attributes
                        .iter()
                        .find(|a| matches!(a, Attribute::CheckIndex(_)))
                    {
                        evidence.checks.push(*i);
                    }
                }
                "flow.sql.assertion" if span.name == "flow.step.sql" => {
                    // The non-exhaustive trace enum can gain SQL attributes
                    // independently. Consume their stable serialized names.
                    evidence
                        .assertions
                        .push(serde_json::to_value(&event.attributes).expect("trace attributes"));
                }
                _ => {}
            }
        }
        evidence
    }
}

impl Failure {
    /// The trace is preorder. Follow the full path from the root in one pass
    /// per retained failure, independently of the live update byte budget.
    fn span<'a>(&self, trace: &'a ExecutionTrace, plan: &CompiledFlow) -> Option<&'a TraceSpan> {
        if self.origin != FailureOrigin::Step {
            return None;
        }
        // Trace ordinals are in compiled map order, unrelated to source indices.
        let ordinal = |id: &str| {
            plan.steps()
                .keys()
                .position(|key| key == id)
                .map(Attribute::StepId)
        };
        let mut spans = trace.spans.iter();
        let mut parent = spans.next()?;
        let mut child = |parent: &TraceSpan, attr| {
            spans.find(|s| s.parent_span_id == Some(parent.span_id) && s.attributes.contains(&attr))
        };
        for at in &self.iteration {
            let owner = child(parent, ordinal(&at.step_id)?)?;
            parent = child(owner, Attribute::Iteration(at.index))?;
        }
        child(parent, ordinal(self.step_id.as_deref()?)?).filter(|s| s.status == SpanStatus::Error)
    }

    fn diagnostic(
        &self,
        plan: &CompiledFlow,
        evidence: &TraceEvidence,
        check_index: Option<usize>,
    ) -> RunDiagnostic {
        let step = self
            .step_id
            .as_ref()
            .filter(|_| self.origin == FailureOrigin::Step)
            .and_then(|id| plan.steps().get(id));
        let mut field = match (step, self.origin) {
            (Some(info), _) => info.field.clone(),
            (_, FailureOrigin::FlowOutput) => "flow.outputs".into(),
            _ => "flow".into(),
        };
        let mut context = BTreeMap::new();
        if let Some(kind) = self.transport_error {
            context.insert("transport_error", Value::from(kind));
        }
        if let Some(index) = check_index {
            field.push_str(&format!(".checks[{index}]"));
            if let Some(Some(expected)) = step.and_then(|s| s.http_status_checks.get(index)) {
                context.insert("expected_status", Value::from(*expected));
                if let Some(status) = evidence.status.or(self.checks.status) {
                    context.insert("actual_status", Value::from(status));
                }
            }
        }
        let mut execution = ExecutionDiagnostic {
            category: self.category,
            origin: self.origin,
            step_index: step.map(|s| s.step_index),
            check_index,
            assertion_index: None,
            iteration: self
                .iteration
                .iter()
                .map(|at| RunIteration {
                    step_id: at.step_id.clone(),
                    index: Some(at.index),
                })
                .collect(),
            context,
        };
        for attributes in &evidence.assertions {
            if execution.assertion(attributes) {
                break;
            }
        }
        if let Some(index) = execution.assertion_index {
            field.push_str(&format!(".assertions[{index}]"));
        }
        if let Some(end) = self
            .end
            .filter(|_| step.is_some_and(|info| info.kind == multi::StepKind::RepeatUntil))
        {
            if let (Some(index), Some(id)) = (end.last_iteration, &self.step_id) {
                execution.iteration.push(RunIteration {
                    step_id: id.clone(),
                    index: Some(index),
                });
            }
        }
        // Control fields belong to the terminal evaluation, independently
        // of predicate visibility and bounded decision-event retention.
        match self.field {
            Some(Field::When) => field.push_str(".when"),
            Some(Field::Items) => field.push_str(".items"),
            Some(Field::Until) => field.push_str(".until"),
            Some(Field::FailWhen) => field.push_str(".fail_when"),
            Some(Field::CarryInitial(i)) => field.push_str(&format!(".carry[{i}].initial")),
            Some(Field::CarryUpdate(i)) => field.push_str(&format!(".carry[{i}].from")),
            _ => match self.category {
                FailureCategory::MaxIterations => field.push_str(".max_iterations"),
                FailureCategory::FailureCondition => field.push_str(".fail_when"),
                _ => {}
            },
        }
        let (message, hint) = execution.category.guidance();
        RunDiagnostic {
            code: self.code.clone(),
            location: multi::FlowDiagnosticLocation {
                field,
                step_id: self.step_id.clone(),
                ..Default::default()
            },
            message: message.into(),
            hint: hint.into(),
            execution,
        }
    }
}
