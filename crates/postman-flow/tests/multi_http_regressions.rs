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
    // The private keys themselves must disappear, including echoed keys.
    assert_eq!(req["body"]["value"], "[REDACTED]");
    assert_eq!(resp["body"]["value"], "[REDACTED]");
}

async fn previews(doc: Value, response: Value) -> (Value, Value) {
    let mut run =
        multi::execute_document(compile(&doc).unwrap(), Reply(response), Default::default())
            .unwrap();
    let mut request = None;
    let mut response = None;
    while let Some(event) = run.next().await {
        let event = event.unwrap();
        assert!(!format!("{event:?}").contains("CANARY"));
        let (slot, inspection) = match event {
            MultiEvent::Http(HttpEvent::RequestPrepared { inspection, .. }) => {
                (&mut request, inspection)
            }
            MultiEvent::Http(HttpEvent::ResponseReceived { inspection, .. }) => {
                (&mut response, inspection)
            }
            _ => continue,
        };
        assert!(!inspection.json().unwrap().contains("CANARY"));
        assert!(!inspection
            .redacted_paths()
            .iter()
            .any(|p| p.contains("CANARY")));
        *slot = inspection.value().cloned();
    }
    (request.unwrap(), response.unwrap())
}

#[tokio::test]
async fn typed_inputs_retain_whole_or_mixed_privacy_after_yaml_round_trip() {
    let mixed = FlowValue::from_json(json!([{"page":1, "password":"pw-CANARY"}]));
    for input in [mixed.clone(), mixed.sensitive()] {
        let mut doc = flow(request(json!({"kind":"json","value":{"input":"payload"}})));
        doc["flow"]["inputs"] =
            json!([{"name":"payload","default":{"typed":input.to_typed_json()}}]);
        let parsed = multi::parse_document(&doc.to_string()).unwrap();
        let yaml = multi::write_document_yaml(&parsed).unwrap();
        let doc: Value = yaml_serde::from_str(&yaml).unwrap();
        let (request, response) = previews(doc, json!({"public":1,"echo":"pw-CANARY"})).await;
        let entry = &request["body"]["value"][0];
        if input.is_whole_sensitive() {
            assert_eq!(entry, "[REDACTED]");
            assert_eq!(response["body"]["value"]["public"], "[REDACTED]");
        } else {
            assert_eq!(entry, &json!({"page":1,"password":"[REDACTED]"}));
            assert_eq!(response["body"]["value"]["public"], 1);
        }
    }
}

#[tokio::test]
async fn private_keys_and_their_aliases_are_absent_from_http_events_and_exports() {
    let mut doc = flow(request(json!({"kind":"json","value":{"input":"payload"}})));
    doc["flow"]["inputs"] = json!([{
        "name":"payload","sensitive":true,"default":[{"key/~CANARY":{"inner-CANARY":"v-CANARY"}}]
    }]);
    doc["flow"]["steps"][0]["exports"] = json!([{"name":"alias","path":"$.alias"}]);
    let (req, resp) = previews(
        doc,
        json!({"alias":"key/~CANARY","copy":[{"inner-CANARY":"public"}]}),
    )
    .await;
    assert_eq!(req["body"]["value"][0], "[REDACTED]");
    assert_eq!(
        resp["body"]["value"],
        json!({"alias":"[REDACTED]","copy":["[REDACTED]"]})
    );
}

