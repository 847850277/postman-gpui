use super::*;
use futures::{future::BoxFuture, StreamExt};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

mod arithmetic;
mod compile_values;
mod execution;
mod get;
mod lifecycle;
mod merge;
mod transform;

type Execute =
    dyn for<'a> Fn(StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> + Send + Sync;
#[derive(Clone)]
struct Mock {
    reads: Reads,
    writes: Writes,
    execute: Arc<Execute>,
}
impl DomainStep for Mock {
    fn compile(&self, _at: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: self.reads.clone(),
            writes: self.writes.clone(),
            executor: Arc::new(self.clone()),
        })
    }
}
impl StepExecutor for Mock {
    fn execute<'a>(
        &'a self,
        context: StepContext<'a>,
    ) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        (self.execute)(context)
    }
}
fn mock(
    id: &str,
    reads: Reads,
    writes: &[(&str, bool)],
    execute: impl for<'a> Fn(StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>>
        + Send
        + Sync
        + 'static,
) -> StepDefinition {
    StepDefinition::new(
        id,
        StepAction::Domain(Arc::new(Mock {
            reads,
            writes: writes
                .iter()
                .map(|(n, s)| ((*n).into(), OutputSpec { sensitive: *s }))
                .collect(),
            execute: Arc::new(execute),
        })),
    )
}
fn echo(id: &str, value: ValueReference) -> StepDefinition {
    mock(
        id,
        BTreeMap::from([("value".into(), value)]),
        &[("value", false)],
        |mut cx| {
            Box::pin(async move {
                let value = cx.inputs["value"].clone();
                cx.log(value.clone());
                Ok(BTreeMap::from([("value".into(), value)]))
            })
        },
    )
}
fn fail(id: &str) -> StepDefinition {
    mock(id, BTreeMap::new(), &[], |_| {
        Box::pin(async { Err(StepError::new("MockFailure", "controlled failure")) })
    })
}
fn definition(steps: Vec<StepDefinition>) -> FlowDefinition {
    let mut flow = FlowDefinition::new("offline");
    flow.steps = steps;
    flow
}
fn output(flow: &mut FlowDefinition, name: &str, reference: ValueReference) {
    flow.outputs.push(FlowOutputSpec {
        name: name.into(),
        value: reference,
    });
}
fn plan(flow: &FlowDefinition) -> FlowPlan {
    compile_flow(flow, &CompileEnvironment::default()).unwrap_or_else(|e| panic!("{e:?}"))
}
async fn run(
    flow: &FlowDefinition,
    environment: FlowSessionEnvironment,
) -> (Vec<FlowEvent>, RunReport) {
    let mut stream = execute_flow(plan(flow), environment).unwrap();
    let mut events = vec![];
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    (events, stream.report().unwrap().clone())
}
#[derive(Default)]
struct TestClock {
    now: Arc<AtomicU64>,
}
impl Clock for TestClock {
    fn unix_time_ms(&self) -> u64 {
        1_700_000_000_123 + self.now.load(Ordering::SeqCst)
    }
    fn monotonic_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
    fn sleep(&self, milliseconds: u64) -> BoxFuture<'static, ()> {
        let now = self.now.clone();
        Box::pin(async move {
            now.fetch_add(milliseconds, Ordering::SeqCst);
        })
    }
}
#[derive(Default)]
struct TestRandom {
    next: AtomicU64,
}
impl RandomProvider for TestRandom {
    fn uuid(&self) -> uuid::Uuid {
        uuid::Uuid::from_u128(self.next.fetch_add(1, Ordering::SeqCst) as u128)
    }
    fn random_int(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst)
    }
}
fn environment() -> FlowSessionEnvironment {
    FlowSessionEnvironment {
        clock: Arc::new(TestClock::default()),
        random: Arc::new(TestRandom::default()),
        ..Default::default()
    }
}
fn each(steps: Vec<StepDefinition>, policy: LoopErrorPolicy, limit: usize) -> StepDefinition {
    StepDefinition::new(
        "each",
        StepAction::ForEach(ForEachDefinition {
            items: ValueReference::array([
                ValueReference::literal(10_i64),
                ValueReference::literal(20_i64),
            ]),
            item_name: "item".into(),
            index_name: Some("index".into()),
            max_iterations: limit,
            on_error: policy,
            steps,
            collect: vec![],
        }),
    )
}
fn repeat(steps: Vec<StepDefinition>, until: ConditionExpr, limit: usize) -> StepDefinition {
    StepDefinition::new(
        "poll",
        StepAction::RepeatUntil(RepeatUntilDefinition {
            steps,
            until,
            max_iterations: limit,
            interval_ms: 10,
            timeout_ms: 100,
            fail_when: None,
            carry: vec![],
        }),
    )
}

mod compatibility;

use crate::observation::*;

#[derive(Default)]
struct Recording(Mutex<Vec<Observation>>);
impl RunObserver for Recording {
    fn observe(&self, observation: Observation) {
        self.0.lock().unwrap().push(observation);
    }
}

async fn observed(
    flow: &FlowDefinition,
    environment: FlowSessionEnvironment,
) -> ((Vec<FlowEvent>, RunReport), Vec<Observation>) {
    observed_plan(plan(flow), environment).await
}

async fn observed_plan(
    plan: FlowPlan,
    environment: FlowSessionEnvironment,
) -> ((Vec<FlowEvent>, RunReport), Vec<Observation>) {
    let mut stream = execute_flow(plan, environment).unwrap();
    let records = Arc::new(Recording::default());
    assert!(stream.observer_handle().attach(records.clone()));
    assert!(records.0.lock().unwrap().is_empty());
    let events = stream.by_ref().collect().await;
    let report = stream.report().unwrap().clone();
    let records = std::mem::take(&mut *records.0.lock().unwrap());
    ((events, report), records)
}
