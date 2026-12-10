use super::*;
use futures::StreamExt;
use postman_flow::{kernel, FlowEvent as HttpEvent, StepOutcome};
use postman_http::HttpTransport;
use std::time::Duration;
use tokio::time::{timeout, Instant};

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunFlowOutput {
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Value>")]
    pub outcomes: Option<kernel::OutcomeReport>,
    pub schema_version: u64,
    pub flow_name: String,
    pub steps: Vec<RunStep>,
    pub outputs: BTreeMap<String, Value>,
    pub redacted_outputs: Vec<String>,
    pub diagnostics: Vec<FlowDiagnostic>,
    pub cleanup: Vec<RunCleanup>,
    #[serde(skip)]
    #[schemars(skip)]
    groups: Vec<String>,
    #[serde(skip)]
    #[schemars(skip)]
    sources: BTreeMap<String, multi::SourceLocation>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct RunStep {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Value>")]
    pub classification: Option<kernel::StepClassification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<multi::SourceLocation>,
    pub id: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_path: Vec<String>,
}
#[derive(Debug, Serialize, JsonSchema)]
pub struct RunCleanup {
    pub step_id: String,
    pub group_path: Vec<String>,
    pub success: bool,
    pub failure_count: usize,
}

impl FlowMcpServer {
    pub(super) fn execution_policy(&self) -> Result<&Arc<HostSecurityPolicy>, String> {
        self.policy.as_ref().ok_or_else(|| {
            "execution disabled (host must configure --enable-run and --policy FILE)".into()
        })
    }

    /// The injected transport is still subject to the complete host policy.
    pub async fn run_with_transport<T: HttpTransport>(
        &self,
        args: RunFlowArguments,
        inner: T,
    ) -> Result<RunFlowOutput, String> {
        let policy = self.execution_policy()?;
        let deadline = Instant::now() + Duration::from_millis(policy.budgets.run_timeout_ms);
        let file = args.source.path.clone();
        let doc = multi::parse_document(&self.source(args.source)?).map_err(|p| details(&p))?;
        let schema_version = doc.schema_version();
        let compiled = self
            .compile(doc, file.as_deref())
            .map_err(|p| details(&p))?;
        let mut session = multi::MultiSession {
            sql: Some(policy.sql.clone()),
            ..Default::default()
        };
        for (name, raw) in args.inputs {
            if !compiled.declares_input(&name) {
                return Err("run inputs contain an undeclared input name".into());
            }
            let value = if schema_version == 1 {
                kernel::FlowValue::from_legacy_json(raw)
            } else {
                multi::input_value(raw).map_err(|_| "invalid typed run input")?
            };
            session.inputs.insert(name, value);
        }
        let transport = PolicyHttpTransport::new(inner, policy.clone());
        let mut out = RunFlowOutput {
            schema_version,
            outcomes: None,
            flow_name: compiled.name().into(),
            outcome: "failed".into(),
            steps: vec![],
            outputs: BTreeMap::new(),
            redacted_outputs: vec![],
            diagnostics: vec![],
            cleanup: vec![],
            groups: vec![],
            sources: compiled
                .steps()
                .iter()
                .filter_map(|(id, s)| s.source.clone().map(|s| (id.clone(), s)))
                .collect(),
        };
        let mut stream = multi::execute_document(compiled, transport, session)
            .map_err(|_| "cannot bind run inputs or datasource profiles")?;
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
            match event {
                None => break false,
                Some(Err(_)) => {
                    out.failure(
                        "RunFailed",
                        None,
                        "Flow execution failed",
                        "Check declared inputs and step results.",
                    );
                    break false;
                }
                Some(Ok(event)) => {
                    let finished = matches!(
                        event,
                        multi::MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { .. })
                            | multi::MultiEvent::Http(HttpEvent::FlowFinished { .. })
                    );
                    out.observe(event, &stream, policy);
                    if finished {
                        break false;
                    }
                }
            }
        };
        if expired {
            if let Some(token) = stream.cancellation_token() {
                token.cancel();
            }
            // Poll finish hooks for transaction rollback. Dropping a still-dirty
            // stream also discards its leases and the pending transport future.
            let drained = timeout(
                Duration::from_millis(policy.budgets.cleanup_timeout_ms),
                async {
                    while let Some(event) = stream.next().await {
                        if let Ok(event) = event {
                            out.observe(event, &stream, policy);
                        }
                    }
                },
            )
            .await;
            if drained.is_err() {
                out.failure(
                    "HostCleanupTimeout",
                    None,
                    "Cleanup exceeded the host budget",
                    "Inspect cleanup results; synchronous resource guards remain active.",
                );
            }
            out.outcome = "timed_out".into();
            out.failure(
                "RunTimeout",
                None,
                "Run exceeded the host wall-clock budget",
                "Reduce the work performed by this flow.",
            );
        }
        out.redact_labels(|label| {
            let text = Value::from(label);
            policy.secrets.is_sensitive("", &text) || stream.is_sensitive_output("", &text)
        });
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
            if let Some(c) = &mut step.classification {
                c.redact_labels(redact);
            }
            if let Some(source) = &mut step.source {
                source.redact_labels(redact);
            }
            redact(&mut step.id);
            step.group_path.iter_mut().for_each(&redact);
        }
        if let Some(outcomes) = &mut self.outcomes {
            for c in &mut outcomes.steps {
                c.redact_labels(redact);
            }
        }
        self.sources.clear();
        self.groups.clear();
        for cleanup in &mut self.cleanup {
            redact(&mut cleanup.step_id);
            cleanup.group_path.iter_mut().for_each(&redact);
        }
        for d in &mut self.diagnostics {
            if let Some(id) = &mut d.location.step_id {
                redact(id);
            }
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
    fn failure(&mut self, code: &str, step_id: Option<String>, message: &str, hint: &str) {
        self.diagnostics.push(FlowDiagnostic {
            code: code.into(),
            location: multi::FlowDiagnosticLocation {
                field: if step_id.is_some() {
                    "flow.steps"
                } else {
                    "flow"
                }
                .into(),
                step_id,
                ..Default::default()
            },
            message: message.into(),
            hint: hint.into(),
        });
    }
    fn step(&mut self, id: String, outcome: &str) {
        self.steps.push(RunStep {
            classification: None,
            source: self.sources.get(&id).cloned(),
            id,
            outcome: outcome.into(),
            group_path: self.groups.clone(),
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
        use kernel::FlowEvent as K;
        use multi::MultiEvent::{Http, Kernel};
        match event {
            Kernel(K::StepClassified { classification }) => {
                if let Some(step) = self
                    .steps
                    .iter_mut()
                    .rev()
                    .find(|s| s.id == classification.step_id)
                {
                    step.outcome = classification.outcome.as_str().into();
                    step.classification = Some(*classification);
                }
            }
            Kernel(K::GroupStarted { step_id }) => self.groups.push(step_id),
            Kernel(K::GroupFinished { .. }) => {
                self.groups.pop();
            }
            Kernel(K::CleanupFinished {
                step_id,
                success,
                failure_count,
            }) => self.cleanup.push(RunCleanup {
                step_id,
                group_path: self.groups.clone(),
                success,
                failure_count,
            }),
            Kernel(K::StepFinished { step_id, success }) => {
                self.step(step_id, if success { "succeeded" } else { "failed" })
            }
            Kernel(K::StepSkipped { step_id }) | Http(HttpEvent::StepSkipped { step_id, .. }) => {
                self.step(step_id, "skipped")
            }
            Http(HttpEvent::StepFinished { step_id, outcome }) => {
                if matches!(outcome, StepOutcome::Succeeded) {
                    self.step(step_id, "succeeded");
                } else {
                    self.failure(
                        "HttpStepFailed",
                        Some(step_id.clone()),
                        "HTTP step failed",
                        "Check the host allowlist, request and response checks.",
                    );
                    self.step(step_id, "failed");
                }
            }
            Kernel(K::FlowFinished { report }) => {
                self.outcome = match report.outcome {
                    kernel::RunOutcome::Succeeded => "succeeded",
                    kernel::RunOutcome::Blocked => "blocked",
                    kernel::RunOutcome::Failed => "failed",
                    kernel::RunOutcome::CompletedWithErrors => "completed_with_errors",
                    kernel::RunOutcome::Cancelled => "cancelled",
                }
                .into();
                self.outcomes = report.outcomes;
                for f in report.failures {
                    self.failure(
                        &f.code,
                        Some(f.failed_step),
                        "Flow execution failed",
                        "Check step inputs, assertions and host permissions.",
                    );
                }
                for (name, value) in report.outputs {
                    let inspected = value.inspection();
                    let sensitive = value.is_sensitive()
                        || policy.secrets.is_sensitive(&name, &inspected)
                        || stream.is_sensitive_output(&name, &inspected);
                    self.output(name, inspected, sensitive);
                }
            }
            Http(HttpEvent::FlowFinished { success, outputs }) => {
                self.outcome = if success { "succeeded" } else { "failed" }.into();
                for (name, value) in outputs {
                    let preview = value.inspection();
                    let sensitive = value.is_sensitive()
                        || preview
                            .value()
                            .is_some_and(|v| policy.secrets.is_sensitive(&name, v))
                        || preview.is_truncated()
                        || !preview.redacted_paths().is_empty();
                    self.output(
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
