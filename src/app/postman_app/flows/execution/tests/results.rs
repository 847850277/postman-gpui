use super::*;

use postman_flow::{
    kernel::{FlowEvent as K, LoopKind},
    multi::{ExecutionTraceBuilder, MultiEvent, TraceLimits, TraceOptions},
};
use serde_json::json;

fn observe(builder: &mut ExecutionTraceBuilder<'_>, event: K) {
    builder.observe(&Ok(MultiEvent::Kernel(event)), None);
}

fn inspected_document(url: &str) -> Snapshot {
    Snapshot::parse(&format!(
        r#"
schema_version: 2
flow:
  name: Detailed results
  steps:
    - id: fetch
      name: Fetch result
      kind: http
      method: GET
      url: '{url}'
      checks: [{{kind: status, equals: 200}}]
      exports:
        - {{name: data, path: $}}
  outputs:
    - name: result
      value: {{output: {{step: fetch, name: data}}}}
"#
    ))
    .unwrap()
}
async fn projected(document: &Snapshot, response: Result<HttpResponse, HttpError>) -> Run {
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(document),
        controlled(response, false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let mut run = Run::from_summary(7, 3, &document.summary().unwrap());
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    run
}
#[tokio::test]
async fn types_partial_evidence_failures_and_new_runs_are_truthful() {
    let doc = inspected_document("https://example.test");
    let payload = json!({"zero":0,"false":false,"null":null,"empty":"","array":[],"literal":"[REDACTED]","nested":{"ok":42}});
    let success = projected(
        &doc,
        Ok(HttpResponse::new(200, vec![], payload.to_string())),
    )
    .await;
    let result = &success.results;
    let value = result.nodes[0].values[0].value.value().unwrap();
    assert_eq!(value["zero"], json!(0));
    assert_eq!(value["false"], json!(false));
    assert_eq!(value["null"], json!(null));
    assert_eq!(value["empty"], json!(""));
    assert_eq!(value["literal"], json!("[REDACTED]"));
    let copied = result.outputs_json().unwrap();
    let secret = projected(
        &doc,
        Ok(HttpResponse::new(
            200,
            vec![],
            json!({"nested":{"token":"SYNTH-private"}}).to_string(),
        )),
    )
    .await;
    assert_eq!(secret.results.nodes[0].values[0].value.kind(), "redacted");
    assert!(!secret
        .results
        .outputs_json()
        .unwrap()
        .contains("SYNTH-private"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&copied).unwrap()["result"],
        *value
    );
    assert_eq!(result.nodes[0].checks.len(), 1);
    assert!(result.nodes[0].checks[0].detail.contains("Actual 200"));
    for response in [
        Ok(HttpResponse::new(503, vec![], "secret".into())),
        Err(HttpError::Timeout { timeout_ms: 10 }),
        Err(HttpError::network("secret-SYNTH")),
        Ok(HttpResponse::new(200, vec![], "not json".into())),
    ] {
        let failed = projected(&doc, response).await;
        assert_eq!(failed.status, Status::Failed);
        assert!(failed.results.outputs_json().is_none());
        assert!(failed.results.outputs.is_empty());
        assert!(!failed.results.nodes[0].summary().contains("SYNTH"));
    }
    let next = Run::from_summary(8, 4, &doc.summary().unwrap());
    assert!(next.results.outputs.is_empty());
    assert!(next.results.nodes[0].values.is_empty());
    assert_eq!(next.results.nodes[0].status, Status::NotExecuted);
}

#[tokio::test]
async fn non_2xx_success_is_decided_by_explicit_checks_and_explained_in_steps() {
    for status in [200, 400, 404, 503] {
        for expected in [None, Some(200), Some(status)] {
            let source = inspected_document("https://example.test").yaml().unwrap();
            let checks = expected.map_or_else(
                || "[]".to_owned(),
                |n| format!("[{{kind: status, equals: {n}}}]"),
            );
            let doc =
                Snapshot::parse(&source.replace("[{kind: status, equals: 200}]", &checks)).unwrap();
            let run = projected(&doc, Ok(HttpResponse::new(status, vec![], "{}".into()))).await;
            let succeeds = expected.is_none_or(|code| code == status);
            let outcome = if succeeds {
                Status::Succeeded
            } else {
                Status::Failed
            };
            assert_eq!(run.status, outcome);
            let step = &run.results.nodes[0];
            assert_eq!(step.status, outcome);
            assert_eq!(step.check_count, usize::from(expected.is_some()));
            assert_eq!(step.response.unwrap().0, status);
            assert_eq!(
                step.summary().contains("No response checks configured"),
                status >= 300 && expected.is_none()
            );
            assert_eq!(run.results.outputs_json().is_some(), succeeds);
        }
    }
}
fn nested() -> Snapshot {
    Snapshot::parse(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/postman-flow/tests/fixtures/inspection-nested.http.yml"
    )))
    .unwrap()
}
#[tokio::test]
async fn scoped_nested_invocations_and_continue_keep_failed_iterations() {
    let doc = nested();
    let run = projected(&doc, Ok(HttpResponse::new(503, vec![], "{}".into()))).await;
    assert_eq!(run.status, Status::CompletedWithErrors);
    assert_eq!(run.results.failure_count, Some(4));
    assert_eq!(run.steps[0].status, Status::Succeeded);
    let nodes = &run.results.nodes;
    let requests: Vec<_> = nodes.iter().filter(|n| n.step == "fetch").collect();
    assert_eq!(requests.len(), 4);
    for (request, (outer, inner)) in requests.iter().zip([(1, 1), (1, 2), (3, 1), (3, 2)]) {
        assert_eq!(
            request.path,
            format!("outer / Iteration {outer} / inner / Iteration {inner} / fetch")
        );
        assert_eq!(request.status, Status::Failed);
        assert_eq!(request.response.unwrap().0, 503);
        assert!(request.elapsed.is_some());
        assert!(request.http.iter().all(Option::is_some));
        assert!(request
            .events
            .iter()
            .any(|event| event.name == "flow.failure"));
    }
    let inner: Vec<_> = nodes
        .iter()
        .filter(|n| n.step == "inner" && n.iteration.is_none())
        .collect();
    assert_eq!(inner.len(), 3);
    assert_eq!(inner[1].status, Status::Skipped);
    assert!(inner[1]
        .events
        .iter()
        .any(|event| event.detail.contains("flow.decision.result=false")));
    for node in [inner[0], inner[2]] {
        assert_eq!(node.status, Status::Succeeded);
        assert_eq!(node.detail, "Completed");
    }
    assert_ne!(inner[0].parent, inner[2].parent);
    let failures: Vec<_> = nodes
        .iter()
        .filter(|n| n.step == "inner" && n.iteration.is_some())
        .collect();
    assert_eq!(failures.len(), 4);
    assert!(failures.iter().all(|n| n.status == Status::Failed));
    assert_eq!(failures[0].name, "Iteration 1");
    assert_eq!(failures[1].name, "Iteration 2");
    assert!(nodes
        .iter()
        .filter(|n| n.step == "fetch")
        .all(|n| n.checks.len() == 1 && !n.checks[0].success));
    assert_eq!(
        run.results.outputs_json().unwrap(),
        "{\n  \"batches\": [\n    [],\n    []\n  ]\n}"
    );
}
#[tokio::test]
async fn loops_show_zero_limit_conditions_and_bounded_retention() {
    let doc = Snapshot::parse(
        &nested()
            .yaml()
            .unwrap()
            .replace("[true, false, true]", "[]"),
    )
    .unwrap();
    let run = projected(&doc, Ok(HttpResponse::new(200, vec![], "{}".into()))).await;
    assert_eq!(run.results.nodes.len(), 1);
    assert_eq!(run.results.nodes[0].executed, Some(0));
    assert_eq!(run.results.nodes[0].detail, "Completed");
    let poll = polling(1);
    let run = projected(&poll, Ok(HttpResponse::new(200, vec![], "{}".into()))).await;
    assert_eq!(run.results.nodes[0].executed, Some(2));
    assert_eq!(run.results.nodes[0].detail, "MaxIterations");
    assert_eq!(run.results.nodes[0].interval, Some(1));
    assert!(run.results.nodes[0].wait > Duration::ZERO);
    let mut projection = super::super::results::Results::from_summary(&poll.summary().unwrap());
    let plan = plan(&poll);
    let mut builder = ExecutionTraceBuilder::new(
        &plan,
        TraceOptions {
            limits: TraceLimits {
                max_spans: 6000,
                max_bytes: 8 * 1024 * 1024,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    observe(
        &mut builder,
        K::StepStarted {
            step_id: "poll".into(),
        },
    );
    observe(
        &mut builder,
        K::LoopStarted {
            step_id: "poll".into(),
            kind: LoopKind::RepeatUntil,
            limit: 5000,
        },
    );
    for index in 0..5000 {
        observe(
            &mut builder,
            K::IterationStarted {
                step_id: "poll".into(),
                index,
            },
        );
        observe(
            &mut builder,
            K::IterationFinished {
                step_id: "poll".into(),
                index,
                failures: vec![],
            },
        );
    }
    observe(
        &mut builder,
        K::LoopFinished {
            step_id: "poll".into(),
            total_executed: 5000,
            reason: LoopFinishReason::Completed,
        },
    );
    projection.project(&builder.finish());
    assert_eq!(projection.nodes.len(), super::super::results::MAX_ROWS);
    assert_eq!(projection.total_rows, 10001);
    assert_eq!(projection.nodes[0].executed, Some(5000));
}

#[gpui_kit::test]
fn native_steps_values_outputs_keyboard_copy_and_rerun(cx: &mut TestAppContext) {
    let mut server = mockito::Server::new();
    let payload = json!({"data":{"zero":0,"flag":false,"empty":"","nested":{"safe":[null,1]},"literal":"[REDACTED]"},"password":"native-SYNTH"});
    let mock = server
        .mock("GET", "/result")
        .with_status(200)
        .with_body(payload.to_string())
        .expect(2)
        .create();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    let id = install(
        &flows,
        Snapshot::parse(
            &inspected_document(&format!("{}/result", server.url()))
                .yaml()
                .unwrap()
                .replace("path: $}", "path: $.data}"),
        )
        .unwrap(),
        cx,
    );
    click(cx, "flow-run");
    settle(cx);
    assert_eq!(status(&flows, id, cx), Some(Status::Succeeded));
    click(cx, "console-tab-steps");
    settle(cx);
    click(cx, "console-maximize");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx); // request
    click(cx, "result-row-1");
    settle(cx); // extraction (after check)
    press(cx, "secondary-a");
    press(cx, "secondary-c");
    let editor_copy = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(!editor_copy.contains("native-SYNTH"));
    assert!(serde_json::from_str::<serde_json::Value>(&editor_copy).is_ok());
    click(cx, "result-copy-value");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(!copied.contains("native-SYNTH"));
    let value: serde_json::Value = serde_json::from_str(&copied).unwrap();
    assert_eq!(value["zero"], json!(0));
    assert_eq!(value["flag"], json!(false));
    press(cx, "escape");
    settle(cx);
    click(cx, "console-tab-outputs");
    settle(cx);
    click(cx, "console-copy");
    let all = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&all).unwrap()["result"],
        value
    );
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-copy-value");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        copied
    );
    click(cx, "console-tab-steps");
    settle(cx); // restores request scope
    click(cx, "result-back");
    settle(cx); // root
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-row-0"); // select the check before keyboard navigation
    press(cx, "down");
    press(cx, "enter");
    settle(cx);
    click(cx, "result-copy-value");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        copied
    );
    click(cx, "flow-run");
    settle(cx);
    click(cx, "console-tab-steps");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx); // selection reset to root on rerun
    mock.assert();
}