#[tokio::test]
async fn mixed_url_and_body_interpolations_keep_public_fields_visible() {
    for kind in ["json_template", "raw", "url_encoded"] {
        let form = kind == "url_encoded";
        let parts = if form {
            json!(["page=1&note=", {"input":"encoded_token"}])
        } else {
            json!([r#"{"page":1,"note":""#, {"input":"token"}, r#""}"#])
        };
        let mut step = request(json!({"kind":kind, "value":{"concat":parts}}));
        step["url"] = json!({"concat":["https://example.test/?page=1&token=",{"input":"token"}]});
        let mut doc = flow(step);
        doc["flow"]["inputs"] = json!([
            {"name":"token","default":"CANARY"},
            {"name":"encoded_token","default":"%45NCODED"}
        ]);
        let echo = if form { "ENCODED" } else { "CANARY" };
        let (req, resp) = previews(doc, json!({"page":1,"id":"order-132","echo":echo})).await;
        assert_eq!(req["query"], json!([{"page":"1"},{"token":"[REDACTED]"}]));
        let body = if form {
            json!([{"page":"1"},{"note":"[REDACTED]"}])
        } else {
            json!({"page":1,"note":"[REDACTED]"})
        };
        assert_eq!(req["body"]["value"], body);
        assert_eq!(
            resp["body"]["value"],
            json!({"page":1,"id":"order-132","echo":"[REDACTED]"})
        );
    }
}

#[tokio::test]
async fn decomposed_sensitive_text_and_structured_credentials_protect_neutral_echoes() {
    for (kind, text) in [
        ("raw", r#"{"note":"CANARY"}"#),
        ("json_template", r#"{"note":"CANARY"}"#),
        ("url_encoded", "field=%43ANARY"),
        ("raw", "field=%43ANARY"),
        ("url", "https://example.test/CANARY?field=%43ANARY"),
    ] {
        let mut step = request(json!({"kind":"none"}));
        if kind == "url" {
            step["url"] = json!({"input":"private"});
        } else {
            step["body"] = json!({"kind":kind, "value":{"input":"private"}});
            if kind == "raw" && text.starts_with("field") {
                step["headers"] =
                    json!([{"name":"Content-Type","value":"application/x-www-form-urlencoded"}]);
            }
        }
        let mut doc = flow(step);
        doc["flow"]["inputs"] = json!([{"name":"private","default":text,"sensitive":true}]);
        let (_, resp) = previews(doc, json!({"echo":"CANARY","public":"visible"})).await;
        assert_eq!(
            resp["body"]["value"],
            json!({"echo":"[REDACTED]","public":"visible"}),
            "{kind}"
        );
    }
    let mut step = request(json!({"kind":"none"}));
    step["headers"] = json!([{"name":"X-Custom","value":{"object":{
        "authorization":"Bearer auth-CANARY","cookie":"id=cookie-CANARY","page":{"literal":1}
    }}}]);
    let (_, resp) = previews(
        flow(step),
        json!({"a":"auth-CANARY","b":"cookie-CANARY","page":1}),
    )
    .await;
    assert_eq!(
        resp["body"]["value"],
        json!({"a":"[REDACTED]","b":"[REDACTED]","page":1})
    );
}

#[tokio::test]
async fn flow_finished_event_masks_final_bearer_token_aliases_for_debug_consumers() {
    let doc = json!({
        "schema_version": 2,
        "flow": {
            "name": "Final bearer alias",
            "inputs": [{"name": "raw", "default": "BEARER-CANARY"}],
            "steps": [request(json!({"kind": "none"}))],
            "outputs": [
                {"name": "other", "value": {"input": "raw"}},
                {"name": "authorization", "value": {"concat": ["Bearer ", {"input": "raw"}]}},
                {"name": "public", "value": {"literal": "visible"}}
            ]
        }
    });
    let plan = compile(&doc).unwrap();
    let events = multi::execute_document(plan, Reply(json!({})), MultiSession::default())
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    let finished = events.last().unwrap().as_ref().unwrap();
    assert!(!format!("{finished:?}").contains("BEARER-CANARY"));
    let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = finished else {
        panic!("missing FlowFinished");
    };
    assert!(report.outputs["authorization"].is_sensitive());
    assert!(report.outputs["other"].is_sensitive());
    assert!(!report.outputs["public"].is_sensitive());
}

#[tokio::test]
async fn mixed_interpolation_masks_decoded_percent_and_json_fragments_without_tainting_public_fields(
) {
    // 1. Percent-encoded secret embedded with a literal prefix in form & URL query.
    let mut form_step = request(json!({
        "kind": "url_encoded",
        "value": {"concat": ["page=1&note=prefix-", {"input": "encoded_token"}]}
    }));
    form_step["url"] = json!({
        "concat": ["https://example.test/?page=1&note=prefix-", {"input": "encoded_token"}]
    });
    let mut form_doc = flow(form_step);
    form_doc["flow"]["inputs"] = json!([
        {"name": "encoded_token", "default": "%43ANARY", "sensitive": true}
    ]);
    let (req, resp) = previews(
        form_doc,
        json!({"page": 1, "id": "order-132", "prefixed": "prefix-CANARY", "bare": "CANARY"}),
    )
    .await;
    assert_eq!(req["query"], json!([{"page": "1"}, {"note": "[REDACTED]"}]));
    assert_eq!(
        req["body"]["value"],
        json!([{"page": "1"}, {"note": "[REDACTED]"}])
    );
    assert_eq!(
        resp["body"]["value"],
        json!({"page": 1, "id": "order-132", "prefixed": "[REDACTED]", "bare": "[REDACTED]"})
    );

    // 2. Embedded private JSON object fragment in a mixed json_template body.
    let json_step = request(json!({
        "kind": "json_template",
        "value": {"concat": [r#"{"page":1,"data":"#, {"input": "frag"}, "}"]}
    }));
    let mut json_doc = flow(json_step);
    json_doc["flow"]["inputs"] = json!([
        {"name": "frag", "default": r#"{"nested":"FRAG-CANARY"}"#, "sensitive": true}
    ]);
    let (req, resp) = previews(
        json_doc,
        json!({"page": 1, "id": "order-132", "echo": "FRAG-CANARY"}),
    )
    .await;
    assert_eq!(req["body"]["value"]["page"], 1);
    assert_eq!(req["body"]["value"]["data"], "[REDACTED]");
    assert_eq!(
        resp["body"]["value"],
        json!({"page": 1, "id": "order-132", "echo": "[REDACTED]"})
    );
}
