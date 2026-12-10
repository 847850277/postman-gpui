use futures::StreamExt;
use postman_flow::{kernel as k, multi as m};
use serde_json::{json, Value};
const SOURCE: &str = include_str!("fixtures/outcomes.flow.yml");

#[test]
fn classification_schema_and_normalized_yaml_are_shared_across_domain_subsets() {
    for domains in [
        m::DomainSet::NONE,
        m::DomainSet::HTTP,
        m::DomainSet::SQL,
        m::DomainSet::ALL,
    ] {
        let doc = m::parse_document(SOURCE).unwrap();
        let yaml = m::write_document_yaml(&doc).unwrap();
        let schema = m::multi_flow_schema_json(domains);
        let validator = jsonschema::validator_for(&schema).unwrap();
        let value: Value = yaml_serde::from_str(&yaml).unwrap();
        assert!(
            validator.is_valid(&value),
            "{:?}",
            validator.iter_errors(&value).next()
        );
        let again = m::parse_document(&yaml).unwrap();
        assert_eq!(m::write_document_yaml(&again).unwrap(), yaml);
        assert!(again.summary().steps[0].conditional);
        again
            .compile(&m::CompileOptions {
                domains,
                ..Default::default()
            })
            .unwrap();
        for invalid in [
            json!({"reason":"missing condition"}),
            json!({"condition":{"eq":[{"literal":1},{"literal":1}]},"reason":"ok","extra":true}),
        ] {
            let mut malformed = value.clone();
            malformed["flow"]["steps"][0]["precondition"] = invalid;
            assert!(!validator.is_valid(&malformed));
            assert!(m::parse_document(&malformed.to_string()).is_err());
        }
    }
}

#[test]
fn invalid_references_catch_all_and_aliases_are_rejected_with_safe_diagnostics() {
    let source: Value = yaml_serde::from_str(SOURCE).unwrap();
    for change in [
        json!({"expected":{"code":"AssertionFailed","assertions":["missing"]},"reference":"#123","reason":"synthetic-private-text"}),
        json!({"expected":{"code":"AssertionFailed","assertions":[]},"reference":"#123","reason":"synthetic-private-text"}),
    ] {
        let mut doc = source.clone();
        doc["flow"]["steps"][0]["steps"][0]["known_issue"] = change;
        let errors = m::parse_document(&doc.to_string())
            .unwrap()
            .compile(&Default::default())
            .err()
            .unwrap();
        assert!(!format!("{errors:?}").contains("synthetic-private-text"));
        assert!(format!("{errors:?}").contains("InvalidClassification"));
    }
    let mut doc = source;
    doc["flow"]["steps"][0]["steps"][0]["xfail"] = json!(true);
    assert!(m::parse_document(&doc.to_string()).is_err());
}

#[tokio::test]
async fn pure_classifications_execute_without_initializing_http() {
    for (ready, actual, outcome, count) in [
        (false, 1, k::RunOutcome::Blocked, "blocked"),
        (true, 1, k::RunOutcome::Succeeded, "xfail"),
        (true, 2, k::RunOutcome::Succeeded, "xpass"),
    ] {
        let plan = m::parse_document(SOURCE)
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        let session = m::MultiSession {
            inputs: std::collections::BTreeMap::from([
                ("ready".into(), k::FlowValue::from(ready)),
                ("actual".into(), k::FlowValue::from(actual as i128)),
            ]),
            ..Default::default()
        };
        #[cfg(feature = "http")]
        let client = postman_request::LazyRequestClient::new("flow-test");
        #[cfg(feature = "http")]
        let mut stream = m::execute_document(plan, client.clone(), session).unwrap();
        #[cfg(not(feature = "http"))]
        let mut stream = m::execute_document(plan, session).unwrap();
        let mut finished = false;
        while let Some(event) = stream.next().await {
            if let m::MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                assert_eq!(report.outcome, outcome);
                assert_eq!(
                    serde_json::to_value(&report.outcomes).unwrap()["counts"][count],
                    1
                );
                finished = true;
            }
        }
        assert!(finished);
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
    #[derive(Clone)]
    struct Reply(Result<HttpResponse, HttpError>);
    impl HttpTransport for Reply {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            self.0.clone()
        }
    }
    async fn report(step: Value, response: Result<HttpResponse, HttpError>) -> k::RunReport {
        let doc = json!({"schema_version":2,"flow":{"name":"Response contract","steps":[step]}});
        let plan = m::parse_document(&doc.to_string())
            .unwrap()
            .compile(&Default::default())
            .unwrap();
        let mut events = m::execute_document(plan, Reply(response), Default::default()).unwrap();
        while let Some(event) = events.next().await {
            if let m::MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                return report;
            }
        }
        panic!("missing report")
    }
    #[tokio::test]
    async fn only_exact_response_assertions_match_and_operational_failures_remain_failures() {
        let base = json!({"id":"response","kind":"http","method":"GET","url":"https://example.test/", "checks":[{"kind":"status","equals":200},{"kind":"body_contains","equals":"ok"}],
            "known_issue":{"reference":"#123","reason":"Tracked response mismatch","expected":{"code":"HttpCheck","assertions":["checks[0]"]}}});
        for (status, body, expected) in [
            (400, "ok", k::StepClassificationKind::Xfail),
            (200, "ok", k::StepClassificationKind::Xpass),
            (400, "bad", k::StepClassificationKind::Failed),
            (200, "bad", k::StepClassificationKind::Failed),
        ] {
            let r = report(
                base.clone(),
                Ok(HttpResponse::new(status, vec![], body.into())),
            )
            .await;
            assert_eq!(r.outcomes.unwrap().steps[0].outcome, expected);
        }
        let r = report(base.clone(), Err(HttpError::Cancelled)).await;
        assert_eq!(r.outcome, k::RunOutcome::Cancelled);
        assert!(r.outcomes.unwrap().steps[0].known_issue.is_none());
        let mut missing_export = base.clone();
        missing_export["exports"] = json!([{"name":"required","path":"$.missing"}]);
        let r = report(
            missing_export,
            Ok(HttpResponse::new(400, vec![], "ok".into())),
        )
        .await;
        assert_eq!(r.outcome, k::RunOutcome::Failed);
        assert_eq!(
            r.outcomes.unwrap().steps[0]
                .known_issue
                .as_ref()
                .unwrap()
                .outcome,
            k::ExpectationOutcome::Unmatched
        );
        let mut blocked = base;
        blocked["precondition"] = json!({"condition":{"eq":[{"literal":false},{"literal":true}]},"reason":"Sample missing"});
        let r = report(blocked, Err(HttpError::Cancelled)).await;
        assert_eq!(r.outcome, k::RunOutcome::Blocked);
        assert!(r.failures.is_empty());
    }
}