#[gpui_kit::test]
fn native_nested_iterations_expose_failures_with_distinct_paths(cx: &mut TestAppContext) {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("GET", "/")
        .with_status(503)
        .with_body("{}")
        .expect(4)
        .create();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    let source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/postman-flow/tests/fixtures/inspection-nested.http.yml"
    ))
    .replace("https://example.test", &server.url());
    let id = install(&flows, Snapshot::parse(&source).unwrap(), cx);
    click(cx, "flow-run");
    settle(cx);
    assert_eq!(status(&flows, id, cx), Some(Status::CompletedWithErrors));
    click(cx, "console-maximize");
    click(cx, "console-tab-steps");
    settle(cx);
    // outer -> iteration 1 -> inner -> iteration 1 -> failed request -> actual failed check.
    for _ in 0..5 {
        click(cx, "result-row-0");
        settle(cx);
    }
    cx.update(|w, _| {
        let row = w.find("result-row-0");
        let label = row.label().unwrap();
        assert!(
            label.contains("Failed") && label.contains("Actual 503"),
            "{label}"
        );
    });
    for _ in 0..4 {
        press(cx, "escape");
        settle(cx);
    }
    click(cx, "result-row-2");
    settle(cx); // outer iteration 3, separate invocation
    click(cx, "result-row-0");
    settle(cx); // inner
    flows.read_with(cx, |v, _| {
        let nodes = &v.execution.runs[&id].results.nodes;
        assert!(nodes
            .iter()
            .any(|n| n.path == "outer / Iteration 3 / inner / Iteration 2 / fetch"));
    });
    mock.assert();
}

