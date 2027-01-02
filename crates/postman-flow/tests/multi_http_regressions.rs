#![cfg(feature = "http")]

use futures::StreamExt;
use postman_flow::{
    kernel::{self, FlowValue, RunOutcome},
    multi::{self, CompiledFlow, MultiEvent, MultiSession},
    HttpEvent,
};
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};

struct Reply(Value);
impl HttpTransport for Reply {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse::new(200, vec![], self.0.to_string()))
    }
}

#[tokio::test]
async fn http_originals_require_explicit_local_opt_in_and_debug_stays_sanitized() {
    let doc = flow(request(
        json!({"kind":"json", "value":{"literal":{"password":"local-SYNTH"}}}),
    ));
    for local in [false, true] {
        let mut events = multi::execute_document(
            compile(&doc).unwrap(),
            Reply(json!({"token":"local-SYNTH"})),
            MultiSession {
                retain_local_http_originals: local,
                ..Default::default()
            },
        )
        .unwrap();
        let mut count = 0;
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            assert!(!format!("{event:?}").contains("SYNTH"));
            if let MultiEvent::Http(
                HttpEvent::RequestPrepared { inspection, .. }
                | HttpEvent::ResponseReceived { inspection, .. },
            ) = event
            {
                count += 1;
                assert!(!inspection.json().unwrap().contains("SYNTH"));
                assert_eq!(inspection.original_json().is_some(), local);
                if local {
                    assert!(inspection.original_json().unwrap().contains("SYNTH"));
                }
            }
        }
        assert_eq!(count, 2);
    }
}

fn compile(doc: &Value) -> Result<CompiledFlow, multi::FlowProblem> {
    multi::parse_document(&doc.to_string())?.compile(&Default::default())
}

fn flow(step: Value) -> Value {
    json!({"schema_version": 2, "flow": {"name": "regression", "steps": [step]}})
}

