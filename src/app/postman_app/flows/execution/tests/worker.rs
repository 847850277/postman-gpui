use super::*;
use postman_flow::FlowEvent;
use std::sync::atomic::Ordering;

fn polling(interval: u64) -> FlowDocument {
    parse_flow_yaml(&format!(
        r#"
schema_version: 1
flow:
  name: polling
  steps:
    - id: poll
      kind: repeat_until
      max_iterations: 2
      interval_ms: {interval}
      timeout_ms: 60000
      until: {{ eq: [{{ literal: false }}, {{ literal: true }}] }}
      steps:
        - id: fetch
          request:
            kind: http
            method: GET
            url: {{ literal: "http://localhost/poll" }}
"#
    ))
    .unwrap()
}

#[tokio::test]
async fn cancellation_drops_the_active_request_before_ack_and_prevents_later_steps() {
    let document = document("http://localhost/test");
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), true);
    let requests = transport.requests.clone();
    let dropped = transport.dropped.clone();
    let (sender, mut receiver) = mpsc::channel(64);
    let (cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&document),
        transport,
        MultiSession::default(),
        cancelled,
        sender,
    ));
    while requests.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    cancel.send(()).unwrap();
    let mut run = Run::new(1, 1, &document);
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(run.steps[0].status, Status::Cancelled);
    assert_eq!(run.steps[1].status, Status::NotExecuted);
    assert_eq!(run.results.nodes[0].status, Status::Cancelled);
    assert_eq!(run.results.nodes[1].status, Status::NotExecuted);
    assert!(run.results.nodes[0].http[0].is_some());
    assert!(run.results.nodes[0].http[1].is_none());
    assert!(run.results.nodes[1].http.iter().all(Option::is_none));
    assert!(run.results.outputs_json().is_none());
}

#[tokio::test]
async fn outcomes_are_real_and_raw_failures_or_response_values_do_not_reach_feedback() {
    let document = document("http://localhost/test");
    for (response, status, expected) in [
        (
            Ok(HttpResponse::new(200, vec![], "secret-response".into())),
            Status::Succeeded,
            "HTTP 200",
        ),
        (
            Ok(HttpResponse::new(503, vec![], "secret-response".into())),
            Status::Failed,
            "Response checks failed",
        ),
        (
            Err(HttpError::Timeout { timeout_ms: 10 }),
            Status::Failed,
            "Request timed out",
        ),
        (
            Err(HttpError::network(
                "Bearer secret-runtime https://user:pass@test",
            )),
            Status::Failed,
            "Network request failed",
        ),
    ] {
        let (sender, mut receiver) = mpsc::channel(64);
        let (_cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(drive(
            plan(&document),
            controlled(response, false),
            MultiSession::default(),
            cancelled,
            sender,
        ));
        let mut run = Run::new(1, 1, &document);
        let text = finish(&mut receiver, &mut run).await.join("\n");
        worker.await.unwrap();
        assert_eq!(run.status, status);
        assert!(text.contains(expected), "{text}");
        for secret in ["secret-response", "secret-runtime", "user:pass"] {
            assert!(!text.contains(secret));
        }
    }
}

#[tokio::test]
async fn cancel_polling_wait_and_report_iteration_limit_truthfully() {
    for cancelled_run in [true, false] {
        let document = polling(if cancelled_run { 30000 } else { 1 });
        let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), false);
        let count = transport.requests.clone();
        let (sender, mut receiver) = mpsc::channel(64);
        let (cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(drive(
            plan(&document),
            transport,
            MultiSession::default(),
            cancelled,
            sender,
        ));
        let mut run = Run::new(1, 1, &document);
        if cancelled_run {
            loop {
                let message = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let Message::Event(event, observed) = message {
                    let waiting = matches!(event, FlowEvent::LoopWaiting { .. });
                    run.event(event, observed);
                    if waiting {
                        break;
                    }
                }
            }
            assert_eq!(run.steps[0].status, Status::Waiting);
            cancel.send(()).unwrap();
        }
        let logs = finish(&mut receiver, &mut run).await.join("\n");
        worker.await.unwrap();
        assert_eq!(
            run.status,
            if cancelled_run {
                Status::Cancelled
            } else {
                Status::Failed
            }
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            if cancelled_run { 1 } else { 2 }
        );
        assert!(run.results.outputs_json().is_none());
        assert_eq!(run.results.nodes[0].status, run.status);
        if cancelled_run {
            assert_eq!(run.results.nodes[0].executed, Some(1));
            assert!(run.results.nodes[0].detail.contains("Cancelled"));
        } else {
            assert!(logs.contains("Iteration limit reached"), "{logs}");
            assert_eq!(run.results.nodes[0].executed, Some(2));
        }
    }
}