#[tokio::test]
async fn value_and_output_retention_are_bounded_and_copy_is_disabled_when_incomplete() {
    let doc = inspected_document("https://example.test");
    let source = projected(
        &doc,
        Ok(HttpResponse::new(
            200,
            vec![],
            json!({"large":"x".repeat(16000)}).to_string(),
        )),
    )
    .await;
    let value = source.results.nodes[0].values[0].value.clone();
    let mut results = super::super::results::Results::from_summary(&doc.summary().unwrap());
    let plan = plan(&doc);
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    observe(
        &mut builder,
        K::StepStarted {
            step_id: "fetch".into(),
        },
    );
    let trace = builder.finish();
    results.project(&trace);
    for index in 0..1000 {
        results.event(
            &RunEvent::OutputExported {
                name: format!("value{index}"),
                value: value.clone(),
            },
            Some(&Invocation {
                path: vec![],
                step_id: "fetch".into(),
                span_id: Some(trace.spans[1].span_id),
            }),
        );
    }
    assert_eq!(results.nodes[0].value_count, 1000);
    assert!(results.nodes[0].values.len() <= 128);
    assert!(
        results.nodes[0]
            .values
            .iter()
            .map(|v| v.value.byte_len())
            .sum::<usize>()
            <= 2 * 1024 * 1024
    );
    let huge = projected(
        &doc,
        Ok(HttpResponse::new(
            200,
            vec![],
            json!({"large":"x".repeat(20000)}).to_string(),
        )),
    )
    .await;
    assert!(huge.results.nodes[0].values[0].value.is_truncated());
    assert!(!huge.results.can_copy_outputs());
}

#[tokio::test]
async fn http_retention_does_not_consume_extraction_budget() {
    let mut doc = inspected_document("https://example.test").flow().clone();
    let mut template = doc.steps[0].clone();
    template.exports = vec![postman_flow::ResponseExport::json("small", "$.small")];
    doc.steps = (0..400)
        .map(|ix| {
            let mut step = template.clone();
            step.id = format!("request-{ix}");
            step
        })
        .collect();
    let doc = Snapshot::HttpV2(doc);
    let run = projected(
        &doc,
        Ok(HttpResponse::new(
            200,
            vec![],
            json!({"large":"x".repeat(6000), "small":true}).to_string(),
        )),
    )
    .await;
    assert_eq!(run.status, Status::Succeeded);
    assert!(run.results.nodes.last().unwrap().http_omitted);
    assert!(run.results.nodes.iter().all(|node| node.values.len() == 1));
    let retained: usize = run
        .results
        .nodes
        .iter()
        .flat_map(|node| node.http.iter().flatten())
        .map(|v| v.value.retained_byte_len())
        .sum();
    assert!(retained <= 2 * 1024 * 1024);
}

#[test]
fn final_trace_alone_projects_nested_rows_durations_and_domain_events() {
    use postman_flow::{
        kernel::{self, RunOutcome},
        multi::trace::{Attribute as A, SpanEvent},
    };
    let doc = polling(5);
    let plan = plan(&doc);
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    let failure = kernel::IterationFailure {
        origin: kernel::FailureOrigin::Step,
        failed_step: "fetch".into(),
        iteration: vec![kernel::IterationLocation {
            step_id: "poll".into(),
            index: 0,
        }],
        code: "HttpCheck".into(),
        message: "raw-CANARY".into(),
    };
    for event in [
        K::StepStarted {
            step_id: "poll".into(),
        },
        K::LoopStarted {
            step_id: "poll".into(),
            kind: LoopKind::RepeatUntil,
            limit: 2,
        },
        K::IterationStarted {
            step_id: "poll".into(),
            index: 0,
        },
        K::StepStarted {
            step_id: "fetch".into(),
        },
        K::StepFailed {
            failure: failure.clone(),
        },
        K::StepFinished {
            step_id: "fetch".into(),
            success: false,
        },
        K::IterationFinished {
            step_id: "poll".into(),
            index: 0,
            failures: vec![failure.clone()],
        },
        K::LoopFinished {
            step_id: "poll".into(),
            total_executed: 1,
            reason: LoopFinishReason::StepFailed,
        },
        K::StepFinished {
            step_id: "poll".into(),
            success: false,
        },
        K::FlowFinished {
            report: kernel::RunReport {
                outcome: RunOutcome::Failed,
                outputs: Default::default(),
                failures: vec![failure],
                elapsed_ms: 90,
            },
        },
    ] {
        observe(&mut builder, event);
    }
    let mut trace = builder.finish();
    trace.spans[1].duration_ms = Some(80);
    trace.spans[1].events.extend([
        SpanEvent {
            name: "flow.decision",
            offset_ms: Some(42),
            attributes: vec![
                A::DecisionRole("until"),
                A::DecisionOperator("eq"),
                A::DecisionResult("false"),
            ],
        },
        SpanEvent {
            name: "flow.loop.wait",
            offset_ms: Some(43),
            attributes: vec![A::Iteration(0), A::IntervalMs(5), A::WaitMs(7)],
        },
    ]);
    trace.spans[2].duration_ms = Some(41);
    trace.spans[3].duration_ms = Some(39);
    trace.spans[3]
        .attributes
        .extend([A::HttpStatus(503), A::HttpElapsedMs(37)]);
    trace.spans[3].events.extend([
        SpanEvent {
            name: "flow.http.check",
            offset_ms: None,
            attributes: vec![A::CheckIndex(0), A::CheckSuccess(false)],
        },
        SpanEvent {
            name: "flow.sql.assertion",
            offset_ms: None,
            attributes: vec![A::ErrorCategory("sql_assertion")],
        },
    ]);
    trace.spans[0].events.push(SpanEvent {
        name: "flow.sql.transaction.rollback",
        offset_ms: None,
        attributes: vec![],
    });
    assert!(!serde_json::to_string(&trace).unwrap().contains("CANARY"));
    let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
    run.apply(Message::Finished(Box::new(trace)));
    assert_eq!(run.elapsed, Duration::from_millis(90));
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.steps[0].status, Status::Failed);
    assert_eq!(run.results.failure_count, Some(1));
    assert_eq!(run.results.events[0].name, "flow.sql.transaction.rollback");
    let nodes = &run.results.nodes;
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0].elapsed, Some(Duration::from_millis(80)));
    assert_eq!(nodes[0].wait, Duration::from_millis(7));
    assert_eq!(nodes[0].events[0].offset, "+42 ms");
    assert!(nodes[0].events[0]
        .detail
        .contains("flow.decision.role=until"));
    assert_eq!(nodes[1].elapsed, Some(Duration::from_millis(41)));
    assert_eq!(nodes[2].path, "poll / Iteration 1 / fetch");
    assert_eq!(nodes[2].elapsed, Some(Duration::from_millis(39)));
    assert_eq!(nodes[2].response, Some((503, 37)));
    assert!(!nodes[2].checks[0].success);
    assert_eq!(nodes[2].events[0].name, "flow.failure");
    assert!(nodes[2].events[0]
        .detail
        .contains("flow.error.category=http_check"));
    assert_eq!(nodes[2].events[2].name, "flow.sql.assertion");
    assert_eq!(
        nodes[2].events[2].detail,
        "flow.error.category=sql_assertion"
    );
}

#[test]
fn extension_attributes_keep_their_serialized_names_and_scalar_types() {
    use postman_flow::multi::trace::Attribute as A;
    let detail = super::super::results::attributes(&[
        A::AssertionIndex(2),
        A::AssertionProjection("scalar"),
        A::AssertionPredicate("eq"),
        A::AssertionOutcome("failed"),
        A::SqlTransactionRequested("rollback"),
    ]);
    assert_eq!(detail, "flow.assertion.index=2 · flow.assertion.projection=scalar · flow.assertion.predicate=eq · flow.assertion.outcome=failed · flow.sql.transaction.requested=rollback");
}