fn request(body: Value) -> Value {
    json!({"kind": "http", "id": "send", "method": "POST", "url": "http://fixture.test", "body": body})
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn datasource_credentials_are_hidden_in_both_http_snapshots() {
    struct Echo;
    impl HttpTransport for Echo {
        async fn execute(
            &self,
            req: Request,
            _: RequestOptions,
        ) -> Result<HttpResponse, HttpError> {
            let postman_http::request::RequestBody::Json(body) = req.body else {
                panic!("expected a JSON request")
            };
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["message"],
                "db-SYNTH"
            );
            Ok(HttpResponse::new(
                200,
                vec![("X-Note".into(), "echo db-SYNTH".into())],
                r#"{"message":"db-\u0053YNTH","ok":42,"nested":{"db-SYNTH":"value"}}"#.into(),
            ))
        }
    }
    let sql = multi::DatasourceConfig::load(
        &[],
        &["db={dialect: postgres, url: 'postgres://reader:db-SYNTH@host.invalid/db'}".into()],
    )
    .unwrap()
    .runtime();
    let body = json!({"kind":"json","value":{"literal":{"message":"db-SYNTH","ok":42}}});
    let doc = flow(request(body));
    {
        let mut events = multi::execute_document(
            compile(&doc).unwrap(),
            Echo,
            MultiSession {
                sql: Some(sql.clone()),
                retain_local_http_originals: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut count = 0;
        while let Some(event) = events.next().await {
            let MultiEvent::Http(
                HttpEvent::RequestPrepared { inspection, .. }
                | HttpEvent::ResponseReceived { inspection, .. },
            ) = event.unwrap()
            else {
                continue;
            };
            count += 1;
            let value = inspection.value().unwrap();
            assert_eq!(value["body"]["value"]["message"], "[REDACTED]");
            assert_eq!(value["body"]["value"]["ok"], 42);
            assert!(!value.to_string().contains("SYNTH"));
            assert!(!inspection.json().unwrap().contains("SYNTH"));
            assert!(!format!("{inspection:?}").contains("SYNTH"));
            assert!(inspection.original_json().unwrap().contains("db-SYNTH"));
        }
        assert_eq!(count, 2);
    }
}

#[tokio::test]
async fn session_sensitivity_survives_requests_and_returns() {
    let doc = json!({"schema_version": 2, "flow": {
        "name": "sensitivity",
        "inputs": [{"name": "payload"}],
        "steps": [{"id": "send",
            "kind": "http", "method": "POST", "url": {"literal": "http://fixture.test"},
            "body": {"kind": "json", "value": {"input": "payload"}}
        }],
        "outputs": [{"name": "result", "value": {"input": "payload"}}]
    }});
    // Reusing a plan must not retain the previous session's sensitivity.
    let plan = compile(&doc).unwrap();
    for sensitive in [true, false] {
        let value = FlowValue::from("session-canary-12345");
        let mut session = MultiSession::default();
        session.inputs.insert(
            "payload".into(),
            if sensitive { value.sensitive() } else { value },
        );
        let mut events = multi::execute_document(plan.clone(), Reply(json!({})), session).unwrap();
        let mut finished = false;
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            if sensitive {
                assert!(!format!("{event:?}").contains("session-canary-12345"));
            }
            if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = event {
                assert_eq!(report.outcome, RunOutcome::Succeeded);
                let outputs = report.outputs;
                assert_eq!(outputs["result"].is_sensitive(), sensitive);
                assert_eq!(outputs["result"].to_json(), "session-canary-12345");
                finished = true;
            }
        }
        assert!(finished);
    }
}

#[tokio::test]
async fn jsonpath_compares_numbers_without_coercing_strings_or_losing_precision() {
    for (actual, expected, success) in [
        (json!(1.5), json!({"literal": 1.5}), true),
        (json!(1.5), json!({"calc": "1.5"}), true),
        (json!(2), json!({"calc": "2.0"}), true),
        (json!(1.5), json!({"literal": "1.5"}), false),
        (json!("1.5"), json!({"literal": 1.5}), false),
        (json!(1.5), json!({"literal": 1.6}), false),
        (json!(1.5), json!({"calc": "1.50000000000000000001"}), false),
        (
            json!({"values": [1.5, 2]}),
            json!({"object": {"values": {"array": [{"calc": "1.5"}, {"calc": "2"}]}}}),
            true,
        ),
        (
            json!({"values": ["1.5", 2]}),
            json!({"literal": {"values": [1.5, 2]}}),
            false,
        ),
    ] {
        let mut step = request(json!({"kind": "none"}));
        step["checks"] = json!([{"kind": "jsonpath", "path": "$", "equals": expected}]);
        let events = multi::execute_document(
            compile(&flow(step)).unwrap(),
            Reply(actual.clone()),
            MultiSession::default(),
        )
        .unwrap()
        .collect::<Vec<_>>()
        .await;
        let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) =
            events.last().unwrap().as_ref().unwrap()
        else {
            panic!("missing terminal report")
        };
        assert_eq!(
            report.outcome == RunOutcome::Succeeded,
            success,
            "actual={actual}, expected={expected}"
        );
    }
}

#[test]
fn constant_json_templates_are_checked_inline_and_in_catalogs() {
    let invalid = |doc: &Value, field: &str| {
        let diagnostics = compile(doc).err().unwrap().diagnostics();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "InvalidRequest");
        assert_eq!(diagnostics[0].location.field, field);
        assert!(!diagnostics[0].hint.is_empty());
    };
    for value in [
        json!({"literal": "{broken"}),
        json!({"concat": ["{", "broken"]}),
    ] {
        let doc = flow(request(json!({"kind": "json_template", "value": value})));
        invalid(&doc, "flow.steps[0].body.value");
        let mut catalog = flow(request(json!({"kind": "none"})));
        catalog["apis"] = json!({"unused": {"request": {
            "method": "POST", "url": "http://fixture.test",
            "body": {"kind": "json_template", "value": value}
        }}});
        invalid(&catalog, "apis.unused.request.body.value");
    }
    let mut doc =
        flow(json!({"kind": "http", "id": "send", "api": "post", "bindings": {"body": "{broken"}}));
    doc["apis"] = json!({"post": {"parameters": ["body"], "request": {
        "method": "POST", "url": "http://fixture.test",
        "body": {"kind": "json_template", "value": {"input": "body"}}
    }}});
    invalid(&doc, "flow.steps[0].bindings");
    doc["flow"]["steps"][0]["bindings"]["body"] = json!("{\"valid\":true}");
    compile(&doc).unwrap();
    doc["flow"]["inputs"] = json!([{"name": "runtime_body"}]);
    doc["flow"]["steps"][0]["bindings"]["body"] = json!({"input": "runtime_body"});
    compile(&doc).unwrap();
}

