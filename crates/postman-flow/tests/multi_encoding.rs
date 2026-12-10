use postman_flow::multi::{self, CompileOptions, DomainSet};
use serde_json::Value;

#[test]
fn conversions_round_trip_and_keep_schemas_closed_without_domains() {
    let source = include_str!("fixtures/encoding.flow.yml");
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let doc = multi::parse_document(source).unwrap();
        let summary = doc.summary();
        let yaml = multi::write_document_yaml(&doc).unwrap();
        let parsed = multi::parse_document(&yaml).unwrap();
        assert_eq!(parsed.summary(), summary);
        assert_eq!(multi::write_document_yaml(&parsed).unwrap(), yaml);
        assert!(
            jsonschema::validator_for(&multi::multi_flow_schema_json(domains))
                .unwrap()
                .is_valid(&yaml_serde::from_str::<Value>(&yaml).unwrap())
        );
        parsed
            .compile(&CompileOptions {
                domains,
                ..Default::default()
            })
            .unwrap();
    }
}

#[cfg(feature = "http")]
mod http {
    use super::*;
    use futures::StreamExt;
    use postman_flow::{
        kernel as k,
        multi::{MultiEvent, MultiSession},
    };
    use postman_http::{
        request::{Request, RequestOptions},
        HttpError, HttpResponse, HttpTransport,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<Request>>>);
    impl HttpTransport for Capture {
        async fn execute(&self, r: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            self.0.lock().unwrap().push(r);
            Ok(HttpResponse::new(200, vec![], "{}".into()))
        }
    }
    fn source(step: Value) -> Value {
        json!({"schema_version":2,"flow":{"name":"Encoding","steps":[step]}})
    }
    async fn execute(doc: Value, session: MultiSession) -> (k::RunReport, Vec<Request>, String) {
        let doc = multi::parse_document(&doc.to_string()).unwrap();
        let yaml = multi::write_document_yaml(&doc).unwrap();
        let wire: Value = yaml_serde::from_str(&yaml).unwrap();
        let validator =
            jsonschema::validator_for(&multi::multi_flow_schema_json(DomainSet::ALL)).unwrap();
        assert!(
            validator.is_valid(&wire),
            "{:?}",
            validator.iter_errors(&wire).next()
        );
        let transport = Capture::default();
        let mut events = multi::execute_document(
            doc.compile(&Default::default()).unwrap(),
            transport.clone(),
            session,
        )
        .unwrap();
        let mut report = None;
        let mut safe = String::new();
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            safe.push_str(&format!("{event:?}"));
            if let MultiEvent::Kernel(k::FlowEvent::FlowFinished { report: r }) = event {
                report = Some(r);
            }
        }
        let calls = std::mem::take(&mut *transport.0.lock().unwrap());
        (report.unwrap(), calls, safe)
    }
    fn request() -> Value {
        json!({"id":"send","kind":"http","method":"POST","url":"https://example.test/path?raw=%2f#anchor"})
    }
    #[tokio::test]
    async fn structured_query_and_form_encode_once_in_order_with_exact_bytes() {
        let mut step = request();
        step["query"] = json!([{"name":"q","value":"a +%&=/é~*"},{"name":"q","value":""},{"name":"","value":"%20"}]);
        step["body"] = json!({"kind":"url_encoded","fields":[{"name":"q","value":"a +%&=/é~*"},{"name":"q","value":""},{"name":"","value":{"literal":7}}]});
        let (report, calls, _) = execute(source(step), MultiSession::default()).await;
        assert_eq!(report.outcome, k::RunOutcome::Succeeded);
        assert_eq!(
            calls[0].url,
            "https://example.test/path?raw=%2f&q=a%20%2B%25%26%3D%2F%C3%A9~%2A&q=&=%2520#anchor"
        );
        assert_eq!(
            calls[0].body.as_text(),
            Some("q=a+%2B%25%26%3D%2F%C3%A9%7E*&q=&=7")
        );
        assert_eq!(
            calls[0]
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .collect::<Vec<_>>(),
            vec![&(
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into()
            )]
        );
        for (url, expected) in [
            (
                "https://example.test/path&",
                "https://example.test/path&?q=",
            ),
            ("https://example.test/?#f", "https://example.test/?q=#f"),
            ("https://example.test/?a=1&", "https://example.test/?a=1&q="),
        ] {
            let mut step = request();
            step["url"] = json!(url);
            step["query"] = json!([{"name":"q","value":""}]);
            assert_eq!(
                execute(source(step), MultiSession::default()).await.1[0].url,
                expected
            );
        }
    }
    #[tokio::test]
    async fn hmac_signs_encoded_query_and_body_and_preserves_explicit_content_type() {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut step = request();
        step["query"] = json!([{"name":"q","value":"a b"}]);
        step["body"] = json!({"kind":"url_encoded","fields":[{"name":"v","value":"+ &"}]});
        step["headers"] = json!([{"name":"content-type","value":"application/x-www-form-urlencoded; charset=utf-8"}]);
        step["auth"] = json!({"type":"hmac_sha256","secret":"synthetic-key"});
        let (_, calls, safe) = execute(source(step), MultiSession::default()).await;
        let mut mac = Hmac::<Sha256>::new_from_slice(b"synthetic-key").unwrap();
        mac.update(b"raw=%2f&q=a%20bv=%2B+%26");
        let signature = hex::encode(mac.finalize().into_bytes());
        assert_eq!(calls[0].url, "https://example.test/path?raw=%2f&q=a%20b");
        assert_eq!(
            calls[0].body.as_text().unwrap(),
            format!("v=%2B+%26&signature={signature}")
        );
        assert_eq!(
            calls[0]
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .count(),
            1
        );
        assert!(!safe.contains("synthetic-key") && !safe.contains(&signature));
    }
    #[tokio::test]
    async fn text_forms_stay_unchanged_and_invalid_scalar_fields_fail_before_io() {
        let mut step = request();
        step["body"] = json!({"kind":"url_encoded","value":"q=a%20b&v=%2B"});
        let (_, calls, _) = execute(source(step.clone()), MultiSession::default()).await;
        assert_eq!(calls[0].body.as_text(), Some("q=a%20b&v=%2B"));
        assert_eq!(calls[0].url, step["url"].as_str().unwrap());
        for value in [Value::Null, json!([]), json!({}), json!("x".repeat(4097))] {
            step["body"] =
                json!({"kind":"url_encoded","fields":[{"name":"field","value":{"literal":value}}]});
            let (report, calls, _) = execute(source(step.clone()), MultiSession::default()).await;
            assert_eq!(report.outcome, k::RunOutcome::Failed);
            assert!(calls.is_empty());
        }
        step["body"] = json!({"kind":"url_encoded","fields":[],"value":"x"});
        let wire = source(step);
        assert!(multi::parse_document(&wire.to_string())
            .unwrap()
            .compile(&Default::default())
            .is_err());
        assert!(
            !jsonschema::validator_for(&multi::multi_flow_schema_json(DomainSet::HTTP))
                .unwrap()
                .is_valid(&wire)
        );
    }
    #[tokio::test]
    async fn raw_and_transformed_credentials_remain_protected() {
        let raw = "synthetic value+%&=/é";
        let mut step = request();
        step["query"] = json!([{"name":"q","value":{"input":"credential"}}]);
        step["body"] =
            json!({"kind":"url_encoded","fields":[{"name":"v","value":{"input":"credential"}}]});
        let mut doc = source(step);
        doc["flow"]["inputs"] = json!([{"name":"credential","sensitive":true}]);
        let session = MultiSession {
            inputs: std::collections::BTreeMap::from([(
                "credential".into(),
                k::FlowValue::from(raw),
            )]),
            ..Default::default()
        };
        let (report, calls, safe) = execute(doc, session).await;
        assert_eq!(report.outcome, k::RunOutcome::Succeeded);
        for secret in [
            raw,
            "synthetic%20value%2B%25%26%3D%2F%C3%A9",
            "synthetic+value%2B%25%26%3D%2F%C3%A9",
        ] {
            assert!(!safe.contains(secret));
        }
        assert!(calls[0].url.contains("synthetic%20value"));
    }
    #[cfg(feature = "sql")]
    #[tokio::test]
    async fn sql_bigint_and_i128_cross_to_http_json_strings_without_rounding() {
        use postman_flow::sql;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("numbers.sqlite");
        rusqlite::Connection::open(&path).unwrap();
        let runtime = sql::SqlRuntime::new(std::collections::BTreeMap::from([(
            "db".into(),
            sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::default()),
        )]));
        let mut step = request();
        step["body"] = json!({"kind":"json","value":{"object":{"id":{"to_string":{"step":"number","output":"scalar"}},"wide":{"to_string":{"typed":{"sensitive":false,"value":{"type":"int","value":i128::MAX.to_string()}}}},"spelling":{"to_string":"00042"}}}});
        let doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},"flow":{"name":"Exact identifier","steps":[{"id":"number","kind":"sql","dialect":"sqlite","datasource":"db","sql":"SELECT 9223372036854775807"},step]}});
        let (report, calls, _) = execute(
            doc,
            MultiSession {
                sql: Some(runtime),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(report.outcome, k::RunOutcome::Succeeded);
        assert_eq!(
            serde_json::from_str::<Value>(calls[0].body.as_text().unwrap()).unwrap(),
            json!({"id":"9223372036854775807","wide":i128::MAX.to_string(),"spelling":"00042"})
        );
    }
}