#[tokio::test]
async fn early_condition_failure_owns_its_diagnostic_and_no_http_inspection() {
    let doc = Snapshot::parse(&nested().yaml().unwrap().replacen(
        "kind: for_each",
        "kind: for_each\n      when: {gt: [{literal: {}}, {literal: 1}]}",
        1,
    ))
    .unwrap();
    let run = projected(&doc, Ok(HttpResponse::new(200, vec![], "{}".into()))).await;
    assert_eq!(run.status, Status::Failed);
    assert_eq!(run.results.nodes.len(), 1);
    let node = &run.results.nodes[0];
    assert_eq!(node.status, Status::Failed);
    assert_eq!(node.reason, Some(LoopFinishReason::StepFailed));
    assert_eq!(node.detail, "ConditionFailed");
    assert!(node.elapsed.is_some());
    assert!(node.events.iter().any(|event| event.name == "flow.failure"));
    assert!(node.http.iter().all(Option::is_none));
}

#[tokio::test]
async fn failed_checks_keep_local_reveal_out_of_the_shared_trace() {
    let doc = inspected_document("https://example.test");
    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(
                503,
                vec![],
                r#"{"password":"private-CANARY"}"#.into(),
            )),
            false,
        ),
        MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let mut checked_trace = false;
    while let Some(message) = receiver.recv().await {
        if let Message::Finished(trace) = &message {
            let shared = serde_json::to_string(trace).unwrap();
            assert!(!shared.contains("CANARY"));
            assert!(!shared.contains("original_json"));
            assert!(!shared.contains("example.test"));
            checked_trace = true;
        }
        run.apply(message);
    }
    worker.await.unwrap();
    assert!(checked_trace);
    let request = &run.results.nodes[0];
    assert_eq!(request.status, Status::Failed);
    assert!(!request.checks[0].success);
    assert!(request.http[0].is_some());
    let response = &request.http[1].as_ref().unwrap().value;
    assert!(response.original_json().unwrap().contains("private-CANARY"));
    assert!(!response.json().unwrap().contains("CANARY"));
}

#[tokio::test]
async fn step_after_an_oversized_loop_keeps_its_terminal_status() {
    let source = json!({"schema_version":2,"flow":{"name":"long loop","steps":[
        {"id":"loop","kind":"for_each","as":"item","max_iterations":1100,
         "items":{"literal":vec![1;1100]},"steps":[{"id":"state","kind":"iteration_outcome"}]},
        {"id":"last","kind":"iteration_outcome"}
    ]}});
    let doc = Snapshot::parse(&source.to_string()).unwrap();
    let run = projected(&doc, Ok(HttpResponse::new(200, vec![], "{}".into()))).await;
    assert!(run.results.omitted);
    assert!(run.results.nodes.len() <= super::super::results::MAX_ROWS);
    assert_eq!(run.steps[1].status, Status::Succeeded);
    assert_eq!(run.results.nodes[0].executed, Some(1100));
    assert_eq!(run.results.total_rows, 2202);
    assert_eq!(run.results.nodes[1].status, Status::Succeeded);
}

#[gpui_kit::test]
fn skipped_step_exposes_decision_in_the_native_inspector(cx: &mut TestAppContext) {
    let doc = Snapshot::parse(
        r#"
schema_version: 2
flow:
  name: Decisions
  steps:
    - id: skipped
      kind: http
      when: {eq: [{literal: 1}, {literal: 2}]}
      method: GET
      url: 'https://example.test'
"#,
    )
    .unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    let id = install(&flows, doc, cx);
    click(cx, "flow-run");
    settle(cx);
    assert_eq!(status(&flows, id, cx), Some(Status::Succeeded));
    click(cx, "console-tab-steps");
    click(cx, "console-maximize");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx);
    cx.update(|w, _| {
        let row = w.find("result-row-0");
        let label = row.label().unwrap();
        for field in [
            "flow.decision.role=when",
            "flow.decision.operator=eq",
            "flow.decision.result=false",
        ] {
            assert!(label.contains(field), "{label}");
        }
    });
}

fn late_bearer() -> Snapshot {
    Snapshot::parse(
        r#"
schema_version: 2
flow:
  name: Late credential
  steps:
    - id: issue_CANARY
      kind: http
      method: GET
      url: 'https://example.test/CRED-CANARY'
      exports: [{name: ticket_CANARY, path: '$.id'}]
    - id: use_ticket
      kind: http
      method: GET
      url: 'https://example.test'
      headers:
        - name: {literal: Authorization}
          value: {concat: [{literal: 'Bearer '}, {output: {step: issue_CANARY, name: ticket_CANARY}}]}
        - {name: Cookie, value: 'a=503; b=314159'}
      exports: [{name: echo_CANARY, path: '$.id'}]
  outputs: [{name: alias_CANARY, value: {output: {step: issue_CANARY, name: ticket_CANARY}}}]
"#,
    )
    .unwrap()
}

#[tokio::test]
async fn later_bearer_credentials_are_removed_from_retained_inspections_and_copies() {
    let doc = late_bearer();
    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(4);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(
                200,
                vec![],
                r#"{"id":"CANARY","keep":"public"}"#.into(),
            )),
            false,
        ),
        MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let mut initially_public = false;
    while let Some(message) = receiver.recv().await {
        if let Message::Finished(trace) = &message {
            assert!(!serde_json::to_string(trace).unwrap().contains("CANARY"));
        }
        if let Message::Event(RunEvent::OutputExported { name, value }, Some(at)) = &message {
            if at.step_id == "issue_CANARY" {
                initially_public =
                    name == "ticket_CANARY" && value.json().unwrap().contains("CANARY");
            } else {
                assert_eq!(name, "[REDACTED]");
            }
        }
        if let Message::Outputs(values, _) = &message {
            assert_eq!(values[0].name, "[REDACTED]");
        }
        run.apply(message);
    }
    worker.await.unwrap();
    assert!(initially_public);
    assert_eq!(run.status, Status::Succeeded);
    let row = &run.results.nodes[0];
    for entry in [
        row.http[0].as_ref().unwrap(),
        row.http[1].as_ref().unwrap(),
        &row.values[0],
    ] {
        assert!(entry.value.original_json().unwrap().contains("CANARY"));
        assert!(!entry.value.json().unwrap().contains("CANARY"));
        assert!(!format!("{:?}", entry.value).contains("CANARY"));
        assert!(!entry.value.redacted_paths().is_empty());
    }
    assert!(row.http[1]
        .as_ref()
        .unwrap()
        .value
        .json()
        .unwrap()
        .contains("public"));
    assert_eq!(row.step, "issue_CANARY");
    assert_eq!(row.owner, "issue_CANARY");
    assert_eq!(row.name, "[REDACTED]");
    assert!(!row.path.contains("CANARY"));
    assert_eq!(row.values[0].name, "[REDACTED]");
    assert_eq!(run.results.nodes[1].values[0].name, "[REDACTED]");
    let copy = run.results.outputs_json().unwrap();
    assert!(!copy.contains("CANARY"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&copy).unwrap(),
        json!({"[REDACTED]":"[REDACTED]"})
    );
}

