#![cfg(all(feature = "http", feature = "sql"))]
mod multi_domain_support;
use futures::{future::BoxFuture, StreamExt};
use multi_domain_support::*;
use postman_flow::{
    kernel::{self, FlowEvent},
    multi::{self, CompileOptions, DatasourceConfig, MultiEvent, MultiSession},
};
use serde_json::{json, Value};
use std::{
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

struct MovingClock(AtomicUsize);
impl kernel::Clock for MovingClock {
    fn unix_time_ms(&self) -> u64 {
        NOW as u64 + 60000 * self.0.fetch_add(1, Ordering::SeqCst) as u64
    }
    fn monotonic_ms(&self) -> u64 {
        0
    }
    fn sleep(&self, _: u64) -> BoxFuture<'static, ()> {
        Box::pin(futures::future::pending())
    }
}

fn run(lab: &Lab, file: &str) -> Value {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(observe(lab, file))
}

async fn observe(lab: &Lab, file: &str) -> Value {
    let config = DatasourceConfig::load(std::slice::from_ref(&lab.config), &[])
        .unwrap()
        .runtime();
    let source = fs::read_to_string(fixture(file)).unwrap();
    let options = CompileOptions {
        catalog: Some(config.catalog()),
        ..Default::default()
    };
    let plan = multi::parse_document(&source)
        .unwrap()
        .compile(&options)
        .unwrap();
    let inputs = [
        ("host", "http://local.test"),
        ("spot_host", "http://local.test"),
        ("bark_url", "http://local.test/bark"),
    ]
    .into_iter()
    .filter(|(name, _)| plan.declares_input(name))
    .map(|(name, value)| (name.into(), value.into()))
    .collect();
    let clock = Arc::new(MovingClock(AtomicUsize::new(0)));
    let session = MultiSession {
        inputs,
        sql: Some(config),
        clock: clock.clone(),
        ..Default::default()
    };
    let mut builder = multi::ExecutionTraceBuilder::new(&plan, Default::default());
    let mut events =
        multi::execute_document(plan.clone(), InProcess(&lab.service), session).unwrap();
    let mut steps = Vec::new();
    while let Some(event) = events.next().await {
        if let Some(update) = builder.observe(&event, Some(&events)) {
            assert!(!serde_json::to_string(&update).unwrap().contains(TOKEN));
        }
        let event = event.unwrap();
        assert!(
            !format!("{event:?}").contains(TOKEN),
            "inspection leaked a token"
        );
        match event {
            MultiEvent::Kernel(FlowEvent::StepSkipped { step_id }) => {
                steps.push(json!({"step_id": step_id, "status": "skipped"}));
            }
            MultiEvent::Kernel(FlowEvent::StepFinished { step_id, success }) => {
                let status = if success { "succeeded" } else { "failed" };
                steps.push(json!({"step_id": step_id, "status": status}));
            }
            MultiEvent::Kernel(FlowEvent::FlowFinished { report }) => {
                let trace = builder.finish();
                assert_eq!(trace.summary.outcome, Some(report.outcome));
                assert_eq!(trace.summary.failure_count, report.failures.len());
                assert!(!format!("{trace:?}").contains(TOKEN));
                if file == API {
                    let [root, register, query, verify] = &trace.spans[..] else {
                        panic!("expected one invocation per step")
                    };
                    assert_eq!(register.name, "flow.step.http");
                    assert_eq!(query.name, "flow.step.sql");
                    assert_eq!(verify.name, "flow.step.http");
                    for step in [register, query, verify] {
                        assert_eq!(step.parent_span_id, Some(root.span_id));
                    }
                }
                if file == MONITOR {
                    assert_eq!(clock.0.load(Ordering::SeqCst), 1);
                }
                let redacted: Vec<_> = report
                    .outputs
                    .iter()
                    .filter(|(_, v)| v.is_sensitive())
                    .map(|(k, _)| k)
                    .collect();
                return json!({
                    "outcome": report.outcome, "outputs": report.outputs, "failures": report.failures,
                    "redacted_outputs": redacted, "steps": steps,
                });
            }
            MultiEvent::Http(
                postman_flow::HttpEvent::RequestPrepared { inspection, .. }
                | postman_flow::HttpEvent::ResponseReceived { inspection, .. },
            ) => {
                assert!(inspection.original_json().is_none());
            }
            _ => {}
        }
    }
    panic!("missing terminal report")
}
#[test]
fn verify_api_and_persisted_row() {
    api_db(run);
}
#[test]
fn exact_window_and_first_sample() {
    monitor(run);
}
#[test]
fn batch_continues_and_retries_failed_items() {
    mixed_batch(run);
}
#[test]
fn durable_grant_survives_write_back_failure() {
    reconcile(run);
}