#[tokio::test]
async fn dynamic_json_templates_remain_runtime_checked() {
    let mut doc = flow(request(
        json!({"kind": "json_template", "value": {"input": "body"}}),
    ));
    doc["flow"]["inputs"] = json!([{"name": "body"}]);
    let plan = compile(&doc).unwrap();
    struct NoRequest;
    impl HttpTransport for NoRequest {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            panic!("invalid body reached transport")
        }
    }
    let mut session = MultiSession::default();
    session.inputs.insert("body".into(), "{broken".into());
    let events = multi::execute_document(plan, NoRequest, session)
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) =
        events.last().unwrap().as_ref().unwrap()
    else {
        panic!("missing terminal report")
    };
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "HttpRequest");
}

#[tokio::test]
async fn json_body_redaction_preserves_public_siblings_while_protecting_sensitive_fields_and_containers(
) {
    let inspect_request = |doc: Value, session: MultiSession| async move {
        let plan = compile(&doc).unwrap();
        let events = multi::execute_document(
            plan,
            Reply(json!({"page": 1, "echo_pw": "pw-SYNTH", "echo_tok": "tok-SYNTH"})),
            session,
        )
        .unwrap()
        .collect::<Vec<_>>()
        .await;
        let mut req = None;
        let mut resp = None;
        for event in events {
            match event.unwrap() {
                MultiEvent::Http(postman_flow::HttpEvent::RequestPrepared {
                    inspection, ..
                }) => req = inspection.value().cloned(),
                MultiEvent::Http(postman_flow::HttpEvent::ResponseReceived {
                    inspection, ..
                }) => resp = inspection.value().cloned(),
                _ => {}
            }
        }
        (req.unwrap(), resp.unwrap())
    };

    // 1. Sensitive key (`password`) and sensitive scalar input (`note`) redact their
    // values everywhere without tainting public sibling fields (`page: 1`).
    let mut mixed = flow(request(json!({
        "kind": "json",
        "value": {
            "object": {
                "page": {"literal": 1},
                "password": {"literal": "pw-SYNTH"},
                "note": {"input": "secret_token"}
            }
        }
    })));
    mixed["flow"]["inputs"] = json!([{"name": "secret_token", "sensitive": true}]);
    let mut mixed_session = MultiSession::default();
    mixed_session
        .inputs
        .insert("secret_token".into(), FlowValue::from("tok-SYNTH"));
    let (req, resp) = inspect_request(mixed, mixed_session).await;
    assert_eq!(req["body"]["value"]["page"], 1);
    assert_eq!(req["body"]["value"]["password"], "[REDACTED]");
    assert_eq!(req["body"]["value"]["note"], "[REDACTED]");
    assert_eq!(resp["body"]["value"]["page"], 1);
    assert_eq!(resp["body"]["value"]["echo_pw"], "[REDACTED]");
    assert_eq!(resp["body"]["value"]["echo_tok"], "[REDACTED]");

    // 2. An explicitly sensitive container input protects every leaf inside it.
    let mut container = flow(request(json!({
        "kind": "json",
        "value": {"input": "secret_payload"}
    })));
    container["flow"]["inputs"] = json!([{"name": "secret_payload", "sensitive": true}]);
    let mut container_session = MultiSession::default();
    container_session.inputs.insert(
        "secret_payload".into(),
        FlowValue::from_json(json!({"page": 1, "note": "pw-SYNTH"})),
    );
    let (req, resp) = inspect_request(container, container_session).await;
    assert_eq!(req["body"]["value"]["page"], "[REDACTED]");
    assert_eq!(req["body"]["value"]["note"], "[REDACTED]");
    assert_eq!(resp["body"]["value"]["page"], "[REDACTED]");
    assert_eq!(resp["body"]["value"]["echo_pw"], "[REDACTED]");
}
