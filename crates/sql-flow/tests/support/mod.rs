#![allow(dead_code)]
use common_flow::*;
use futures::{future::BoxFuture, StreamExt};
use sql_flow::*;
use std::{collections::BTreeMap, sync::Arc};

pub fn sql(id: &str, definition: SqlStepDefinition, runtime: &SqlRuntime) -> StepDefinition {
    StepDefinition::new(
        id,
        StepAction::Domain(Arc::new(SqlStep::new(definition, runtime.catalog()))),
    )
}
pub fn tx(
    id: &str,
    action: TransactionAction,
    mode: ExecutionMode,
    dry_run: bool,
    dialect: SqlDialect,
    runtime: &SqlRuntime,
) -> StepDefinition {
    StepDefinition::new(
        id,
        StepAction::Domain(Arc::new(TransactionStep::new(
            TransactionStepDefinition {
                datasource: "main".into(),
                dialect,
                transaction: "scope".into(),
                action,
                mode,
                dry_run,
                isolation: IsolationLevel::Serializable,
            },
            runtime.catalog(),
        ))),
    )
}
pub fn flow(steps: Vec<StepDefinition>) -> FlowDefinition {
    let mut flow = FlowDefinition::new("sql_test");
    flow.steps = steps;
    flow
}
pub fn stream(flow: &FlowDefinition, runtime: &SqlRuntime) -> RunStream {
    execute_flow(
        compile_flow(flow, &CompileEnvironment::default()).unwrap(),
        FlowSessionEnvironment {
            hooks: Arc::new(runtime.clone()),
            normalize_durations: true,
            ..Default::default()
        },
    )
    .unwrap()
}
pub async fn run(flow: &FlowDefinition, runtime: &SqlRuntime) -> (Vec<FlowEvent>, RunReport) {
    let mut stream = stream(flow, runtime);
    let events = stream.by_ref().collect::<Vec<_>>().await;
    (events, stream.report().unwrap().clone())
}
pub fn exported(events: &[FlowEvent], step: &str, name: &str) -> FlowValue {
    events
        .iter()
        .find_map(|e| match e {
            FlowEvent::OutputExported {
                step_id,
                name: n,
                value,
            } if step_id == step && n == name => Some(value.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing output {step}.{name}"))
}
pub fn query(text: &str, dialect: SqlDialect) -> SqlStepDefinition {
    SqlStepDefinition::new("main", dialect, text)
}
pub fn write(text: &str, dialect: SqlDialect) -> SqlStepDefinition {
    let mut d = query(text, dialect);
    d.mode = ExecutionMode::Write;
    d
}
pub fn enlisted(mut d: SqlStepDefinition) -> SqlStepDefinition {
    d.transaction = Some("scope".into());
    d
}
pub fn assert_eq_projection(actual: Projection, expected: impl Into<FlowValue>) -> SqlAssertion {
    SqlAssertion {
        actual,
        predicate: Predicate::Eq,
        expected: SqlValueRef::literal(expected),
    }
}
pub fn full_policy(table: &str) -> WritePolicy {
    WritePolicy {
        insert: true,
        update: true,
        delete: true,
        upsert: true,
        table_allowlist: [table.into()].into(),
    }
}
struct Pending;
impl DomainStep for Pending {
    fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: BTreeMap::new(),
            writes: BTreeMap::new(),
            executor: Arc::new(Pending),
        })
    }
}
impl StepExecutor for Pending {
    fn execute<'a>(&'a self, _: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(futures::future::pending())
    }
}
pub fn pending() -> StepDefinition {
    StepDefinition::new("pending", StepAction::Domain(Arc::new(Pending)))
}
pub async fn reach_pending(stream: &mut RunStream) {
    while let Some(event) = stream.next().await {
        if matches!(event, FlowEvent::StepStarted { step_id } if step_id == "pending") {
            return;
        }
    }
    panic!("run ended before pending step");
}

struct LogValue;
impl DomainStep for LogValue {
    fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: BTreeMap::from([(
                "value".into(),
                ValueReference::step_output("secret", "scalar"),
            )]),
            writes: BTreeMap::new(),
            executor: Arc::new(LogValue),
        })
    }
}
impl StepExecutor for LogValue {
    fn execute<'a>(
        &'a self,
        mut cx: StepContext<'a>,
    ) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            cx.log(cx.inputs["value"].clone());
            Ok(BTreeMap::new())
        })
    }
}
pub fn log_secret() -> StepDefinition {
    StepDefinition::new("log_secret", StepAction::Domain(Arc::new(LogValue)))
}
