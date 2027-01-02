use futures::{
    future::{select, Either},
    StreamExt,
};
use http_flow::*;
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

#[path = "../../postman-flow/tests/support/versioned_schema.rs"]
mod versioned_schema;

struct Pending {
    polled: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}
struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
impl HttpTransport for Pending {
    async fn execute(
        &self,
        _: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        assert!(options.timeout_ms.is_some_and(|ms| (1..=20).contains(&ms)));
        let _guard = DropFlag(self.dropped.clone());
        self.polled.store(true, Ordering::SeqCst);
        futures::future::pending().await
    }
}
fn poll_plan() -> FlowPlan {
    let document = parse_flow_yaml(
        r#"
schema_version: 1
flow:
  name: bounded pending transport
  steps:
  - id: poll
    kind: repeat_until
    max_iterations: 2
    interval_ms: 1
    timeout_ms: 20
    until: {eq: [{literal: false}, {literal: true}]}
    steps:
    - id: fetch
      request:
        kind: http
        method: GET
        url: {literal: 'https://example.test'}
        options: {timeout_ms: 0}
"#,
    )
    .unwrap();
    compile_flow(
        &document.flow,
        &document.apis,
        &CompileEnvironment::default(),
    )
    .unwrap()
}
#[tokio::test]
async fn optional_run_metadata_is_published_with_the_terminal_event_only() {
    for cancel in [false, true] {
        let metadata = protocol::RunMetadata::default();
        let (token, events) = protocol::execute_flow_with_metadata(
            poll_plan(),
            Pending {
                polled: Default::default(),
                dropped: Default::default(),
            },
            FlowSessionEnvironment::default(),
            |_| false,
            Some(metadata.clone()),
        )
        .unwrap();
        let mut events = Box::pin(events);
        assert!(matches!(
            events.next().await,
            Some(Ok(FlowEvent::FlowStarted { .. }))
        ));
        assert_eq!(metadata.outcome(), None);
        if cancel {
            token.cancel();
            assert!(matches!(
                events.next().await,
                Some(Ok(FlowEvent::FlowFinished { success: false, .. }))
            ));
        }
        drop(events);
        assert_eq!(
            metadata.outcome(),
            cancel.then_some(common_flow::RunOutcome::Cancelled)
        );
    }
}

#[tokio::test]
async fn kernel_deadline_drops_a_transport_that_ignores_timeout_options() {
    let polled = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let transport = Pending {
        polled: polled.clone(),
        dropped: dropped.clone(),
    };
    let stream = execute_flow(poll_plan(), transport, FlowSessionEnvironment::default()).unwrap();
    let result = select(
        Box::pin(stream.collect::<Vec<_>>()),
        Box::pin(futures_timer::Delay::new(Duration::from_secs(1))),
    )
    .await;
    let Either::Left((events, _)) = result else {
        panic!("kernel failed to enforce deadline")
    };
    assert!(polled.load(Ordering::SeqCst));
    assert!(dropped.load(Ordering::SeqCst));
    assert!(events.iter().any(|e| matches!(
        e,
        Ok(FlowEvent::LoopFinished {
            reason: LoopFinishReason::Timeout,
            success: false,
            ..
        })
    )));
    assert!(matches!(
        events.last(),
        Some(Ok(FlowEvent::FlowFinished { success: false, .. }))
    ));
}
#[tokio::test]
async fn dropping_an_inflight_stream_synchronously_drops_the_borrowed_transport_future() {
    let polled = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let transport = Pending {
        polled: polled.clone(),
        dropped: dropped.clone(),
    };
    let mut stream =
        Box::pin(execute_flow(poll_plan(), transport, FlowSessionEnvironment::default()).unwrap());
    while !matches!(
        stream.next().await,
        Some(Ok(FlowEvent::RequestPrepared { .. }))
    ) {}
    assert!(!polled.load(Ordering::SeqCst));
    assert!(futures::poll!(stream.next()).is_pending());
    assert!(polled.load(Ordering::SeqCst));
    drop(stream);
    assert!(dropped.load(Ordering::SeqCst));
}
#[test]
fn facade_union_preserves_the_complete_http_v1_schema() {
    let v1: serde_json::Value = serde_json::from_str(FLOW_DOCUMENT_SCHEMA_JSON).unwrap();
    let union: serde_json::Value =
        serde_json::from_str(include_str!("../../postman-flow/flow-v1.schema.json")).unwrap();
    let mut restored = versioned_schema::standalone(&union, 1);
    restored["$id"] = v1["$id"].clone();
    assert_eq!(v1, restored);
}

#[test]
fn immutable_plan_preserves_v1_public_traits() {
    fn compatible<
        T: Clone
            + std::fmt::Debug
            + PartialEq
            + Send
            + Sync
            + Unpin
            + std::panic::UnwindSafe
            + std::panic::RefUnwindSafe,
    >() {
    }
    compatible::<FlowPlan>();
}
