use super::*;
use postman_flow::HttpEvent as H;
use postman_http::{HttpError, HttpResponse};
use support::FakeTransport;

fn http_plan(checks: Value, exports: Value) -> CompiledFlow {
    let mut request = json!({
        "kind":"http", "method":"POST",
        "url":{"literal":"https://example.test/pathSYNTH?token=querySYNTH"},
        "headers":[{"name":{"literal":"Authorization"},"value":{"literal":"Bearer authSYNTH"}}],
        "body":{"kind":"json","value":{"literal":{"private":"bodySYNTH"}}}
    });
    request["id"] = json!("dbSYNTH");
    request["checks"] = checks;
    request["exports"] = exports;
    let doc = json!({"schema_version":2,"flow":{"name":"authSYNTH","steps":[{
        "id":"cookieSYNTH","kind":"for_each","items":{"literal":[1,2]},"as":"n",
        "max_iterations":2,"on_error":"continue","steps":[request]
    }]}});
    multi::compile_flow(&doc.to_string(), &Default::default()).unwrap()
}

#[tokio::test]
async fn check_positions_restart_under_the_correct_iteration_and_never_leak() {
    {
        let plan = http_plan(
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
        assert_eq!(trace.summary.outcome, Some(RunOutcome::CompletedWithErrors));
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
    {
        let plan = http_plan(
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
    {
        for cancel in [true, false] {
            let plan = http_plan(json!([]), json!([]));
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
                run.cancellation_token().cancel();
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

    {
        let plan = http_plan(json!([]), json!([]));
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
    let plan = http_plan(json!([]), json!([]));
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

#[test]
fn stream_errors_end_the_run_without_an_outcome() {
    let plan = http_plan(json!([]), json!([]));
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
