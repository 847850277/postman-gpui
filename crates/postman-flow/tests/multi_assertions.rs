use futures::StreamExt;
use postman_flow::{
    kernel as k,
    multi::{self, CompileOptions, DomainSet, MultiEvent, MultiSession},
};
use serde_json::{json, Value};
const SOURCE: &str = include_str!("fixtures/assert.flow.yml");

#[test]
fn pure_assertions_round_trip_and_validate_without_domains() {
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let doc = multi::parse_document(SOURCE).unwrap();
        let summary = doc.summary();
        assert_eq!(summary.steps[1].request_kind, "assert");
        let yaml = multi::write_document_yaml(&doc).unwrap();
        let again = multi::parse_document(&yaml).unwrap();
        assert_eq!(again.summary(), summary);
        assert_eq!(multi::write_document_yaml(&again).unwrap(), yaml);
        let schema = multi::multi_flow_schema_json(domains);
        assert!(jsonschema::validator_for(&schema)
            .unwrap()
            .is_valid(&yaml_serde::from_str::<Value>(&yaml).unwrap()));
        again
            .compile(&CompileOptions {
                domains,
                ..Default::default()
            })
            .unwrap();
    }
}

#[tokio::test]
async fn assertions_execute_without_initializing_a_transport_or_database() {
    for (payload, expected) in [
        (json!({"items":[{"id":7},null]}), k::RunOutcome::Succeeded),
        (json!({"items":[]}), k::RunOutcome::Failed),
        (Value::Null, k::RunOutcome::Failed),
    ] {
        let plan = multi::parse_document(SOURCE)
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        let session = MultiSession {
            inputs: std::collections::BTreeMap::from([(
                "payload".into(),
                k::FlowValue::from_json(payload),
            )]),
            ..Default::default()
        };
        #[cfg(feature = "http")]
        let client = postman_request::LazyRequestClient::new("flow-test");
        #[cfg(feature = "http")]
        let mut stream = multi::execute_document(plan, client.clone(), session).unwrap();
        #[cfg(not(feature = "http"))]
        let mut stream = multi::execute_document(plan, session).unwrap();
        let mut found = false;
        while let Some(event) = stream.next().await {
            if let MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                assert_eq!(report.outcome, expected);
                found = true;
            }
        }
        assert!(found);
        #[cfg(feature = "http")]
        assert!(!client.is_initialized());
    }
}

