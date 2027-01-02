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
    assert_eq!(run.results.failure_count, 4);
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
            Some(trace.spans[1].span_id),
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
    assert_eq!(run.results.failure_count, 1);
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
    // The SQL attribute variants land with #380. Exercise the wire vocabulary
    // through the same generic formatter without requiring those variants.
    let detail = super::super::results::attributes(&[
        json!({"flow.assertion.index": 2}),
        json!({"flow.assertion.projection": "scalar"}),
        json!({"flow.assertion.predicate": "eq"}),
        json!({"flow.assertion.outcome": "failed"}),
        json!({"flow.sql.transaction.action": "rollback"}),
    ]);
    assert_eq!(detail, "flow.assertion.index=2 · flow.assertion.projection=scalar · flow.assertion.predicate=eq · flow.assertion.outcome=failed · flow.sql.transaction.action=rollback");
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