#[tokio::test]
async fn missing_live_snapshots_keep_http_inspection_and_diagnostics_on_the_retained_span() {
    let source = json!({"schema_version":2,"flow":{"name":"many updates","steps":[
        {"id":"loop","kind":"for_each","as":"item","max_iterations":900,
         "items":{"literal":vec![1;900]},"steps":[{"id":"state","kind":"iteration_outcome"}]},
        {"id":"again","kind":"for_each","as":"value","max_iterations":2,"on_error":"continue",
         "items":{"literal":[1,2]},"steps":[
             {"id":"nested","kind":"http","method":"GET","url":"https://example.test",
              "checks":[{"kind":"status","equals":200}]}]},
        {"id":"last","kind":"http","method":"GET","url":"https://example.test",
         "headers":[{"name":"Authorization","value":"Bearer response"}],
         "checks":[{"kind":"status","equals":200}]}
    ]}});
    let doc = Snapshot::parse(&source.to_string()).unwrap();
    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(
                503,
                vec![],
                r#"{"password":"LOCAL-CANARY"}"#.into(),
            )),
            false,
        ),
        MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let mut missing = false;
    while let Some(message) = receiver.recv().await {
        if let Message::Event(RunEvent::Request(_), Some(Invocation { span_id: None, .. })) =
            &message
        {
            missing = true;
        }
        if let Message::Finished(trace) = &message {
            assert!(trace.summary.omitted.updates > 0);
            assert_eq!(trace.summary.omitted.spans, 0);
            assert!(!serde_json::to_string(trace)
                .unwrap()
                .contains("LOCAL-CANARY"));
        }
        run.apply(message);
    }
    worker.await.unwrap();
    assert!(missing);
    assert_eq!(run.results.roots.len(), 3);
    let nested: Vec<_> = run
        .results
        .nodes
        .iter()
        .filter(|n| n.step == "nested")
        .collect();
    assert_eq!(nested.len(), 2);
    for (index, node) in nested.iter().enumerate() {
        assert_eq!(
            node.path,
            format!("again / Iteration {} / nested", index + 1)
        );
        assert!(node.http.iter().all(Option::is_some));
        assert_eq!(node.detail, "HttpCheck");
        assert_eq!(node.check_count, 1);
        // The later Bearer credential occurs in the earlier check's message.
        let error = &node.values[0].value;
        assert!(error
            .original_json()
            .unwrap()
            .contains("HTTP response check failed"));
        assert!(!error.json().unwrap().contains("response"));
    }
    let node = &run.results.nodes[2];
    assert_eq!(node.step, "last");
    assert_eq!(node.status, Status::Failed);
    assert_eq!(node.detail, "HttpCheck");
    assert!(node.elapsed.is_some());
    assert_eq!(node.check_count, 1);
    assert!(!node.checks[0].success);
    assert!(!node.checks[0].detail.is_empty());
    assert_eq!(node.values[0].name, "Error");
    assert!(node.http[0].is_some());
    let response = &node.http[1].as_ref().unwrap().value;
    assert!(response.original_json().unwrap().contains("LOCAL-CANARY"));
    assert!(!response.json().unwrap().contains("LOCAL-CANARY"));
}

#[tokio::test]
async fn replayed_invalid_items_stays_on_the_first_inner_invocation() {
    let source = json!({"schema_version":2,"flow":{"name":"replay","steps":[{
        "id":"outer","kind":"for_each","items":{"literal":[42,[1]]},"as":"batch",
        "max_iterations":2,"on_error":"continue","steps":[{
            "id":"inner","kind":"for_each","items":{"input":"batch"},"as":"entry",
            "max_iterations":2,"steps":[{"id":"bad","kind":"iteration_outcome",
                "when":{"gt":[{"literal":{}},{"literal":1}]}}]
        }]
    }]}});
    let doc = Snapshot::parse(&source.to_string()).unwrap();
    let run = projected(&doc, Ok(HttpResponse::new(200, vec![], String::new()))).await;
    assert_eq!(run.status, Status::CompletedWithErrors);
    assert_eq!(run.results.failure_count, Some(2));
    assert_eq!(run.results.roots.len(), 1);
    let inner: Vec<_> = run
        .results
        .nodes
        .iter()
        .filter(|n| n.step == "inner" && n.iteration.is_none())
        .collect();
    assert_eq!(inner.len(), 2);
    assert_eq!(inner[0].detail, "InvalidItems");
    assert_eq!(inner[0].values.len(), 1);
    assert_eq!(inner[1].status, Status::Failed);
    assert!(inner[1].values.is_empty());
    assert_ne!(inner[1].detail, "InvalidItems");
    let child = run.results.nodes.iter().find(|n| n.step == "bad").unwrap();
    assert_eq!(child.detail, "ConditionFailed");
    assert_eq!(child.values.len(), 1);
}

#[test]
fn canvas_status_survives_the_row_cap_for_both_omitted_and_retained_spans() {
    use super::super::results::MAX_ROWS;
    use postman_flow::multi::trace::Attribute;
    let doc = inspected_document("https://example.test");
    let mut summary = doc.summary().unwrap();
    let template = summary.steps[0].clone();
    summary.steps = (0..MAX_ROWS + 2)
        .map(|index| {
            let mut step = template.clone();
            step.id = format!("step{index:04}");
            step
        })
        .collect();
    summary.step_count = summary.steps.len();
    let mut run = Run::from_summary(7, 3, &summary);
    assert_eq!(run.results.nodes.len(), MAX_ROWS);
    for status in [Status::Running, Status::Failed] {
        run.event(
            RunEvent::Lifecycle(Lifecycle::Step(status), None),
            Some(Invocation {
                path: vec![],
                step_id: summary.steps[MAX_ROWS].id.clone(),
                span_id: None,
            }),
        );
        assert_eq!(run.steps[MAX_ROWS].status, status);
    }
    let plan = plan(&doc);
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    observe(
        &mut builder,
        K::StepSkipped {
            step_id: "fetch".into(),
        },
    );
    let mut trace = builder.finish();
    trace.spans[1].attributes = vec![Attribute::StepId(MAX_ROWS + 1)];
    run.apply(Message::Finished(Box::new(trace)));
    assert_eq!(run.steps[MAX_ROWS].status, Status::Failed);
    assert_eq!(run.steps[MAX_ROWS + 1].status, Status::Skipped);
}

