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
            while let Some(item) = run.next().await {
                builder.observe(&item, Some(&run));
                if let MultiEvent::Http(H::RequestPrepared { .. }) = item.unwrap() {
                    break;
                }
            }
            assert!(transport.requests().is_empty());
            if cancel {
                run.cancellation_token().unwrap().cancel();
                while let Some(item) = run.next().await {
                    builder.observe(&item, Some(&run));
                }
            }
            drop(run);
            let trace = builder.finish();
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