#[tokio::test]
async fn cancellation_is_responsive_even_when_the_ui_mailbox_is_full() {
    let document = document("http://localhost/full");
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), false);
    let count = transport.requests.clone();
    let (sender, mut receiver) = mpsc::channel(1);
    let (cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&document),
        transport,
        MultiSession::default(),
        cancelled,
        sender,
    ));
    tokio::time::sleep(Duration::from_millis(10)).await;
    cancel.send(()).unwrap();
    let mut run = Run::new(1, 1, &document);
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn skipped_steps_and_sensitive_outputs_have_no_false_success_or_value_projection() {
    let mut document = document("http://localhost/test");
    document
        .flow
        .inputs
        .push(postman_flow::FlowInputSpec::with_default("token", "secret-output").sensitive());
    document.flow.outputs.push(postman_flow::FlowOutputSpec {
        name: "token".into(),
        value: postman_flow::ValueReference::input("token"),
    });
    document.flow.steps[0].when = Some(postman_flow::ConditionExpr::eq(
        postman_flow::JsonTemplate::literal(false),
        postman_flow::JsonTemplate::literal(true),
    ));
    let mut run = Run::new(1, 4, &document);
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&document),
        controlled(Ok(HttpResponse::new(200, vec![], String::new())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let logs = finish(&mut receiver, &mut run).await.join("\n");
    worker.await.unwrap();
    assert!(!logs.contains("secret-output"));
    assert_eq!(run.steps[0].status, Status::Skipped);
    assert_eq!(run.steps[1].status, Status::Succeeded);
    assert_eq!(run.output_count, 1);
    assert!(run.label(5).contains("Earlier revision"));
    let next = Run::new(2, 5, &document);
    assert_eq!(next.output_count, 0);
    assert!(next.steps.iter().all(|s| s.status == Status::NotExecuted));
}

#[tokio::test]
async fn saturated_mailbox_cannot_delay_active_request_drop_or_v2_cleanup() {
    use postman_http::{
        request::{Request, RequestOptions},
        HttpTransport,
    };
    use std::sync::{atomic::AtomicUsize, Arc};
    struct Pending {
        active: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
        cleaned: Arc<AtomicUsize>,
    }
    struct Guard(Arc<AtomicUsize>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl HttpTransport for Pending {
        async fn execute(
            &self,
            request: Request,
            _: RequestOptions,
        ) -> Result<HttpResponse, HttpError> {
            if request.url.ends_with("/cleanup") {
                self.cleaned.fetch_add(1, Ordering::SeqCst);
                return Ok(HttpResponse::new(200, vec![], String::new()));
            }
            self.active.fetch_add(1, Ordering::SeqCst);
            let _guard = Guard(self.dropped.clone());
            std::future::pending().await
        }
    }
    async fn observed(counter: &AtomicUsize, expected: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while counter.load(Ordering::SeqCst) < expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("execution must progress without UI consumption");
    }
    for (version, cleanup_steps) in [(1, 0), (2, 1), (2, 80)] {
        let cleanup:Vec<_>=(0..cleanup_steps).map(|i|serde_json::json!({"id":format!("release_{i}"),"kind":"http","method":"GET","url":"https://example.test/cleanup"})).collect();
        let doc = if version == 1 {
            postman_flow::multi::Document::V1(document("https://example.test/pending"))
        } else {
            postman_flow::multi::parse_document(&serde_json::json!({"schema_version":2,"flow":{"name":"Cancellation cleanup","steps":[
                {"id":"first","kind":"http","method":"GET","url":"https://example.test/pending"},
                {"id":"second","kind":"http","method":"GET","url":"https://example.test/later"}
            ],"finally":{"steps":cleanup}}}).to_string()).unwrap()
        };
        let mut run = Run::from_summary(1, 1, &doc.summary());
        let active = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let cleaned = Arc::new(AtomicUsize::new(0));
        let (sender, mut receiver) = mpsc::channel(1);
        let (cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(drive(
            doc.compile(&Default::default()).unwrap(),
            Pending {
                active: active.clone(),
                dropped: dropped.clone(),
                cleaned: cleaned.clone(),
            },
            MultiSession::default(),
            cancelled,
            sender.clone(),
        ));
        loop {
            let message = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .unwrap();
            if let Message::Event(event, at) = message {
                let prepared = matches!(event, FlowEvent::RequestPrepared { .. });
                run.event(event, at);
                if prepared {
                    break;
                }
            }
        }
        observed(&active, 1).await;
        // Keep the UI queue full until after request disposal and cleanup. This
        // assertion is deliberately before finish(), which resumes UI consumption.
        match sender.try_send(Message::Tick) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => (),
            Err(_) => panic!("worker mailbox closed before cancellation"),
        }
        assert_eq!(sender.capacity(), 0);
        cancel.send(()).unwrap();
        observed(&dropped, 1).await;
        if version == 2 {
            observed(&cleaned, cleanup_steps).await;
        }
        assert_eq!(active.load(Ordering::SeqCst), 1);
        finish(&mut receiver, &mut run).await;
        worker.await.unwrap();
        assert_eq!(run.status, Status::Cancelled);
        assert_eq!(
            run.steps.iter().find(|s| s.id == "first").unwrap().status,
            Status::Cancelled
        );
        assert_eq!(
            run.steps.iter().find(|s| s.id == "second").unwrap().status,
            Status::NotExecuted
        );
        assert_eq!(cleaned.load(Ordering::SeqCst), cleanup_steps);
    }
}

#[test]
fn cancellation_preserves_preexisting_failures_and_cancelled_terminal_nodes() {
    let doc = document("https://example.test/");
    let mut run = Run::new(1, 1, &doc);
    let at = std::time::Instant::now();
    run.event(
        FlowEvent::StepStarted {
            step_id: "first".into(),
            name: "first".into(),
        },
        at,
    );
    run.event(
        FlowEvent::StepFinished {
            step_id: "first".into(),
            outcome: postman_flow::StepOutcome::Failed {
                message: "one or more response checks failed".into(),
            },
        },
        at,
    );
    run.event(
        FlowEvent::StepStarted {
            step_id: "second".into(),
            name: "second".into(),
        },
        at,
    );
    run.cancelling();
    run.event(
        FlowEvent::StepFinished {
            step_id: "second".into(),
            outcome: postman_flow::StepOutcome::Failed {
                message: "step failed".into(),
            },
        },
        at,
    );
    run.finish(Status::Cancelled);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert_eq!(run.results.nodes[0].status, Status::Failed);
    assert_eq!(run.steps[1].status, Status::Cancelled);
    assert_eq!(run.results.nodes[1].status, Status::Cancelled);
}