#[tokio::test]
async fn live_failure_count_is_deferred_until_the_trace_summary_arrives() {
    let doc = inspected_document("https://example.test");
    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(4);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(Ok(HttpResponse::new(503, vec![], "{}".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let mut live_failure = false;
    while let Some(message) = receiver.recv().await {
        run.apply(message);
        if run.status.active() && run.results.nodes[0].status == Status::Failed {
            live_failure = true;
            assert_eq!(run.results.failure_count, None);
        }
    }
    worker.await.unwrap();
    assert!(live_failure);
    assert_eq!(run.results.failure_count, Some(1));
}

#[tokio::test]
async fn nested_rows_survive_selectively_missing_iteration_updates() {
    use futures::StreamExt;
    let doc = nested();
    let plan = plan(&doc);
    // Measure the prefix, then leave room for just the child and terminal
    // update. The iteration is larger because it also has a binding decision.
    let mut prefix = ExecutionTraceBuilder::new(&plan, Default::default());
    let mut stream = postman_flow::multi::execute_document(
        plan.clone(),
        controlled(Ok(HttpResponse::new(503, vec![], "{}".into())), false),
        Default::default(),
    )
    .unwrap();
    assert!(prefix.attach(&stream));
    while let Some(event) = stream.next().await {
        if matches!(&event, Ok(MultiEvent::Kernel(K::IterationStarted{step_id,..})) if step_id=="inner")
        {
            break;
        }
        prefix.observe(&event, Some(&stream));
    }
    let mut child = ExecutionTraceBuilder::new(&plan, Default::default());
    observe(
        &mut child,
        K::StepStarted {
            step_id: "fetch".into(),
        },
    );
    let mut options = TraceOptions::default();
    options.limits.max_update_bytes =
        prefix.finish().update_bytes + child.finish().update_bytes + TraceLimits::MIN_BYTES;

    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(super::super::multi::drive(
        plan,
        controlled(
            Ok(HttpResponse::new(
                503,
                vec![],
                r#"{"value":"inspect"}"#.into(),
            )),
            false,
        ),
        MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        },
        Default::default(),
        options,
        cancelled,
        sender,
    ));
    let mut missing_iteration = false;
    let mut children = 0;
    while let Some(message) = receiver.recv().await {
        match &message {
            Message::Event(
                RunEvent::Lifecycle(Lifecycle::Iteration(_, Status::Running), snapshot),
                Some(at),
            ) if at.step_id == "inner" => {
                missing_iteration = snapshot.is_none();
            }
            Message::Event(
                RunEvent::Lifecycle(Lifecycle::Step(Status::Running), Some(span)),
                Some(at),
            ) if at.step_id == "fetch" => {
                assert!(missing_iteration);
                assert!(span.parent_span_id.is_some());
                assert_eq!(at.path.len(), 2);
                children += 1;
            }
            _ => {}
        }
        run.apply(message);
    }
    worker.await.unwrap();
    assert_eq!(children, 1);
    let rows: Vec<_> = run
        .results
        .nodes
        .iter()
        .filter(|n| n.step == "fetch")
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(run.results.roots.len(), 1);
    for row in rows {
        assert!(row.http[0].is_some());
        assert!(row.http[1]
            .as_ref()
            .unwrap()
            .value
            .original_json()
            .unwrap()
            .contains("inspect"));
        assert_eq!(row.detail, "HttpCheck");
        assert_eq!(row.values[0].name, "Error");
        assert_eq!(row.check_count, 1);
    }
}

#[tokio::test]
async fn omitted_loop_spans_keep_parent_exports_waits_and_finish_metadata() {
    let source = json!({"schema_version":2,"flow":{"name":"beyond spans","steps":[
        {"id":"many","kind":"for_each","as":"item","max_iterations":1100,
         "items":{"literal":vec![1;1100]},"steps":[{"id":"state","kind":"iteration_outcome"}]},
        {"id":"collect","kind":"for_each","as":"entry","max_iterations":2,
         "items":{"literal":[1,2]},"steps":[
             {"id":"fetch","kind":"http","method":"GET","url":"https://example.test",
              "exports":[{"name":"v","path":"$.value"}]}],
         "exports":[{"name":"values","collect":{"step":"fetch","name":"v"}}]},
        {"id":"poll","kind":"repeat_until","max_iterations":2,"interval_ms":1,"timeout_ms":5000,
         "until":{"eq":[{"literal":1},{"literal":2}]},"steps":[{"id":"again","kind":"iteration_outcome"}]}
    ]}});
    let doc = Snapshot::parse(&source.to_string()).unwrap();
    let mut run = Run::from_summary(1, 1, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(200, vec![], r#"{"value":9}"#.into())),
            false,
        ),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let mut waiting = false;
    let mut resumed = false;
    while let Some(message) = receiver.recv().await {
        let resume = matches!(&message, Message::Event(
            RunEvent::Lifecycle(Lifecycle::Iteration(1, Status::Running), None), Some(at)
        ) if at.step_id == "poll");
        if let Message::Finished(trace) = &message {
            assert!(trace.summary.omitted.spans > 0);
        }
        run.apply(message);
        if resume {
            assert!(waiting);
            assert_eq!(run.steps[2].status, Status::Running);
            resumed = true;
        }
        waiting |= run.steps[2].status == Status::Waiting;
    }
    worker.await.unwrap();
    assert!(resumed);
    let parent = &run.results.nodes[1];
    assert_eq!(parent.executed, Some(2));
    assert_eq!(parent.reason, Some(LoopFinishReason::Completed));
    assert_eq!(parent.values[0].name, "values");
    assert_eq!(parent.values[0].value.value(), Some(&json!([9, 9])));
    let poll = &run.results.nodes[2];
    assert_eq!(poll.interval, Some(1));
    assert_eq!(poll.executed, Some(2));
    assert_eq!(poll.reason, Some(LoopFinishReason::MaxIterations));
    assert!(poll.summary().contains("Engine wait unavailable"));
}

#[tokio::test]
async fn a_saturated_loop_labels_the_partial_engine_wait() {
    let poll = polling(1);
    let doc = Snapshot::parse(
        &poll
            .yaml()
            .unwrap()
            .replace("max_iterations: 2", "max_iterations: 70"),
    )
    .unwrap();
    let run = projected(&doc, Ok(HttpResponse::new(200, vec![], "{}".into()))).await;
    let row = &run.results.nodes[0];
    assert_eq!(row.executed, Some(70));
    assert!(
        row.summary().contains("Engine wait (partial)"),
        "{}",
        row.summary()
    );
}

#[gpui_kit::test]
fn in_flight_credentials_refresh_open_response_copy_extraction_and_logs(cx: &mut TestAppContext) {
    struct HoldSecond(Arc<AtomicUsize>);
    impl HttpTransport for HoldSecond {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(
                    HttpResponse::new(503, vec![], r#"{"id":"CANARY","keep":"visible"}"#.into())
                        .with_elapsed_ms(314159),
                )
            } else {
                std::future::pending().await
            }
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |app, _| app.flows.clone());
    click(cx, "nav-flows");
    let doc = late_bearer();
    let plan = plan(&doc);
    let run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let flow = install(&flows, doc, cx);
    cx.update(|w, cx| {
        flows.update(cx, |v, cx| {
            v.execution.runs.insert(flow, run.clone());
            v.console.update(cx, |c, cx| c.begin_run(flow, run, w, cx));
        })
    });
    let (sender, mut receiver) = mpsc::channel(1);
    let (cancel, cancelled) = oneshot::channel();
    let count = Arc::new(AtomicUsize::new(0));
    let worker = runtime.spawn(drive(
        plan,
        HoldSecond(count.clone()),
        MultiSession {
            retain_local_http_originals: true,
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let mut receive_until = |done: fn(&Message) -> bool| {
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), async {
                let mut batch = vec![];
                loop {
                    let item = receiver.recv().await.unwrap();
                    let last = done(&item);
                    batch.push(item);
                    if last {
                        return batch;
                    }
                }
            })
            .await
            .unwrap()
        })
    };
    let apply = |messages, cx: &mut VisualTestContext| {
        cx.update(|w, cx| {
            flows.update(cx, |v, cx| {
                assert!(v.apply_run_batch(flow, 7, messages, w, cx))
            })
        });
        settle(cx);
    };
    apply(
        receive_until(|m| matches!(m, Message::Event(RunEvent::OutputExported { .. }, _))),
        cx,
    );
    click(cx, "console-tab-steps");
    click(cx, "console-maximize");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-row-2");
    settle(cx);
    let editor_copy = |cx: &mut VisualTestContext| {
        press(cx, "secondary-a");
        press(cx, "secondary-c");
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    };
    assert!(editor_copy(cx).contains("CANARY"));
    let second = receive_until(
        |m| matches!(m,Message::Event(RunEvent::Request(_),Some(at)) if at.step_id=="use_ticket"),
    );
    runtime.block_on(async { tokio::task::yield_now().await });
    assert_eq!(count.load(Ordering::SeqCst), 2);
    apply(second, cx);
    assert_eq!(status(&flows, flow, cx), Some(Status::Running));
    flows.read_with(cx, |v, _| {
        let row = &v.execution.runs[&flow].results.nodes[0];
        assert!(row.response.is_none());
        assert_eq!(row.values[0].value.value(), Some(&json!("[REDACTED]")));
        assert!(row.http[1]
            .as_ref()
            .unwrap()
            .value
            .original_json()
            .unwrap()
            .contains("CANARY"));
    });
    let text = editor_copy(cx);
    assert!(text.contains("visible"), "{text}");
    click(cx, "result-copy-value");
    let copy = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copy, text);
    click(cx, "console-tab-logs");
    click(cx, "console-copy");
    let logs = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(logs.contains("HTTP response"));
    assert!(logs.contains("[[REDACTED]]"), "{logs}");
    assert!(!logs.contains("issue_CANARY"), "{logs}");
    for value in [&copy, &logs] {
        for private in ["CANARY", "HTTP 503", "314159"] {
            assert!(!value.contains(private), "{value}");
        }
    }
    cancel.send(()).unwrap();
    apply(receive_until(|m| matches!(m, Message::Finished(_))), cx);
    runtime.block_on(worker).unwrap();
}

#[tokio::test]
async fn truncated_previews_have_no_private_pointers_even_after_late_credentials() {
    let doc = late_bearer();
    let nested = (0..35).fold(json!(0), |v, _| json!([v]));
    let payload = json!({"CRED-CANARY":{"password":"abcxyz"},"id":"CRED-CANARY","z":nested});
    let run = projected(
        &doc,
        Ok(HttpResponse::new(200, vec![], payload.to_string())),
    )
    .await;
    assert_eq!(run.status, Status::Succeeded);
    let response = &run.results.nodes[0].http[1].as_ref().unwrap().value;
    assert!(response.is_truncated());
    assert!(response.redacted_paths().is_empty());
    assert!(!format!("{response:?}").contains("CRED-CANARY"));
}

#[tokio::test]
async fn protected_numeric_metadata_is_absent_from_live_checks_feedback_and_final_trace() {
    let doc=Snapshot::parse(r#"
schema_version: 2
flow:
  name: Protected metadata
  inputs: [{name: password, default: '503', sensitive: true}, {name: token, default: '314159', sensitive: true}]
  steps:
    - id: fetch
      kind: http
      url: 'https://example.test'
      method: GET
      checks: [{kind: status, equals: 200}]
"#).unwrap();
    let mut run = Run::from_summary(7, 3, &doc.summary().unwrap());
    let (sender, mut receiver) = mpsc::channel(32);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(503, vec![], "{}".into()).with_elapsed_ms(314159)),
            false,
        ),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let mut text = String::new();
    while let Some(message) = receiver.recv().await {
        if let Message::Finished(trace) = &message {
            text.push_str(&serde_json::to_string(&trace.spans[1].attributes).unwrap());
        }
        if let Some(f) = run.apply(message) {
            text.push_str(&f.message);
        }
        let row = &run.results.nodes[0];
        text.push_str(&row.summary());
        if let Some(check) = row.checks.first() {
            text.push_str(&check.detail);
        }
    }
    worker.await.unwrap();
    assert!(!text.contains("503") && !text.contains("314159"), "{text}");
}