#[cfg(feature = "http")]
mod http {
    use super::*;
    use postman_http::{
        request::{Request, RequestOptions},
        HttpError, HttpResponse, HttpTransport,
    };
    struct Reply(Value);
    impl HttpTransport for Reply {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            Ok(HttpResponse::new(200, vec![], self.0.to_string()))
        }
    }
    fn doc(checks: Value) -> Value {
        json!({"schema_version":2,"flow":{"name":"JSON checks","steps":[{"id":"response","kind":"http","method":"GET","url":"https://example.test/","checks":checks}]}})
    }
    async fn run(source: Value, body: Value) -> k::RunReport {
        let document = multi::parse_document(&source.to_string()).unwrap();
        let yaml = multi::write_document_yaml(&document).unwrap();
        let canonical: Value = yaml_serde::from_str(&yaml).unwrap();
        let schema = multi::multi_flow_schema_json(DomainSet::HTTP);
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(
            validator.is_valid(&canonical),
            "{:?}",
            validator.iter_errors(&canonical).next()
        );
        let plan = document.compile(&Default::default()).unwrap();
        let mut stream =
            multi::execute_document(plan, Reply(body), MultiSession::default()).unwrap();
        while let Some(event) = stream.next().await {
            if let MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                return report;
            }
        }
        panic!("missing report")
    }
    struct RawReply(&'static str);
    impl HttpTransport for RawReply {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            Ok(HttpResponse::new(200, vec![], self.0.into()))
        }
    }
    async fn raw_check(check: Value, body: &'static str) -> k::RunReport {
        let plan = multi::parse_document(&doc(json!([check])).to_string())
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        let mut stream =
            multi::execute_document(plan, RawReply(body), MultiSession::default()).unwrap();
        while let Some(event) = stream.next().await {
            if let MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                return report;
            }
        }
        panic!("missing report")
    }
    #[tokio::test]
    async fn numeric_checks_preserve_original_json_decimal_tokens() {
        let raw = r#"{"value":0.10000000000000000001,"items":[0.10000000000000000001],"large":18446744073709551617,"escaped\u002ekey":0.1}"#;
        for (predicate, success) in [
            ("eq", false),
            ("ne", true),
            ("gt", true),
            ("gte", true),
            ("lt", false),
            ("lte", false),
        ] {
            let report=raw_check(json!({"kind":"json","path":"$.value","predicate":predicate,"expected":{"to_decimal":"0.1"}}),raw).await;
            assert_eq!(
                report.outcome,
                if success {
                    k::RunOutcome::Succeeded
                } else {
                    k::RunOutcome::Failed
                },
                "{predicate}"
            );
        }
        for check in [
            json!({"kind":"json","path":"$.value","predicate":"in","expected":{"array":[{"to_decimal":"0.10000000000000000001"}]}}),
            json!({"kind":"json","path":"$.items[*]","predicate":"eq","expected":{"array":[{"to_decimal":"0.10000000000000000001"}]}}),
            json!({"kind":"jsonpath","path":"$.large","equals":{"to_int":"18446744073709551617"}}),
            json!({"kind":"json","path":"$['escaped.key']","predicate":"eq","expected":{"to_decimal":"0.1"}}),
        ] {
            assert_eq!(
                raw_check(check, raw).await.outcome,
                k::RunOutcome::Succeeded
            );
        }
        let report=raw_check(json!({"kind":"json","path":"$.value","predicate":"in","expected":{"array":[{"to_decimal":"0.1"}]}}),raw).await;
        assert_eq!(report.outcome, k::RunOutcome::Failed);
        let report = raw_check(
            json!({"kind":"json","path":"$","predicate":"eq","expected":{"to_decimal":"0.1"}}),
            "1e999999999",
        )
        .await;
        assert_eq!(report.failures[0].code, "HttpCheckEvaluation");
    }

    #[tokio::test]
    async fn all_json_predicates_keep_numeric_string_and_missing_distinctions() {
        let body =
            json!({"n":7,"id":"7","title":"écho","items":[{"x":null},{"x":9}],"dotted.key":true});
        let checks = json!([
            {"kind":"json","path":"$.n","predicate":"eq","expected":{"literal":7}},
            {"kind":"json","path":"$.id","predicate":"ne","expected":{"literal":7}},
            {"kind":"json","path":"$.n","predicate":"gt","expected":{"literal":6}},
            {"kind":"json","path":"$.n","predicate":"gte","expected":{"literal":7}},
            {"kind":"json","path":"$.n","predicate":"lt","expected":{"literal":8}},
            {"kind":"json","path":"$.n","predicate":"lte","expected":{"literal":7}},
            {"kind":"json","path":"$.n","predicate":"in","expected":{"literal":[1,7]}},
            {"kind":"json","path":"$.items[0].x","predicate":"exists"},
            {"kind":"json","path":"$.n","predicate":"not_null"},
            {"kind":"json","path":"$.title","predicate":"len","expected":{"literal":4}},
            {"kind":"json","path":"$.title","predicate":"matches","pattern":"^é[a-z]+$"},
            {"kind":"jsonpath","path":"$['dotted.key']","equals":{"literal":true}},
            {"kind":"jsonpath","path":"$.items[*].x","equals":{"literal":[null,9]}}
        ]);
        assert_eq!(
            run(doc(checks), body.clone()).await.outcome,
            k::RunOutcome::Succeeded
        );
        for check in [
            json!({"kind":"json","path":"$.absent","predicate":"exists"}),
            json!({"kind":"json","path":"$.items[0].x","predicate":"not_null"}),
            json!({"kind":"json","path":"$.id","predicate":"eq","expected":{"literal":7}}),
            json!({"kind":"json","path":"$.title","predicate":"matches","pattern":"^no$"}),
        ] {
            let report = run(doc(json!([check])), body.clone()).await;
            assert_eq!(report.outcome, k::RunOutcome::Failed);
            assert_eq!(report.failures[0].code, "HttpCheck");
        }
        for check in [
            json!({"kind":"json","path":"$.id","predicate":"gt","expected":{"literal":6}}),
            json!({"kind":"json","path":"$.n","predicate":"matches","pattern":"x"}),
        ] {
            assert_eq!(
                run(doc(json!([check])), body.clone()).await.failures[0].code,
                "HttpCheckEvaluation"
            );
        }
    }
    #[test]
    fn malformed_selectors_regex_and_operand_shapes_fail_before_io_without_leaking() {
        let invalid = doc(
            json!([{"kind":"json","path":"$","predicate":"eq","expected":{"input":"undeclared"}}]),
        );
        let problem = multi::parse_document(&invalid.to_string())
            .unwrap()
            .compile(&Default::default())
            .err()
            .unwrap();
        assert!(problem
            .diagnostics()
            .iter()
            .any(|d| d.location.field.ends_with("checks[0].expected")));
        for check in [
            json!({"kind":"json","path":"$..x","predicate":"exists"}),
            json!({"kind":"json","path":"$","predicate":"matches","pattern":"(?=synthetic-pattern)"}),
            json!({"kind":"json","path":"$","predicate":"matches","pattern":"x".repeat(4097)}),
            json!({"kind":"json","path":"$","predicate":"eq"}),
            json!({"kind":"json","path":"$","predicate":"exists","expected":{"literal":"synthetic-operand"}}),
        ] {
            let problem = multi::parse_document(&doc(json!([check])).to_string())
                .unwrap()
                .compile(&Default::default())
                .err()
                .unwrap();
            assert!(!problem.to_string().contains("synthetic"));
        }
    }
    #[tokio::test]
    async fn bounded_regex_and_wildcard_exports_remain_redacted() {
        let mut source = doc(
            json!([{"kind":"json","path":"$.token","predicate":"matches","pattern":"^synthetic-secret$"}]),
        );
        source["flow"]["steps"][0]["exports"] =
            json!([{"name":"values","path":"$.items[*].x","sensitive":true}]);
        source["flow"]["outputs"] =
            json!([{"name":"selected","value":{"step":"response","output":"values"}}]);
        let report = run(
            source,
            json!({"token":"synthetic-secret","items":[{"x":"synthetic-secret"}]}),
        )
        .await;
        assert_eq!(report.outcome, k::RunOutcome::Succeeded);
        assert!(report.outputs["selected"].is_sensitive());
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("synthetic-secret"));
        let report = run(
            doc(json!([{"kind":"json","path":"$","predicate":"matches","pattern":"(a+)+$"}])),
            json!(format!("{}!", "a".repeat(200_000))),
        )
        .await;
        assert_eq!(report.outcome, k::RunOutcome::Failed);
        assert_eq!(
            run(
                doc(json!([{"kind":"json","path":"$","predicate":"matches","pattern":"x"}])),
                json!("x".repeat(1_048_577))
            )
            .await
            .failures[0]
                .code,
            "HttpCheckEvaluation"
        );
    }
}
