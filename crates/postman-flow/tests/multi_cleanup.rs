use futures::StreamExt;
use postman_flow::{
    kernel as k,
    multi::{self, CompileOptions, DomainSet, MultiEvent, MultiSession},
};
use serde_json::{json, Value};

const SOURCE: &str = include_str!("fixtures/cleanup.flow.yml");

#[test]
fn cleanup_and_groups_round_trip_in_every_domain_schema() {
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let doc = multi::parse_document(SOURCE).unwrap();
        let summary = doc.summary();
        assert_eq!(summary.cleanup.len(), 1);
        assert_eq!(summary.steps[0].request_kind, "group");
        let canonical = multi::write_document_yaml(&doc).unwrap();
        let wire: Value = yaml_serde::from_str(&canonical).unwrap();
        let schema = multi::multi_flow_schema_json(domains);
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            validator.is_valid(&wire),
            "{:?}",
            validator.iter_errors(&wire).next()
        );
        let again = multi::parse_document(&canonical).unwrap();
        assert_eq!(again.summary(), summary);
        assert_eq!(multi::write_document_yaml(&again).unwrap(), canonical);
        again
            .compile(&CompileOptions {
                domains,
                ..Default::default()
            })
            .unwrap();
        for bad in [
            json!({"steps":[]}),
            json!({"steps":[{"kind":"iteration_outcome","id":"clean"}],"timeout_ms":0}),
            json!({"steps":[{"kind":"iteration_outcome","id":"clean"}],"max_steps":10001}),
        ] {
            let mut invalid = wire.clone();
            invalid["flow"]["finally"] = bad;
            assert!(!validator.is_valid(&invalid));
            assert!(multi::parse_document(&invalid.to_string())
                .and_then(|d| d.compile(&Default::default()))
                .is_err());
        }
    }
}

#[cfg(feature = "http")]
struct NoIo;
#[cfg(feature = "http")]
impl postman_http::HttpTransport for NoIo {
    async fn execute(
        &self,
        _: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        panic!("pure flow must not perform HTTP I/O")
    }
}

#[tokio::test]
async fn nested_cleanup_reports_success_and_preserves_body_failure() {
    for fails in [false, true] {
        let source = if fails {
            SOURCE.replace("{literal: 1}, {literal: 1}", "{literal: 1}, {literal: 2}")
        } else {
            SOURCE.into()
        };
        let plan = multi::parse_document(&source)
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        #[cfg(feature = "http")]
        let mut run = multi::execute_document(plan, NoIo, MultiSession::default()).unwrap();
        #[cfg(not(feature = "http"))]
        let mut run = multi::execute_document(plan, MultiSession::default()).unwrap();
        let mut cleanup = vec![];
        let mut report = None;
        while let Some(event) = run.next().await {
            match event.unwrap() {
                MultiEvent::Kernel(k::FlowEvent::CleanupFinished {
                    step_id,
                    success,
                    failure_count,
                }) => {
                    assert!(success);
                    assert_eq!(failure_count, 0);
                    cleanup.push(step_id);
                }
                MultiEvent::Kernel(k::FlowEvent::FlowFinished { report: r }) => report = Some(r),
                _ => (),
            }
        }
        assert_eq!(cleanup, ["poll", "scenario", "$flow"]);
        let report = report.unwrap();
        assert_eq!(
            report.outcome,
            if fails {
                k::RunOutcome::Failed
            } else {
                k::RunOutcome::Succeeded
            }
        );
        if fails {
            assert!(!report.failures.is_empty());
            assert!(report.outputs.is_empty());
        } else {
            assert_eq!(report.outputs["result"].to_json(), json!(42));
        }
    }
}

#[cfg(feature = "http")]
#[tokio::test]
async fn cancellation_aborts_pending_http_but_allows_cleanup_http() {
    use futures::FutureExt;
    use std::sync::{Arc, Mutex};
    struct Transport(Arc<Mutex<Vec<String>>>);
    impl postman_http::HttpTransport for Transport {
        async fn execute(
            &self,
            r: postman_http::request::Request,
            _: postman_http::request::RequestOptions,
        ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
            self.0.lock().unwrap().push(r.url.clone());
            if r.url.ends_with("/pending") {
                futures::future::pending().await
            } else {
                Ok(postman_http::HttpResponse::new(200, vec![], "{}".into()))
            }
        }
    }
    let source = json!({"schema_version":2,"flow":{"name":"cancel","steps":[{"id":"request","kind":"http","method":"GET","url":"https://example.test/pending","finally":{"steps":[{"id":"release","kind":"http","method":"DELETE","url":"https://example.test/resource","checks":[{"kind":"status","equals":200}]}]}}]}});
    let calls = Arc::new(Mutex::new(vec![]));
    let plan = multi::parse_document(&source.to_string())
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let mut stream =
        multi::execute_document(plan, Transport(calls.clone()), MultiSession::default()).unwrap();
    while stream.next().now_or_never().is_some() {}
    stream.cancellation_token().unwrap().cancel();
    let mut finished = false;
    while let Some(event) = stream.next().await {
        if let MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
            assert_eq!(report.outcome, k::RunOutcome::Cancelled);
            finished = true;
        }
    }
    assert!(finished);
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "https://example.test/pending",
            "https://example.test/resource"
        ]
    );
}
