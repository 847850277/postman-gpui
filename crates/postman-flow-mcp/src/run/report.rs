use super::*;
use crate::transport::ExchangeFailure;
use multi::{FlowDiagnosticLocation, LoopIteration, StepInfo, StepKind};
use postman_flow::files::MergedDocument;
use std::sync::Mutex;

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunFlowOutput {
    pub outcome: String,
    pub schema_version: u64,
    pub flow_name: String,
    pub steps: Vec<RunStep>,
    pub outputs: BTreeMap<String, Value>,
    pub redacted_outputs: Vec<String>,
    pub diagnostics: Vec<RunDiagnostic>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunStep {
    pub id: String,
    pub outcome: String,
    pub kind: StepKind,
    pub loop_path: Vec<LoopIteration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    MissingInput,
    PolicyDenied,
    Transport,
    Timeout,
    AssertionMismatch,
    Execution,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RunDiagnostic {
    pub code: String,
    pub location: FlowDiagnosticLocation,
    pub message: &'static str,
    pub hint: &'static str,
    pub category: FailureCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<StepKind>,
    pub loop_path: Vec<LoopIteration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assertion_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_name: Option<String>,
}

impl RunDiagnostic {
    fn new(code: &str, category: FailureCategory, field: String) -> Self {
        use FailureCategory::*;
        let (message, hint) = match category {
            MissingInput => (
                "Required input is missing",
                "Supply the declared input by name in inputs before running.",
            ),
            PolicyDenied => (
                "Host policy denied the operation",
                "Stop and check permissions with the host operator.",
            ),
            Transport => (
                "HTTP exchange failed",
                "Check service availability and the request target.",
            ),
            Timeout if code == "RunTimeout" => (
                "Run exceeded the host wall-clock budget",
                "Check the run budget and any completed side effects before retrying.",
            ),
            Timeout => (
                "Execution timed out",
                "Check the request and enclosing loop deadlines.",
            ),
            AssertionMismatch => (
                "Assertion failed",
                "Check the indicated expectation against the fixture and service behavior.",
            ),
            Execution => (
                "Flow execution failed",
                "Check the indicated field, its inputs and upstream step results.",
            ),
        };
        Self {
            code: code.into(),
            location: FlowDiagnosticLocation {
                field,
                ..Default::default()
            },
            message,
            hint,
            category,
            step_kind: None,
            loop_path: vec![],
            assertion_index: None,
            check_index: None,
            input_name: None,
        }
    }
}

impl RunFlowOutput {
    pub(super) fn new(schema_version: u64, name: &str) -> Self {
        Self {
            schema_version,
            flow_name: name.into(),
            outcome: "failed".into(),
            steps: vec![],
            outputs: BTreeMap::new(),
            redacted_outputs: vec![],
            diagnostics: vec![],
        }
    }

    pub(super) fn missing_input(&mut self, index: usize, name: &str) {
        let mut d = RunDiagnostic::new(
            "MissingInput",
            FailureCategory::MissingInput,
            format!("flow.inputs[{index}]"),
        );
        d.input_name = Some(name.into());
        self.diagnostics.push(d);
    }

    /// Resolve original source locations and protect every dynamic label after
    /// the last exchange, including credentials discovered after a step ran.
    pub(super) fn finish(&mut self, source: &MergedDocument, protected: impl Fn(&str) -> bool) {
        let private = |label: &str| {
            protected(label) || label.chars().any(char::is_control) || label.contains("://")
        };
        let redact = |label: &mut String| {
            if private(label) {
                *label = "[REDACTED]".into();
            }
        };
        redact(&mut self.flow_name);
        for step in &mut self.steps {
            redact(&mut step.id);
            for item in &mut step.loop_path {
                redact(&mut item.step_id);
            }
        }
        for d in &mut self.diagnostics {
            if let Some((file, field)) = source.field_origin(&d.location.field) {
                d.location.field = multi::safe_field_path(field);
                if file != "<draft>" {
                    let mut file = file.to_owned();
                    redact(&mut file);
                    d.location.file = Some(file);
                }
            }
            if let Some(id) = &mut d.location.step_id {
                redact(id);
            }
            if let Some(name) = &mut d.input_name {
                redact(name);
            }
            for item in &mut d.loop_path {
                redact(&mut item.step_id);
            }
        }
        // Reserve every original key, including literal placeholder names. Assign
        // aliases in sorted order and use the same mapping for masked values.
        let available = std::iter::once("[REDACTED]".to_owned())
            .chain((2..).map(|i| format!("[REDACTED {i}]")))
            .filter(|alias| !self.outputs.contains_key(alias));
        let aliases: BTreeMap<_, _> = self
            .outputs
            .keys()
            .filter(|name| private(name))
            .cloned()
            .zip(available)
            .collect();
        for name in &mut self.redacted_outputs {
            if let Some(alias) = aliases.get(name) {
                name.clone_from(alias);
            }
        }
        for (name, alias) in aliases {
            let value = self.outputs.remove(&name).expect("original output");
            self.outputs.insert(alias, value);
        }
    }

    fn output(&mut self, name: String, value: Value, sensitive: bool) {
        if sensitive {
            self.redacted_outputs.push(name.clone());
            self.outputs.insert(name, Value::from("[REDACTED]"));
        } else {
            self.outputs.insert(name, value);
        }
    }
}

// Both protocol versions execute one leaf at a time. CheckFinished is emitted
// once per check in source order, even if an earlier check already failed.
#[derive(Default)]
struct HttpObservation {
    status: Option<u16>,
    elapsed_ms: Option<u64>,
    checks: usize,
    failed_checks: Vec<usize>,
}

pub(super) struct Report {
    pub out: RunFlowOutput,
    steps: BTreeMap<String, StepInfo>,
    active: Vec<String>,
    path: Vec<LoopIteration>,
    http: HttpObservation,
    legacy_loop_timeout: bool,
    exchange: Arc<Mutex<Option<ExchangeFailure>>>,
}

impl Report {
    pub(super) fn new(
        out: RunFlowOutput,
        plan: &multi::CompiledFlow,
        exchange: Arc<Mutex<Option<ExchangeFailure>>>,
    ) -> Self {
        Self {
            out,
            steps: plan.steps().clone(),
            active: vec![],
            path: vec![],
            http: HttpObservation::default(),
            legacy_loop_timeout: false,
            exchange,
        }
    }

    fn iteration(&self, id: &str, index: usize) -> LoopIteration {
        LoopIteration {
            step_id: id.into(),
            iteration: index + 1,
            limit: self.steps[id].limit.expect("compiled loop"),
        }
    }

    fn step(&mut self, id: String, outcome: &str) {
        if self.active.last() == Some(&id) {
            self.active.pop();
        }
        let kind = self.steps[&id].kind;
        // A matched expected-error check may have succeeded despite a transport failure.
        // A parent loop or a failing condition has no new exchange of its own.
        if kind == StepKind::Http {
            *self.exchange.lock().expect("exchange classification") = None;
        }
        let http = std::mem::take(&mut self.http);
        self.out.steps.push(RunStep {
            kind,
            id,
            outcome: outcome.into(),
            loop_path: self.path.clone(),
            status: http.status,
            elapsed_ms: http.elapsed_ms,
        });
    }

    fn diagnostic(&self, id: &str, code: &str, category: FailureCategory) -> RunDiagnostic {
        let step = &self.steps[id];
        let mut d = RunDiagnostic::new(code, category, step.field.clone());
        d.location.step_id = Some(id.into());
        d.step_kind = Some(step.kind);
        d.loop_path.clone_from(&self.path);
        d
    }

    pub(super) fn interrupted(&mut self, code: &str, category: FailureCategory) {
        let d = match self.active.last() {
            Some(id) => self.diagnostic(id, code, category),
            None => RunDiagnostic::new(code, category, "flow".into()),
        };
        self.out.diagnostics.push(d);
    }

    fn failed(
        &mut self,
        id: &str,
        code: &str,
        kind: Option<kernel::StepErrorKind>,
        failure: Option<&kernel::IterationFailure>,
    ) {
        use kernel::StepErrorKind;
        use FailureCategory::*;
        let exchange = *self.exchange.lock().expect("exchange classification");
        let category = match (exchange, kind) {
            (Some(ExchangeFailure::Policy), _) => PolicyDenied,
            (Some(ExchangeFailure::Timeout), _) => Timeout,
            (Some(ExchangeFailure::Transport), _) => Transport,
            (_, Some(StepErrorKind::Timeout)) => Timeout,
            _ if self.legacy_loop_timeout => Timeout,
            (_, Some(StepErrorKind::AssertionMismatch)) => AssertionMismatch,
            (_, Some(StepErrorKind::PolicyDenied)) => PolicyDenied,
            _ if !self.http.failed_checks.is_empty() => AssertionMismatch,
            _ => Execution,
        };
        let mut d = self.diagnostic(id, code, category);
        if let Some(f) = failure {
            d.loop_path = f
                .iteration
                .iter()
                .map(|i| self.iteration(&i.step_id, i.index))
                .collect();
            if let Some(index) = f.assertion_index {
                d.assertion_index = Some(index);
                d.location.field.push_str(&format!(".assertions[{index}]"));
                if kind == Some(StepErrorKind::UnavailableInput) {
                    d.location.field.push_str(".expected");
                }
            }
        }
        if kind == Some(StepErrorKind::InvalidItems) {
            d.location.field.push_str(".items");
        }
        if self.http.failed_checks.is_empty() {
            self.out.diagnostics.push(d);
        } else {
            for &index in &self.http.failed_checks {
                let mut check = d.clone();
                check.check_index = Some(index);
                check.location.field.push_str(&format!(".checks[{index}]"));
                self.out.diagnostics.push(check);
            }
        }
    }

    pub(super) fn observe(
        &mut self,
        event: multi::MultiEvent,
        kind: Option<kernel::StepErrorKind>,
        stream: &multi::MultiRun<'_>,
        secrets: &postman_flow::protocol::HttpInspector,
    ) {
        use kernel::FlowEvent as K;
        use multi::MultiEvent::{Http, Kernel};
        match event {
            Kernel(K::IterationStarted { step_id, index })
            | Http(HttpEvent::IterationStarted { step_id, index }) => {
                self.path.push(self.iteration(&step_id, index));
            }
            Kernel(K::IterationFinished { .. }) | Http(HttpEvent::IterationFinished { .. }) => {
                self.path.pop();
            }
            Kernel(K::StepStarted { step_id }) | Http(HttpEvent::StepStarted { step_id, .. }) => {
                self.active.push(step_id);
            }
            Http(HttpEvent::ResponseReceived {
                status, elapsed_ms, ..
            }) => {
                self.http.status = Some(status);
                self.http.elapsed_ms = elapsed_ms.try_into().ok();
            }
            Http(HttpEvent::CheckFinished { success, .. }) => {
                if !success {
                    self.http.failed_checks.push(self.http.checks);
                }
                self.http.checks += 1;
            }
            Kernel(K::StepFailed { failure }) => {
                self.failed(&failure.failed_step, &failure.code, kind, Some(&failure));
            }
            Kernel(K::StepFinished { step_id, success }) => {
                self.step(step_id, if success { "succeeded" } else { "failed" })
            }
            Kernel(K::StepSkipped { step_id }) | Http(HttpEvent::StepSkipped { step_id, .. }) => {
                self.step(step_id, "skipped")
            }
            Http(HttpEvent::LoopFinished { reason, .. }) => {
                self.legacy_loop_timeout = reason == postman_flow::LoopFinishReason::Timeout;
            }
            Http(HttpEvent::StepFinished { step_id, outcome }) => {
                if matches!(outcome, StepOutcome::Succeeded) {
                    self.step(step_id, "succeeded");
                } else {
                    self.failed(&step_id, "HttpStepFailed", kind, None);
                    self.step(step_id, "failed");
                }
                self.legacy_loop_timeout = false;
            }
            Kernel(K::FlowFinished { report }) => {
                self.out.outcome = match report.outcome {
                    kernel::RunOutcome::Succeeded => "succeeded",
                    kernel::RunOutcome::Failed => "failed",
                    kernel::RunOutcome::CompletedWithErrors => "completed_with_errors",
                    kernel::RunOutcome::Cancelled => "cancelled",
                }
                .into();
                // Step failures were projected while their HTTP observations were live.
                for f in report.failures {
                    let field = match f.origin {
                        kernel::FailureOrigin::Step => continue,
                        kernel::FailureOrigin::FlowOutput => "flow.outputs",
                        _ => "flow",
                    };
                    let mut d =
                        RunDiagnostic::new(&f.code, FailureCategory::Execution, field.into());
                    d.location.step_id = Some(f.failed_step);
                    self.out.diagnostics.push(d);
                }
                for (name, value) in report.outputs {
                    let inspected = value.inspection();
                    let sensitive = value.is_sensitive()
                        || secrets.is_sensitive(&name, &inspected)
                        || stream.is_sensitive_output(&name, &inspected);
                    self.out.output(name, inspected, sensitive);
                }
            }
            Http(HttpEvent::FlowFinished { success, outputs }) => {
                self.out.outcome = if success { "succeeded" } else { "failed" }.into();
                for (name, value) in outputs {
                    let preview = value.inspection();
                    let sensitive = value.is_sensitive()
                        || preview
                            .value()
                            .is_some_and(|v| secrets.is_sensitive(&name, v))
                        || preview.is_truncated()
                        || !preview.redacted_paths().is_empty();
                    self.out.output(
                        name,
                        preview.value().cloned().unwrap_or_default(),
                        sensitive,
                    );
                }
            }
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No transport timer or policy classification. Only the kernel can end this exchange.
    struct Pending;
    impl HttpTransport for Pending {
        async fn execute(
            &self,
            _: postman_http::request::Request,
            _: postman_http::request::RequestOptions,
        ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn legacy_kernel_deadline_marks_both_pending_http_and_loop_as_timeouts() {
        let source = serde_json::json!({"schema_version":1,"flow":{"name":"wait","steps":[
            {"id":"poll","kind":"repeat_until","max_iterations":2,"interval_ms":5,"timeout_ms":50,
             "until":{"eq":[{"literal":1},{"literal":2}]},
             "steps":[{"id":"fetch","request":{"kind":"http","method":"GET","url":{"literal":"https://example.invalid/"}}}]}
        ]}});
        let plan = multi::parse_document(&source.to_string())
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        let secrets = Default::default();
        let mut report = Report::new(
            RunFlowOutput::new(1, plan.name()),
            &plan,
            Default::default(),
        );
        let mut stream = multi::execute_document(plan, Pending, Default::default()).unwrap();
        while let Some(event) = stream.next_with_failure_kind().await {
            let (event, kind) = event.unwrap();
            report.observe(event, kind, &stream, &secrets);
        }
        let errors = report.out.diagnostics;
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(errors[0].location.step_id.as_deref(), Some("fetch"));
        assert_eq!(errors[0].loop_path[0].iteration, 1);
        assert_eq!(errors[0].category, FailureCategory::Timeout);
        assert_eq!(errors[1].location.step_id.as_deref(), Some("poll"));
        assert!(errors[1].loop_path.is_empty());
        assert_eq!(errors[1].category, FailureCategory::Timeout);
    }
}
