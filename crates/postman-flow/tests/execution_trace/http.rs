use super::*;
use postman_flow::FlowEvent as H;
use postman_http::{HttpError, HttpResponse};
use support::FakeTransport;

fn http_plan(version: u8, checks: Value, exports: Value) -> CompiledFlow {
    let mut request = json!({
        "kind":"http", "method":"POST",
        "url":{"literal":"https://example.test/pathSYNTH?token=querySYNTH"},
        "headers":[{"name":{"literal":"Authorization"},"value":{"literal":"Bearer authSYNTH"}}],
        "body":{"kind":"json","value":{"literal":{"private":"bodySYNTH"}}}
    });
    if version == 1 {
        request = json!({"request":request});
    }
    request["id"] = json!("dbSYNTH");
    request["checks"] = checks;
    request["exports"] = exports;
    let doc = json!({"schema_version":version,"flow":{"name":"authSYNTH","steps":[{
        "id":"cookieSYNTH","kind":"for_each","items":{"literal":[1,2]},"as":"n",
        "max_iterations":2,"on_error":"continue","steps":[request]
    }]}});
    multi::compile_flow(&doc.to_string(), &Default::default()).unwrap()
}

#[tokio::test]
async fn v1_and_v2_check_positions_restart_under_the_correct_iteration_and_never_leak() {
    for version in [1, 2] {
        let plan = http_plan(
            version,
            json!([
                {"kind":"status","equals":200},
                {"kind":"header_exists","name":"X-SYNTH"},
                {"kind":"jsonpath","path":"$.private","equals":{"literal":"dataSYNTH"}}
            ]),
            json!([
                {"name":"authSYNTH","path":"$.private","sensitive":true},
                {"name":"alias","path":"$.echo"}
            ]),
        );
        let transport = FakeTransport::new([503, 200].map(|status| {
            Ok(HttpResponse::new(
                status,
                vec![
                    ("X-SYNTH".into(), "unrestrictedSYNTH".into()),
                    ("Set-Cookie".into(), "sid=cookieSYNTH".into()),
                ],
                json!({"private":"dataSYNTH","echo":"dbSYNTH"}).to_string(),
            )
            .with_elapsed_ms(123))
        }));
        let mut builder = ExecutionTraceBuilder::new(
            &plan,
            TraceOptions {
                inspection: TraceInspection::OutputTypes,
                ..Default::default()
            },
        );
        let mut recording = Recording::default();
        let session = MultiSession {
            retain_local_http_originals: true,
            #[cfg(feature = "sql")]
            sql: Some(
                multi::DatasourceConfig::load(
                    &[],
                    &[
                        "db={dialect: postgres, url: 'postgres://reader:dbSYNTH@host.invalid/db'}"
                            .into(),
                    ],
                )
                .unwrap()
                .runtime(),
            ),
            ..Default::default()
        };
        let mut run = multi::execute_document(plan.clone(), transport.clone(), session).unwrap();
        while let Some(item) = run.next().await {
            if let Some(update) = builder.observe(&item, Some(&run)) {
                recording.on_update(&update).unwrap();
                // A sink can consult the host after projection without deadlock.
                let _ = run.is_sensitive_output("v", &json!("ordinary"));
            }
            if let MultiEvent::Http(H::RequestPrepared { inspection, .. }) = item.unwrap() {
                // The fixture really does have an unsafe local-only representation.
                assert!(inspection.original_json().unwrap().contains("authSYNTH"));
            }
        }
        assert_eq!(transport.requests().len(), 2);
        let trace = builder.finish();
        assert_safe(&trace);
        let [root, loop_span, i0, failed, i1, passed] = &trace.spans[..] else {
            panic!("{trace:?}")
        };
        assert_eq!(root.name, "flow.run");
        assert_eq!(loop_span.name, "flow.loop.for_each");
        assert_eq!(loop_span.status, SpanStatus::Ok);
        assert_eq!(trace.summary.failure_count, 1);
        assert_eq!(
            trace.summary.first_failure.unwrap().span_id,
            Some(failed.span_id)
        );
        // Continue is a legacy success and a v2 completed-with-errors.
        assert_eq!(
            trace.summary.outcome,
            Some(if version == 1 {
                RunOutcome::Succeeded
            } else {
                RunOutcome::CompletedWithErrors
            })
        );
        assert_eq!(failed.status, SpanStatus::Error);
        assert_eq!(passed.status, SpanStatus::Ok);
        for (iteration, step, status) in [(i0, failed, 503), (i1, passed, 200)] {
            assert_eq!(iteration.parent_span_id, Some(loop_span.span_id));
            assert_eq!(step.parent_span_id, Some(iteration.span_id));
            assert_eq!(step.name, "flow.step.http");
            assert_eq!(step.duration_ms, None);
            assert!(step.attributes.contains(&Attribute::HttpMethod("POST")));
            assert!(step.attributes.contains(&Attribute::HttpStatus(status)));
            assert!(step.attributes.contains(&Attribute::HttpElapsedMs(123)));
            for (index, success) in [status == 200, true, true].into_iter().enumerate() {
                assert_eq!(step.events[index].name, "flow.http.check");
                assert_eq!(
                    step.events[index].attributes,
                    [
                        Attribute::CheckIndex(index),
                        Attribute::CheckSuccess(success)
                    ]
                );
            }
        }
        assert_eq!(failed.events[3].name, "flow.failure");
        assert_eq!(passed.events.len(), 5);
        assert!(passed.events[3..]
            .iter()
            .all(|event| event.name == "flow.output.exported"));
        #[cfg(feature = "sql")]
        assert!(passed.events[3..]
            .iter()
            .all(|event| event.attributes == [Attribute::OutputPreview("redacted")]));
    }
}