#[test]
fn only_the_latest_invalidation_visits_history_before_a_batch_is_published() {
    use postman_flow::protocol::HttpInspector;
    let doc = late_bearer();
    let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
    let mut inspector = HttpInspector::default();
    let mut credentials = HttpInspector::default();
    credentials.protect("CANARY");
    let mut desktop = HttpInspector::default();
    desktop.protect("LOCAL");
    let stale = HttpInspector::with_host_secrets(|_| panic!("superseded snapshot was traversed"));
    let at = Invocation {
        path: vec![],
        step_id: "issue_CANARY".into(),
        span_id: None,
    };
    run.event(
        RunEvent::Request(inspector.inspect_value("", &json!({"id":"CANARY"}), false)),
        Some(at.clone()),
    );
    let (_, invalidated) = run.apply_batch(vec![
        Message::Reclassify(CredentialFilter {
            stream: stale,
            ..Default::default()
        }),
        Message::Event(
            RunEvent::OutputExported {
                name: "copy_LOCAL".into(),
                value: inspector.inspect_value("", &json!("CANARY"), false),
            },
            Some(at),
        ),
        Message::Outputs(
            vec![super::super::results::NamedValue {
                name: "alias_LOCAL".into(),
                value: inspector.inspect_value("", &json!(42), false),
            }],
            1,
        ),
        Message::Reclassify(CredentialFilter {
            stream: credentials,
            desktop,
        }),
    ]);
    assert!(invalidated);
    let node = &run.results.nodes[0];
    assert!(!node.http[0]
        .as_ref()
        .unwrap()
        .value
        .json()
        .unwrap()
        .contains("CANARY"));
    assert_eq!(node.values[0].name, "[REDACTED]");
    assert_eq!(node.values[0].value.value(), Some(&json!("[REDACTED]")));
    assert_eq!(run.results.outputs[0].name, "[REDACTED]");
    assert_eq!(run.results.outputs[0].value.value(), Some(&json!(42)));
    assert!(run.status.active());
}

