use common_flow::*;
use futures::future::BoxFuture;
use std::sync::Arc;

pub(super) struct IterationOutcome;
impl DomainStep for IterationOutcome {
    fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: [("failures".into(), ValueReference::IterationFailures)].into(),
            writes: [
                "has_failure",
                "failure_count",
                "failed_step",
                "failure_code",
                "failure_message",
                "failures",
            ]
            .into_iter()
            .map(|n| (n.into(), OutputSpec::default()))
            .collect(),
            executor: Arc::new(Self),
        })
    }
}
impl StepExecutor for IterationOutcome {
    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            let last = cx.failures.last();
            let field = |pick: fn(&IterationFailure) -> &String| {
                last.map(|f| FlowValue::from(pick(f).as_str()))
                    .unwrap_or_else(FlowValue::null)
            };
            Ok([
                ("has_failure".into(), last.is_some().into()),
                ("failure_count".into(), (cx.failures.len() as i128).into()),
                ("failed_step".into(), field(|f| &f.failed_step)),
                ("failure_code".into(), field(|f| &f.code)),
                ("failure_message".into(), field(|f| &f.message)),
                ("failures".into(), cx.inputs["failures"].clone()),
            ]
            .into())
        })
    }
}
