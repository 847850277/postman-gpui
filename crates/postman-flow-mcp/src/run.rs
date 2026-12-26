use super::*;
use futures::StreamExt;
use postman_flow::{kernel, FlowEvent as HttpEvent, StepOutcome};
use postman_http::HttpTransport;
use std::time::Duration;
use tokio::time::{timeout, Instant};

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
    pub diagnostics: Vec<FlowDiagnostic>,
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
        let compiled = self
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
        let mut out = RunFlowOutput {
            schema_version: compiled.schema_version(),
            flow_name: compiled.name().into(),
            outcome: "failed".into(),
            steps: vec![],
            outputs: BTreeMap::new(),
            redacted_outputs: vec![],
            diagnostics: vec![],
        };
        let mut stream = multi::start_compiled_flow(transport, compiled, args.inputs, session)
            .map_err(|_| "cannot bind run inputs or datasource profiles (check host connections in --datasources or --policy)")?;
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
            let _ = timeout(Duration::from_millis(250), async {
                while stream.next().await.is_some() {}
            })
            .await;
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
            policy.sql.contains_secret(&kernel::FlowValue::from(label))
                || policy.secrets.is_sensitive("", &text)
                || stream.is_sensitive_output("", &text)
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
            redact(&mut step.id);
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
        use kernel::FlowEvent as K;
        use multi::MultiEvent::{Http, Kernel};
        match event {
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
                    kernel::RunOutcome::Failed => "failed",
                    kernel::RunOutcome::CompletedWithErrors => "completed_with_errors",
                    kernel::RunOutcome::Cancelled => "cancelled",
                }
                .into();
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
                        || policy.sql.contains_secret(&value)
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