#[tokio::test]
async fn trace_only_repeat_waits_are_partial_after_event_saturation() {
    let doc = Snapshot::parse(
        &polling(1)
            .yaml()
            .unwrap()
            .replace("max_iterations: 2", "max_iterations: 70"),
    )
    .unwrap();
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan(&doc),
        controlled(Ok(HttpResponse::new(200, vec![], "{}".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
    while let Some(message) = receiver.recv().await {
        if let Message::Finished(trace) = message {
            assert!(trace.summary.omitted.events > 0);
            run.apply(Message::Finished(trace));
        }
    }
    worker.await.unwrap();
    let row = &run.results.nodes[0];
    assert_eq!(row.executed, Some(70));
    assert!(
        row.summary().contains("Engine wait (partial)"),
        "{}",
        row.summary()
    );
}

#[tokio::test]
async fn omitted_loop_failure_before_loop_started_keeps_step_failed() {
    for doc in [nested(), polling(1)] {
        let doc = Snapshot::parse(&doc.yaml().unwrap().replacen(
            "      kind:",
            "      when: {gt: [{literal: {}}, {literal: 1}]}\n      kind:",
            1,
        ))
        .unwrap();
        let mut options = TraceOptions::default();
        options.limits.max_spans = 1;
        let (sender, mut receiver) = mpsc::channel(32);
        let (_cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(super::super::multi::drive(
            plan(&doc),
            controlled(Ok(HttpResponse::new(200, vec![], "{}".into())), false),
            MultiSession::default(),
            Default::default(),
            options,
            cancelled,
            sender,
        ));
        let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
        while let Some(message) = receiver.recv().await {
            if let Message::Finished(trace) = &message {
                assert_eq!(trace.spans.len(), 1);
                assert!(trace.summary.omitted.spans > 0);
            }
            run.apply(message);
        }
        worker.await.unwrap();
        let row = &run.results.nodes[0];
        assert_eq!(row.status, Status::Failed);
        assert_eq!(row.detail, "ConditionFailed");
        assert_eq!(row.reason, Some(LoopFinishReason::StepFailed));
    }
}

#[tokio::test]
async fn trace_only_timeout_accounts_for_a_dropped_terminal_wait() {
    use std::sync::atomic::AtomicU64;
    #[derive(Default)]
    struct VirtualClock(Arc<AtomicU64>);
    impl postman_flow::kernel::Clock for VirtualClock {
        fn monotonic_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
        fn unix_time_ms(&self) -> u64 {
            0
        }
        fn sleep(&self, ms: u64) -> futures::future::BoxFuture<'static, ()> {
            let now = self.0.clone();
            Box::pin(async move {
                now.fetch_add(ms, Ordering::SeqCst);
            })
        }
    }
    let doc = Snapshot::parse(
        r#"schema_version: 2
flow:
  name: Timeout
  steps:
    - id: poll
      kind: repeat_until
      max_iterations: 3
      interval_ms: 10
      timeout_ms: 15
      until: {eq: [{literal: false}, {literal: true}]}
      steps: [{id: state, kind: iteration_outcome}]
"#,
    )
    .unwrap();
    // Each iteration emits a decision followed by a wait. With just three
    // slots the second wait (the final 5 ms of the deadline) is lost.
    for (cap, truncate_count, expected) in [
        (64, false, "Engine wait 15 ms"),
        (3, false, "Engine wait (partial) 10 ms"),
        (3, true, "Engine wait (partial) 10 ms"),
        (0, false, "Engine wait unavailable"),
    ] {
        let (sender, mut receiver) = mpsc::channel(64);
        let (_cancel, cancelled) = oneshot::channel();
        let mut options = TraceOptions::default();
        options.limits.max_events_per_span = cap;
        if truncate_count {
            // Drop both the second iteration span and the loop's Executed attribute.
            options.limits.max_spans = 3;
            options.limits.max_attributes = 3;
        }
        let worker = tokio::spawn(super::super::multi::drive(
            plan(&doc),
            controlled(Ok(HttpResponse::new(200, vec![], "{}".into())), false),
            MultiSession {
                clock: Arc::new(VirtualClock::default()),
                ..Default::default()
            },
            Default::default(),
            options,
            cancelled,
            sender,
        ));
        let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
        let mut waits = 0;
        while let Some(message) = receiver.recv().await {
            match message {
                Message::Event(RunEvent::LoopWaiting { .. }, _) => waits += 1,
                Message::Finished(trace) => {
                    assert_eq!(trace.summary.omitted.events > 0, cap < 4);
                    if truncate_count {
                        assert!(trace.summary.omitted.spans > 0);
                        assert!(trace.summary.omitted.attributes > 0);
                    }
                    run.apply(Message::Finished(trace));
                }
                _ => {}
            }
        }
        worker.await.unwrap();
        assert_eq!(waits, 2);
        let poll = &run.results.nodes[0];
        assert_eq!(poll.executed, Some(if truncate_count { 1 } else { 2 }));
        assert_eq!(poll.reason, Some(LoopFinishReason::Timeout));
        assert!(
            poll.summary().contains(expected),
            "cap {cap}: {}",
            poll.summary()
        );
    }
}

#[test]
fn omitted_loop_diagnostic_survives_cancellation_before_step_finished() {
    let mut run = Run::from_summary(1, 0, &polling(1).summary().unwrap());
    let at = Invocation {
        path: vec![],
        step_id: "poll".into(),
        span_id: None,
    };
    run.apply(Message::Diagnostic {
        target: DiagnosticTarget::Step(at, None),
        code: "ConditionFailed".into(),
        value: postman_flow::protocol::HttpInspector::default().inspect_value(
            "error",
            &json!({"code":"ConditionFailed"}),
            false,
        ),
    });
    run.finish(Status::Cancelled);
    assert_eq!(run.status, Status::Cancelled);
    let row = &run.results.nodes[0];
    assert_eq!(row.status, Status::Failed);
    assert_eq!(row.detail, "ConditionFailed");
    assert_eq!(row.reason, Some(LoopFinishReason::StepFailed));
}

#[tokio::test]
async fn desktop_aliases_mask_names_before_they_cross_the_mailbox() {
    let doc = late_bearer();
    let mut inspector = postman_flow::protocol::HttpInspector::default();
    // The stream only learns the unrelated bearer. The desktop also knows
    // the decoded form of the host-supplied secret.
    inspector.protect("%43ANARY");
    let (sender, mut receiver) = mpsc::channel(16);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(super::super::multi::drive(
        plan(&doc),
        controlled(
            Ok(HttpResponse::new(200, vec![], r#"{"id":"other"}"#.into())),
            false,
        ),
        MultiSession::default(),
        inspector,
        Default::default(),
        cancelled,
        sender,
    ));
    let mut exports = Vec::new();
    let mut outputs = Vec::new();
    while let Some(message) = receiver.recv().await {
        match message {
            Message::Event(RunEvent::OutputExported { name, .. }, Some(at)) => {
                assert_eq!(name, "[REDACTED]");
                assert!(at.span_id.is_some());
                exports.push(at.step_id);
            }
            Message::Outputs(values, _) => outputs.extend(values.into_iter().map(|v| v.name)),
            _ => {}
        }
    }
    worker.await.unwrap();
    assert_eq!(exports, ["issue_CANARY", "use_ticket"]);
    assert_eq!(outputs, ["[REDACTED]"]);
}