#[tokio::test]
async fn expected_transport_errors_keep_check_order_without_fabricating_a_response() {
    for version in [1, 2] {
        let plan = http_plan(
            version,
            json!([
                {"kind":"error","equals":"timeout"}, {"kind":"error","equals":"network"}
            ]),
            json!([]),
        );
        let transport =
            FakeTransport::new((0..2).map(|_| Err(HttpError::Timeout { timeout_ms: 1 })));
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        let mut run = multi::execute_document(plan.clone(), transport, Default::default()).unwrap();
        while let Some(item) = run.next().await {
            builder.observe(&item, Some(&run));
        }
        let trace = builder.finish();
        assert_eq!(trace.summary.failure_count, 2);
        for step in [&trace.spans[3], &trace.spans[5]] {
            assert!(!step
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::HttpStatus(_))));
            assert_eq!(
                step.events[0].attributes,
                [Attribute::CheckIndex(0), Attribute::CheckSuccess(true)]
            );
            assert_eq!(
                step.events[1].attributes,
                [Attribute::CheckIndex(1), Attribute::CheckSuccess(false)]
            );
        }
    }
}

#[tokio::test]
async fn observing_a_prepared_request_neither_polls_nor_outlives_the_stream() {
    for version in [1, 2] {
        for cancel in [true, false] {
            let plan = http_plan(version, json!([]), json!([]));
            let transport = FakeTransport::new([]);
            let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
            let mut run =
                multi::execute_document(plan.clone(), transport.clone(), Default::default())
                    .unwrap();
            assert!(builder.attach(&run));
            let mut sink = Recording::default();
            while let Some(item) = run.next().await {
                for update in builder.observe_updates(&item, Some(&run)) {
                    sink.on_update(&update).unwrap();
                }
                if let MultiEvent::Http(H::RequestPrepared { .. }) = item.unwrap() {
                    break;
                }
            }
            assert!(transport.requests().is_empty());
            if cancel {
                run.cancellation_token().unwrap().cancel();
                while let Some(item) = run.next().await {
                    for update in builder.observe_updates(&item, Some(&run)) {
                        sink.on_update(&update).unwrap();
                    }
                }
            }
            drop(run);
            let trace = builder.finish();
            if cancel {
                let child = &trace.spans[3];
                assert_eq!(
                    sink.timed.first(),
                    Some(&(child.span_id, child.duration_ms.unwrap(), None))
                );
                assert_eq!(sink.outcome, Some(RunOutcome::Cancelled));
            } else {
                assert!(sink.timed.is_empty());
            }
            assert_eq!(
                trace.summary.outcome,
                cancel.then_some(RunOutcome::Cancelled)
            );
            assert_eq!(trace.spans[0].status, SpanStatus::Unset);
            assert_eq!(trace.spans[3].status, SpanStatus::Unset);
            assert!(transport.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn numeric_credentials_are_omitted_from_http_updates_and_exports_in_both_versions() {
    struct CheckProjection;
    impl TraceExporter for CheckProjection {
        type Error = ();
        fn export(&mut self, trace: &ExecutionTrace) -> Result<(), ()> {
            check_projection(trace);
            Ok(())
        }
    }
    impl TraceSink for CheckProjection {
        type Error = ();
        fn on_update(&mut self, update: &TraceUpdate<'_>) -> Result<(), ()> {
            check_projection(update);
            Ok(())
        }
    }
    fn check_projection(value: &(impl serde::Serialize + std::fmt::Debug)) {
        let json = serde_json::to_string(value).unwrap();
        let debug = format!("{value:?}");
        assert!(!json.contains(r#""http.response.status_code":503"#));
        assert!(!json.contains(r#""flow.http.elapsed_ms":314159"#));
        assert!(!debug.contains("HttpStatus(503)"));
        assert!(!debug.contains("HttpElapsedMs(314159)"));
    }

    for version in [1, 2] {
        let plan = http_plan(version, json!([]), json!([]));
        // The HTTP-only build discovers the same credentials in the body.
        #[cfg(feature = "sql")]
        let body = "{}";
        #[cfg(not(feature = "sql"))]
        let body = r#"{"password":503,"token":314159}"#;
        let transport = FakeTransport::new([503, 201].map(|status| {
            Ok(HttpResponse::new(status, vec![], body.into()).with_elapsed_ms(314159))
        }));
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        let mut run = multi::execute_document(
            plan.clone(),
            transport,
            MultiSession {
                retain_local_http_originals: true,
                #[cfg(feature = "sql")]
                sql: Some(multi::DatasourceConfig::load(&[], &[
                    "a={dialect: postgres, url: 'postgres://reader:503@host.invalid/db'}".into(),
                    "b={dialect: postgres, url: 'postgres://reader:314159@host.invalid/db'}".into(),
                ]).unwrap().runtime()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(builder.attach(&run));
        let mut responses = 0;
        while let Some(item) = run.next().await {
            let update = builder.observe(&item, Some(&run));
            if let Ok(MultiEvent::Http(H::ResponseReceived {
                inspection, status, ..
            })) = &item
            {
                responses += 1;
                let safe = inspection.value().unwrap();
                assert_eq!(safe["elapsed_ms"], "[REDACTED]");
                if *status == 503 {
                    assert_eq!(safe["status"], "[REDACTED]");
                    assert!(update.is_none());
                } else {
                    assert_eq!(safe["status"], 201);
                    assert!(update
                        .unwrap()
                        .span
                        .unwrap()
                        .attributes
                        .contains(&Attribute::HttpStatus(201)));
                }
            }
            if let Some(update) = update {
                CheckProjection.on_update(&update).unwrap();
            }
        }
        assert_eq!(responses, 2);
        let trace = builder.finish();
        CheckProjection.export(&trace).unwrap();
        assert_eq!(trace.summary.omitted.updates, 0);
    }
}

#[test]
fn missing_or_truncated_inspections_do_not_fall_back_to_raw_response_fields() {
    let plan = http_plan(2, json!([]), json!([]));
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    let start = Ok(MultiEvent::Kernel(K::StepStarted {
        step_id: "dbSYNTH".into(),
    }));
    builder.observe(&start, None);
    let mut inspector = postman_flow::protocol::HttpInspector::default();
    let empty = inspector.inspect_value("", &json!({}), false);
    let huge = inspector.inspect_value("", &json!("x".repeat(32 * 1024)), false);
    assert!(huge.is_truncated());
    for inspection in [empty, huge] {
        let item = Ok(MultiEvent::Http(H::ResponseReceived {
            step_id: "dbSYNTH".into(),
            status: 503,
            elapsed_ms: 314159,
            inspection,
        }));
        assert!(builder.observe(&item, None).is_none());
    }
    let trace = builder.finish();
    assert_eq!(trace.summary.omitted.updates, 0);
    assert!(!trace.spans[1]
        .attributes
        .iter()
        .any(|attr| matches!(attr, Attribute::HttpStatus(_) | Attribute::HttpElapsedMs(_))));
}

fn fetch() -> Value {
    json!({"id":"fetch","request":{"kind":"http","method":"GET","url":{"literal":"https://fixture.test/"}}})
}

fn each(id: &str, policy: &str, child: Value) -> Value {
    json!({"id":id,"kind":"for_each","items":{"literal":[1,2]},"as":format!("{id}_item"),
           "max_iterations":1,"on_error":policy,"steps":[child]})
}

async fn legacy(
    step: Value,
    response: Result<HttpResponse, HttpError>,
    max_spans: usize,
) -> ExecutionTrace {
    let doc = json!({"schema_version":1, "flow":{"name":"legacy", "steps":[step]}});
    let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
    let mut builder = ExecutionTraceBuilder::new(
        &plan,
        TraceOptions {
            limits: TraceLimits {
                max_spans,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut run = multi::execute_document(
        plan.clone(),
        FakeTransport::new([response]),
        Default::default(),
    )
    .unwrap();
    let mut terminal = None;
    while let Some(item) = run.next().await {
        if let Some(update) = builder.observe(&item, Some(&run)) {
            terminal = update.summary.outcome;
            if terminal.is_some() {
                assert!(!run.cancellation_token().unwrap().is_cancelled());
            }
        }
    }
    let trace = builder.finish();
    assert_eq!(trace.summary.outcome, terminal);
    trace
}

#[tokio::test]
async fn top_level_legacy_transport_cancellation_preserves_the_kernel_outcome() {
    let trace = legacy(fetch(), Err(HttpError::Cancelled), 10).await;
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(trace.spans[0].status, SpanStatus::Unset);
    let trace = legacy(fetch(), Err(HttpError::invalid_request("cancelled")), 10).await;
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Failed));
}

#[tokio::test]
async fn missing_legacy_flow_output_after_a_skip_records_one_root_failure() {
    for recovered in [false, true] {
        let mut steps = Vec::new();
        if recovered {
            let mut attempt = each("attempt", "continue", fetch());
            attempt["items"]["literal"] = json!([1]);
            steps.push(attempt);
        }
        steps.push(json!({
            "id":"skipped", "request":fetch()["request"],
            "when":{"eq":[{"literal":false},{"literal":true}]},
            "exports":[{"name":"value","path":"$.value"}]
        }));
        let doc = json!({"schema_version":1,"flow":{
            "name":"missing-flow-output","steps":steps,
            "outputs":[{"name":"missingSYNTH","value":{"output":{"step":"skipped","name":"value"}}}]
        }});
        let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
        let transport =
            FakeTransport::new(recovered.then(|| Err(HttpError::invalid_request("SYNTH"))));
        let mut run = multi::execute_document(plan.clone(), transport, Default::default()).unwrap();
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(builder.attach(&run));
        loop {
            let item = run.next().await.unwrap();
            let update = builder.observe(&item, Some(&run)).unwrap();
            assert_safe(&update);
            if item.is_err() {
                assert_eq!(update.summary.outcome, Some(RunOutcome::Failed));
                assert!(!update.summary.stream_error);
                assert_eq!(update.summary.failure_count, 1 + usize::from(recovered));
                break;
            }
        }
        assert!(run.next().await.is_none());
        let trace = builder.finish();
        assert_safe(&trace);
        let skipped = trace.spans.last().unwrap();
        assert!(skipped.skipped);
        assert!(skipped.duration_ms.is_some());
        assert!(decisions(skipped, "when")
            .any(|e| e.attributes.contains(&Attribute::DecisionResult("false"))));
        let root = &trace.spans[0];
        assert!(root.duration_ms.is_some());
        assert_eq!(root.links[0].span_id, skipped.span_id);
        assert!(root.links[0]
            .attributes
            .contains(&Attribute::BindingAvailable(false)));
        assert_eq!(root.status, SpanStatus::Error);
        assert!(root.attributes.contains(&Attribute::OutputCount(0)));
        assert_eq!(root.events.len(), 1);
        assert_eq!(root.events[0].name, "flow.failure");
        assert_eq!(
            root.events[0].attributes,
            [
                Attribute::ErrorOrigin(FailureOrigin::FlowOutput),
                Attribute::ErrorCategory("unavailable_output"),
            ]
        );
        let first = trace.summary.first_failure.unwrap();
        if recovered {
            assert_eq!(first.origin, FailureOrigin::Step);
            assert_eq!(first.iteration, [Some(0), None, None]);
        } else {
            assert_eq!(first.origin, FailureOrigin::FlowOutput);
            assert_eq!(first.category, "unavailable_output");
            assert_eq!(first.span_id, Some(root.span_id));
            assert_eq!(first.step_id, None);
            assert_eq!(first.iteration, [None; 3]);
        }
    }
}

#[test]
fn errors_without_a_legacy_outcome_remain_stream_errors() {
    let plan = http_plan(1, json!([]), json!([]));
    let run =
        multi::execute_document(plan.clone(), FakeTransport::new([]), Default::default()).unwrap();
    for observer in [None, Some(&run)] {
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        let update = builder.observe(&Err("SYNTH".into()), observer).unwrap();
        assert_safe(&update);
        assert!(update.summary.stream_error);
        assert_eq!(update.summary.outcome, None);
        assert_eq!(update.summary.failure_count, 0);
        assert!(update.summary.first_failure.is_none());
        assert_eq!(update.span.unwrap().status, SpanStatus::Error);
    }
}

#[tokio::test]
async fn legacy_loop_limit_is_independent_of_a_recovered_child_failure() {
    for max_spans in [0, 10] {
        let trace = legacy(
            each("outer", "continue", fetch()),
            Err(HttpError::Timeout { timeout_ms: 5 }),
            max_spans,
        )
        .await;
        assert_eq!(trace.summary.outcome, Some(RunOutcome::Failed));
        assert_eq!(trace.summary.failure_count, 2);
        if max_spans > 0 {
            assert_eq!(
                trace.spans[1].loop_finish_reason,
                Some(LoopFinishReason::MaxIterations)
            );
            assert_eq!(
                trace.spans[1].events[0].attributes[1],
                Attribute::ErrorCategory("max_iterations")
            );
        }
    }
}

#[tokio::test]
async fn legacy_nested_loop_failures_propagate_only_when_the_parent_stops_on_the_child() {
    for (policy, failures) in [("fail_fast", 1), ("continue", 2)] {
        // The child and parent both report MaxIterations in either case.
        let step = each("outer", policy, each("inner", "fail_fast", fetch()));
        let trace = legacy(step, support::response(json!({})), 10).await;
        assert_eq!(trace.summary.failure_count, failures, "{policy}");
        assert_eq!(
            trace.spans[1].loop_finish_reason,
            Some(LoopFinishReason::MaxIterations)
        );
        assert_eq!(
            trace.spans[3].loop_finish_reason,
            Some(LoopFinishReason::MaxIterations)
        );
    }
    let step = each("outer", "fail_fast", each("inner", "fail_fast", fetch()));
    let trace = legacy(step, Err(HttpError::Timeout { timeout_ms: 5 }), 10).await;
    assert_eq!(trace.summary.failure_count, 1);
    assert_eq!(
        trace.summary.first_failure.unwrap().span_id,
        Some(trace.spans[5].span_id)
    );
}

#[tokio::test]
async fn legacy_repeat_timeout_after_nested_recovery_is_a_second_failure() {
    let mut inner = each("inner", "continue", fetch());
    inner["items"]["literal"] = json!([1]);
    let step = json!({"id":"poll","kind":"repeat_until","max_iterations":2,"interval_ms":200,
        "timeout_ms":100,"until":{"eq":[{"literal":false},{"literal":true}]},"steps":[inner]});
    let trace = legacy(step, Err(HttpError::invalid_request("fixture")), 10).await;
    assert_eq!(
        trace.spans[1].loop_finish_reason,
        Some(LoopFinishReason::Timeout)
    );
    assert_eq!(trace.summary.failure_count, 2);
    assert_eq!(
        trace.spans[1].events.last().unwrap().attributes[1],
        Attribute::ErrorCategory("timeout")
    );
}

#[tokio::test]
async fn legacy_sibling_credential_alias_protects_comparison_and_short_circuit_reads() {
    for guess in ["sibling-SYNTH", "different-SYNTH"] {
        let request =
            json!({"kind":"http","method":"GET","url":{"literal":"https://example.test"}});
        let echo = json!({"output":{"step":"fetch","name":"echo"}});
        let doc = json!({"schema_version":1,"flow":{"name":"siblings",
            "inputs":[{"name":"public","default":true}],
            "steps":[{"id":"fetch","request":request,"exports":[
                {"name":"echo","path":"$.a"},{"name":"protected","path":"$.b","sensitive":true}
            ]},{"id":"guarded","request":request,"when":{"or":[
                {"eq":[echo,{"literal":guess}]},{"eq":[{"input":"public"},{"literal":true}]}
            ]}}],
            "outputs":[{"name":"result","value":echo}]
        }});
        let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
        let transport = FakeTransport::new([
            support::response(json!({"a":"sibling-SYNTH","b":"sibling-SYNTH"})),
            support::response(json!({})),
        ]);
        let mut run = multi::execute_document(plan.clone(), transport, Default::default()).unwrap();
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(builder.attach(&run));
        while let Some(item) = run.next().await {
            for update in builder.observe_updates(&item, Some(&run)) {
                assert_safe(&update);
            }
            if let MultiEvent::Http(H::FlowFinished { success, outputs }) = item.unwrap() {
                assert!(success);
                assert_eq!(outputs["result"].value(), "sibling-SYNTH");
                assert!(!outputs["result"].is_sensitive());
                assert_eq!(outputs["result"].inspection().kind(), "redacted");
            }
        }
        let trace = builder.finish();
        assert_safe(&trace);
        assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
        let guarded = &trace.spans[2];
        assert!(guarded.links.is_empty());
        assert!(!guarded.events.iter().any(|e| e.name == "flow.read"));
        let when = decisions(guarded, "when").next().unwrap();
        assert!(when
            .attributes
            .contains(&Attribute::DecisionResult("redacted")));
    }
}
