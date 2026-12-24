use super::*;
use futures::StreamExt;
use postman_flow::{kernel, FlowEvent as HttpEvent, StepOutcome};
use postman_http::HttpTransport;
use std::time::Duration;
use tokio::time::{timeout, Instant};

mod report;
pub use report::{FailureCategory, RunDiagnostic, RunFlowOutput, RunStep};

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
        let source = self.resolved(args.source)?;
        let doc = multi::parse_document(&source.yaml).map_err(|p| source_details(&source, &p))?;
        let schema_version = doc.schema_version();
        let compiled = doc
            .compile(&self.options)
            .map_err(|p| source_details(&source, &p))?;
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
        let mut out = RunFlowOutput::new(schema_version, compiled.name());
        let mut inputs = postman_flow::protocol::HttpInspector::default();
        if let Some((index, name)) = compiled.inspect_run_inputs(&session.inputs, &mut inputs) {
            out.missing_input(index, name);
            out.finish(&source, |label| {
                let text = Value::from(label);
                policy.secrets.is_sensitive("", &text) || inputs.is_sensitive("", &text)
            });
            return Ok(out);
        }
        let transport = PolicyHttpTransport::new(inner, policy.clone());
        let mut report = report::Report::new(out, &compiled, transport.failure.clone());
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
                event = stream.next_with_failure_kind() => event,
            };
            match event {
                None => break false,
                Some(Err(_)) => {
                    report.interrupted("RunFailed", FailureCategory::Execution);
                    break false;
                }
                Some(Ok((event, kind))) => {
                    let finished = matches!(
                        event,
                        multi::MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { .. })
                            | multi::MultiEvent::Http(HttpEvent::FlowFinished { .. })
                    );
                    report.observe(event, kind, &stream, &policy.secrets);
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
            report.out.outcome = "timed_out".into();
            report.interrupted("RunTimeout", FailureCategory::Timeout);
        }
        report.out.finish(&source, |label| {
            let text = Value::from(label);
            policy.secrets.is_sensitive("", &text)
                || inputs.is_sensitive("", &text)
                || stream.is_sensitive_output("", &text)
        });
        Ok(report.out)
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
