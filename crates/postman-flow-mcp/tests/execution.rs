use postman_flow::DomainSet;
use postman_flow_mcp::*;
use postman_http::{
    request::{HttpMethod, MultipartPart, RedirectPolicy, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use rmcp::{handler::server::wrapper::Parameters, ServerHandler};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Script(Arc<Mutex<Exchanges>>);
#[derive(Default)]
struct Exchanges {
    calls: Vec<(Request, RequestOptions)>,
    responses: VecDeque<HttpResponse>,
}
impl Script {
    fn returning(responses: Vec<HttpResponse>) -> Self {
        Self(Arc::new(Mutex::new(Exchanges {
            responses: responses.into(),
            calls: vec![],
        })))
    }
    fn calls(&self) -> usize {
        self.0.lock().unwrap().calls.len()
    }
}
impl HttpTransport for Script {
    async fn execute(&self, r: Request, o: RequestOptions) -> Result<HttpResponse, HttpError> {
        let mut state = self.0.lock().unwrap();
        state.calls.push((r, o));
        Ok(state
            .responses
            .pop_front()
            .expect("unexpected inner HTTP call"))
    }
}
fn policy_file(root: &Path, value: &Value) -> std::path::PathBuf {
    let file = root.join("host.yml");
    fs::write(&file, serde_json::to_string(value).unwrap()).unwrap();
    file
}
fn configured(root: &Path, policy: &Value) -> FlowMcpServer {
    FlowMcpServer::with_config(FlowMcpConfig {
        root: root.into(),
        enable_run: true,
        policy: Some(policy_file(root, policy)),
        ..Default::default()
    })
    .unwrap()
}
fn args(value: Value) -> RunFlowArguments {
    serde_json::from_value(value).unwrap()
}
fn draft(steps: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"controlled","steps":steps}})
}
fn http(url: &str) -> Value {
    json!({"kind":"http","id":"fetch","method":"GET","url":url})
}
fn redirect(location: &str) -> HttpResponse {
    HttpResponse::new(
        302,
        vec![("Location".into(), location.into())],
        String::new(),
    )
}

#[test]
fn instructions_report_effective_limits_without_disclosing_host_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(temp.path(), Some(17)).unwrap();
    let guide = server.get_info().instructions.unwrap();
    assert!(guide.contains("run is enabled"));
    assert!(guide.contains("17 step definitions"));
    assert!(guide.contains("Run timeout 30000 ms"));
    assert!(guide.contains("SQL execution requires host datasource connections"));
    if cfg!(feature = "http-client") {
        assert!(guide.contains("HTTP and HTTPS URLs"));
        assert!(guide.contains("10000 ms"));
    }

    let server = configured(
        temp.path(),
        &json!({
            "http_allowlist":[{"schemes":["https"],"host":"internal.test"}],
            "budgets":{"max_request_timeout_ms":1234}
        }),
    );
    let guide = server.get_info().instructions.unwrap();
    assert!(!guide.contains("internal.test"));
    assert!(!guide.contains(temp.path().to_str().unwrap()));
    if cfg!(feature = "http-client") {
        assert!(guide.contains("1234 ms"));
    } else {
        assert!(guide.contains("HTTP execution is unavailable"));
    }
}

#[tokio::test]
async fn disabled_gate_precedes_source_io_and_policy_is_host_only() {
    let temp = tempfile::tempdir().unwrap();
    for policy in [
        None,
        Some(policy_file(temp.path(), &json!({"domains":["http"]}))),
    ] {
        let server = FlowMcpServer::with_config(FlowMcpConfig {
            root: temp.path().into(),
            enable_run: false,
            policy,
            ..Default::default()
        })
        .unwrap();
        assert!(server
            .get_info()
            .instructions
            .unwrap()
            .contains("run is disabled"));
        let result = server
            .run(Parameters(args(json!({"path":"../missing.flow.yaml"}))))
            .await;
        assert!(result.err().unwrap().contains("execution disabled"));
        let script = Script::default();
        let doc = draft(json!([http("https://example.test/")]));
        assert!(server
            .run_with_transport(args(json!({"document":doc})), script.clone())
            .await
            .is_err());
        assert_eq!(script.calls(), 0);
    }
    for bad in [
        json!({"enable_run":true}),
        json!({"policy":"host.yml"}),
        json!({"http_allowlist":[]}),
        json!({"datasources":{"db":{"url":"canary"}}}),
    ] {
        let mut arg = json!({"yaml":"schema_version: 2"});
        arg.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(serde_json::from_value::<RunFlowArguments>(arg).is_err());
    }
    for invalid in [
        json!({"http_allowlist":[{"schemes":["https"],"host":"*.test"}]}),
        json!({"http_allowlist":[{"schemes":[],"host":"ok.test"}]}),
        json!({"http_allowlist":[{"schemes":["file"],"host":"ok.test"}]}),
        json!({"http_allowlist":[{"schemes":["https"],"host":"user@ok.test"}]}),
        json!({"http_allowlist":[{"schemes":["https"],"host":""}]}),
        json!({"budgets":{"max_request_timeout_ms":0}}),
        json!({"budgets":{"run_timeout_ms":0}}),
        json!({"budgets":{"max_steps":0}}),
        json!({"budgets":{"misc":12}}),
        json!({"unexpected_secret":"private-canary"}),
        json!({"datasources":{"db":{"dialect":"sqlite","path":"x","write_policy":{"delete":true}}}}),
    ] {
        let result = HostSecurityPolicy::load(&policy_file(temp.path(), &invalid));
        assert!(!result.unwrap_err().contains("private-canary"));
    }
}

#[tokio::test]
async fn mcp_preserves_json_input_types_and_rejects_undeclared_names() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let doc = json!({
        "schema_version": 2,
        "flow": {
            "name": "inputs",
            "inputs": [{"name":"code"}, {"name":"quantity"}],
            "steps": [{"kind":"iteration_outcome","id":"state"}],
            "outputs": [
                {"name":"code","value":{"input":"code"}},
                {"name":"quantity","value":{"input":"quantity"}}
            ]
        }
    });
    let run = server
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"code":"123","quantity":42}})),
            Script::default(),
        )
        .await
        .unwrap();
    assert_eq!(run.outputs["code"], "123");
    assert_eq!(run.outputs["quantity"], 42);
    // The CLI accepts inputs for other files in a suite. MCP runs one document.
    let error = server
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"other_flow":1}})),
            Script::default(),
        )
        .await
        .unwrap_err();
    assert!(error.contains("undeclared"));
}

#[tokio::test]
async fn default_http_runs_with_bounds_and_explicit_policy_still_restricts_it() {
    let temp = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(temp.path(), None).unwrap();
    let script = Script::returning(vec![
        HttpResponse::success("{}".into()),
        HttpResponse::success("{}".into()),
    ]);
    let mut second = http("https://app.test/b");
    second["id"] = json!("second");
    let doc = draft(json!([http("http://localhost:8080/a"), second]));
    let result = server
        .run_with_transport(args(json!({"document":doc})), script.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(script.calls(), 2);
    assert!(script
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .all(|(_, options)| options.timeout_ms == Some(10_000)));

    let restricted = configured(temp.path(), &json!({}));
    let result = restricted
        .run_with_transport(args(json!({"document":doc})), script.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "failed");
    assert_eq!(script.calls(), 2);
}

#[tokio::test]
async fn datasources_enable_sql_without_policy_and_metadata_alone_stays_offline() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let file = temp.path().join("datasources.yml");
    let config = FlowMcpConfig {
        root,
        datasources: vec![file.clone()],
        ..Default::default()
    };
    let sql = json!({"id":"q","kind":"sql","dialect":"sqlite","datasource":"db","sql":"SELECT answer FROM t"});
    let mut doc = draft(json!([http("https://example.test/"), sql]));
    doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
    doc["flow"]["outputs"] = json!([{"name":"answer","value":{"step":"q","output":"scalar"}}]);
    fs::write(&file, "datasources: {db: {dialect: sqlite}}").unwrap();
    for server in [
        FlowMcpServer::new(&config.root, None).unwrap(),
        FlowMcpServer::with_config(config.clone()).unwrap(),
    ] {
        let input = args(json!({"document":doc}));
        assert!(server.check(Parameters(input.source)).unwrap().0.valid);
        let script = Script::default();
        let error = server
            .run_with_transport(args(json!({"document":doc})), script.clone())
            .await
            .err()
            .unwrap();
        assert!(error.contains("datasource") || error.contains("Datasource"));
        assert_eq!(script.calls(), 0);
    }
    let db = Connection::open(temp.path().join("private.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE t(answer INTEGER); INSERT INTO t VALUES (42)")
        .unwrap();
    fs::write(
        &file,
        "datasources: {db: {dialect: sqlite, path: private.sqlite}}",
    )
    .unwrap();
    let server = FlowMcpServer::with_config(config.clone()).unwrap();
    let guide = server.get_info().instructions.unwrap();
    assert!(guide.contains("SQL can run"));
    assert!(!guide.contains("private.sqlite"));
    let script = Script::returning(vec![HttpResponse::success("{}".into())]);
    let out = server
        .run_with_transport(args(json!({"document":doc})), script)
        .await
        .unwrap();
    assert_eq!(out.outcome, "succeeded");
    assert_eq!(out.outputs["answer"], 42);

    let restricted = FlowMcpConfig {
        policy: Some(policy_file(temp.path(), &json!({}))),
        ..config.clone()
    };
    assert!(FlowMcpServer::with_config(restricted).is_err());
    fs::write(
        &file,
        "datasources: {db: {dialect: sqlite, path: private.sqlite, write_policy: {insert: true}}}",
    )
    .unwrap();
    assert!(FlowMcpServer::with_config(config).is_err());
}

#[tokio::test]
async fn target_guards_run_before_each_exchange_and_clamp_request_options() {
    let temp = tempfile::tempdir().unwrap();
    let policy = json!({"http_allowlist":[{"host":"OK.test","schemes":["https"],"allow_redirects":true},{"host":"other.test","schemes":["https"],"ports":[8443]}],"budgets":{"max_request_timeout_ms":85}});
    let policy = Arc::new(HostSecurityPolicy::load(&policy_file(temp.path(), &policy)).unwrap());
    let script = Script::returning(vec![
        redirect("https://denied.test/path"),
        redirect("https://other.test:8443/next"),
        HttpResponse::success("{}".into()),
        redirect("/local"),
        redirect("/local"),
        redirect("/local"),
    ]);
    let t = PolicyHttpTransport::new(script.clone(), policy);
    let initial = "https://OK.TEST/start";
    for raw in [
        "garbage",
        "http://ok.test/",
        "https://unlisted.test/",
        "https://ok.test:444/",
        "https://other.test/",
        "https://user@ok.test/",
        "https://user:p@ok.test/",
        "https://@ok.test/",
        "file:///private",
    ] {
        assert!(
            t.execute(Request::new("GET", raw), Default::default())
                .await
                .is_err(),
            "{raw}"
        );
    }
    for body in [
        RequestBody::File("file-canary".into()),
        RequestBody::Multipart(vec![MultipartPart::file("part", "file-canary")]),
    ] {
        let mut r = Request::new("POST", initial);
        r.body = body;
        assert!(t.execute(r, Default::default()).await.is_err());
    }
    let mut r = Request::new("GET", initial);
    r.add_header("Host", "denied.test");
    assert!(t.execute(r, Default::default()).await.is_err());
    assert_eq!(script.calls(), 0);
    assert!(t
        .execute(Request::new("GET", initial), Default::default())
        .await
        .is_err());
    assert_eq!(script.calls(), 1);
    let mut r = Request::new("POST", initial);
    r.add_header("AUTHORIZATION", "private-canary");
    r.add_header("Cookie", "private-canary");
    r.add_header("X-Api-Key", "private-canary");
    r.add_header("Accept", "application/json");
    r.body = RequestBody::Raw("payload".into());
    let response = t
        .execute(
            r,
            RequestOptions {
                timeout_ms: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(response.redirect_chain.len(), 2);
    {
        let state = script.0.lock().unwrap();
        let (r, options) = &state.calls[2];
        assert_eq!(r.url, "https://other.test:8443/next");
        assert_eq!(r.method, HttpMethod::GET);
        assert!(r.body.is_none());
        assert_eq!(r.headers, [("Accept".into(), "application/json".into())]);
        assert_eq!(options.timeout_ms, Some(85));
        assert!(state
            .calls
            .iter()
            .all(|(_, o)| o.redirect_policy == RedirectPolicy::DoNotFollow));
    }
    for (url, options) in [
        (
            initial,
            RequestOptions {
                redirect_policy: RedirectPolicy::DoNotFollow,
                ..Default::default()
            },
        ),
        ("https://other.test:8443/", Default::default()),
    ] {
        assert_eq!(
            t.execute(Request::new("GET", url), options)
                .await
                .unwrap()
                .status,
            302
        );
    }
    assert!(matches!(
        t.execute(
            Request::new("GET", initial),
            RequestOptions {
                max_redirect_hops: 0,
                ..Default::default()
            }
        )
        .await,
        Err(HttpError::RedirectLimitExceeded { .. })
    ));
    assert_eq!(script.calls(), 6);
    let empty = Arc::new(HostSecurityPolicy::load(&policy_file(temp.path(), &json!({}))).unwrap());
    assert!(PolicyHttpTransport::new(Script::default(), empty)
        .execute(Request::new("GET", initial), Default::default())
        .await
        .is_err());
}

#[tokio::test]
async fn get_checks_and_execution_share_the_typed_kernel() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(temp.path(), &json!({}));
    let mut doc = draft(json!([{"id":"state","kind":"iteration_outcome"}]));
    doc["flow"]["inputs"] = json!([{"name":"private","sensitive":true,"default":{"public":false,"value":"SYNTHETIC_SECRET_289"}}]);
    doc["flow"]["outputs"] = json!([
        {"name":"selected","value":{"get":{"value":{"literal":{"items":[null,42]}},"path":["items",1]}}},
        {"name":"private_field","value":{"get":{"value":{"input":"private"},"path":["public"]}}}
    ]);
    let checked = server
        .check(Parameters(FlowSource {
            yaml: Some(doc.to_string()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(checked.valid);
    let mock = Script::default();
    let result = server
        .run_with_transport(args(json!({"document":doc})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["selected"], 42);
    assert_eq!(result.outputs["private_field"], "[REDACTED]");
    assert!(result.redacted_outputs.contains(&"private_field".into()));
    assert_eq!(mock.calls(), 0);
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("SYNTHETIC_SECRET_289"));
    doc["flow"]["outputs"][0]["value"]["get"]["path"] = json!(["INDEX"]);
    for number in ["-1", "0.99999999999999999", "-1e-400"] {
        let source = doc.to_string().replace("\"INDEX\"", number);
        let invalid = server
            .check(Parameters(FlowSource {
                yaml: Some(source.clone()),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert!(!invalid.valid);
        assert_eq!(invalid.diagnostics[0].code, "InvalidGetPath");
        assert!(invalid.diagnostics[0]
            .location
            .field
            .ends_with("get.path[0]"));
        assert!(server
            .run_with_transport(args(json!({"yaml":source})), mock.clone())
            .await
            .unwrap_err()
            .contains("InvalidGetPath"));
    }
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn compiled_cross_domain_flow_returns_public_values_and_redacts_echoed_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("private-db.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE accounts(id INTEGER, label TEXT);INSERT INTO accounts VALUES (7,'Ada')",
    )
    .unwrap();
    let server = configured(
        temp.path(),
        &json!({"http_allowlist":[{"host":"api.test","schemes":["https"]}],"datasources":{"accounts":{"dialect":"sqlite","path":"private-db.sqlite"}}}),
    );
    let yaml = r#"
schema_version: 2
datasources: {accounts: {dialect: sqlite}}
flow:
  name: Verify
  inputs: [{name: key, sensitive: true}]
  steps:
    - id: fetch
      kind: http
      method: GET
      url: 'https://api.test/'
      headers: [{name: Authorization, value: 'Bearer header-canary'}]
      exports: [{name: id, path: $.id}, {name: alias, path: $.echo}]
    - id: read
      kind: sql
      datasource: accounts
      dialect: sqlite
      sql: SELECT label FROM accounts WHERE id = :id
      params: {id: {step: fetch, output: id}}
      assertions: [{actual: {kind: row_count}, predicate: eq, expected: {literal: 1}}]
    - id: sign
      kind: http
      method: GET
      url: 'https://api.test/sign'
      auth: {type: hmac_sha256, secret: {input: key}}
  outputs:
    - {name: label, value: {step: read, output: scalar}}
    - {name: echoed, value: {step: fetch, output: alias}}
    - {name: signed_by, value: {input: key}}
    - {name: header_echo, value: header-canary}
"#;
    let mock = Script::returning(vec![
        HttpResponse::new(
            200,
            vec![("Set-Cookie".into(), "sid=cookie-canary; HttpOnly".into())],
            r#"{"id":7,"echo":"cookie-canary"}"#.into(),
        ),
        HttpResponse::success("{}".into()),
    ]);
    let result = server
        .run_with_transport(
            args(json!({"yaml":yaml,"inputs":{"key":"hmac-canary"}})),
            mock.clone(),
        )
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.steps.len(), 3);
    assert_eq!(result.outputs["label"], "Ada");
    for key in ["echoed", "signed_by", "header_echo"] {
        assert_eq!(result.outputs[key], "[REDACTED]");
        assert!(result.redacted_outputs.contains(&key.into()));
    }
    let wire = serde_json::to_string(&result).unwrap();
    for secret in [
        "hmac-canary",
        "header-canary",
        "cookie-canary",
        "private-db.sqlite",
    ] {
        assert!(!wire.contains(secret));
    }
    assert_eq!(mock.calls(), 2);
    assert!(mock.0.lock().unwrap().calls[1].0.url.contains("signature="));
    for inputs in [
        json!({"unexpected":1}),
        json!({"key":{"typed":{"bad":"private-canary"}}}),
    ] {
        let err = server
            .run_with_transport(args(json!({"yaml":yaml,"inputs":inputs})), mock.clone())
            .await
            .err()
            .unwrap();
        assert!(!err.contains("private-canary"));
    }
    assert_eq!(mock.calls(), 2);
}

#[tokio::test]
async fn final_credential_discovery_precedes_sibling_and_label_projection() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(temp.path(), &json!({}));
    let mut doc = draft(json!([{"id":"step_CANARY","kind":"iteration_outcome"}]));
    doc["flow"]["outputs"] = json!([
        {"name":"a","value":"CANARY"},
        {"name":"headers","value":{"literal":{"authorization":"Bearer CANARY", "Set-Cookie":["sid=COOKIE_VALUE"]}}},
        {"name":"z","value":"COOKIE_VALUE"},
        {"name":"Authorization","value":"Bearer DIRECT_VALUE"},
        {"name":"alias","value":"DIRECT_VALUE"},
        {"name":"visible","value":"ok"}
    ]);
    for _ in 0..2 {
        let result = server
            .run_with_transport(args(json!({"document":doc})), Script::default())
            .await
            .unwrap();
        assert_eq!(result.outcome, "succeeded");
        for name in ["a", "z", "headers", "Authorization", "alias"] {
            assert_eq!(result.outputs[name], "[REDACTED]");
        }
        assert_eq!(result.outputs["visible"], "ok");
        assert!(!serde_json::to_string(&result).unwrap().contains("CANARY"));
        doc["flow"]["outputs"].as_array_mut().unwrap().reverse();
    }
}

#[tokio::test]
async fn merge_checks_and_execution_preserve_types_and_taint() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(temp.path(), &json!({}));
    let mut doc = draft(json!([{"id":"state","kind":"iteration_outcome"}]));
    doc["flow"]["inputs"] =
        json!([{"name":"private","sensitive":true,"default":{"value":"SYNTHETIC_SECRET_290"}}]);
    doc["flow"]["outputs"] = json!([
        {"name":"public","value":{"merge":[{"literal":{"n":1,"items":[1,2]}},{"literal":{"n":null,"items":[]}}]}},
        {"name":"private","value":{"merge":[{"input":"private"},{"literal":{"value":null}}]}}
    ]);
    let checked = server
        .check(Parameters(FlowSource {
            yaml: Some(doc.to_string()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(checked.valid);
    let mock = Script::default();
    let result = server
        .run_with_transport(args(json!({"document":doc})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["public"], json!({"n":null,"items":[]}));
    assert_eq!(result.outputs["private"], "[REDACTED]");
    assert!(result.redacted_outputs.contains(&"private".into()));
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("SYNTHETIC_SECRET_290"));
    doc["flow"]["outputs"][0]["value"] = json!({"merge":[{"literal":{}},{"literal":null}]});
    let failed = server
        .run_with_transport(args(json!({"yaml":doc.to_string()})), mock.clone())
        .await
        .unwrap();
    assert_eq!(failed.outcome, "failed");
    assert_eq!(
        failed.diagnostics[0].execution.origin,
        FailureOrigin::FlowOutput
    );
    assert_eq!(
        failed.diagnostics[0].execution.category,
        FailureCategory::UnavailableOutput
    );
    assert_eq!(failed.diagnostics[0].location.field, "flow.outputs");
    assert_eq!(failed.diagnostics[0].execution.step_index, None);
    assert_eq!(failed.diagnostics[0].code, "UnavailableOutput");
    assert_eq!(
        failed.diagnostics[0].location.step_id.as_deref(),
        Some("$outputs")
    );
    assert!(!serde_json::to_string(&failed)
        .unwrap()
        .contains("SYNTHETIC_SECRET_290"));
    doc["flow"]["outputs"][0]["value"] = json!({"merge":false});
    let invalid = server
        .check(Parameters(FlowSource {
            yaml: Some(doc.to_string()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(!invalid.valid);
    assert_eq!(invalid.diagnostics[0].code, "InvalidExpression");
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn array_transform_validation_and_execution_share_scopes_types_and_redaction() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(temp.path(), &json!({}));
    let mut doc = draft(json!([{"id":"state","kind":"iteration_outcome"}]));
    doc["flow"]["inputs"] =
        json!([{"name":"rows","sensitive":true,"default":["SYNTHETIC_SECRET_291"]}]);
    doc["flow"]["outputs"] = json!([
        {"name":"public","value":{"map":{"items":{"filter":{"items":{"literal":[2,1,2]},"as":"candidate","max_items":3,
            "where":{"gte":[{"input":"candidate"},{"literal":2}]}}},"as":"item","index_as":"ix","max_items":3,
            "value":{"array":[{"input":"item"},{"input":"ix"}]}}}},
        {"name":"private","value":{"filter":{"items":{"input":"rows"},"as":"item","max_items":1,"where":{"or":[]}}}}
    ]);
    let checked = server
        .check(Parameters(FlowSource {
            yaml: Some(doc.to_string()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(checked.valid);
    let mock = Script::default();
    let result = server
        .run_with_transport(args(json!({"document":doc})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["public"], json!([[2, 0], [2, 1]]));
    assert_eq!(result.outputs["private"], "[REDACTED]");
    assert!(result.redacted_outputs.contains(&"private".into()));
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("SYNTHETIC_SECRET_291"));
    doc["flow"]["outputs"][0]["value"]["map"]["value"] =
        json!({"get":{"value":{"input":"item"},"path":["quantity"]}});
    let failed = server
        .run_with_transport(args(json!({"yaml":doc.to_string()})), mock.clone())
        .await
        .unwrap();
    assert_eq!(failed.outcome, "failed");
    assert_eq!(failed.diagnostics[0].code, "UnavailableOutput");
    assert_eq!(
        failed.diagnostics[0].location.step_id.as_deref(),
        Some("$outputs")
    );
    assert!(!serde_json::to_string(&failed)
        .unwrap()
        .contains("SYNTHETIC_SECRET_291"));
    for invalid in [
        json!({"map":false}),
        json!({"map":{"items":{"literal":[]},"as":"item","max_items":1,"value":{"input":"outside"}}}),
    ] {
        doc["flow"]["outputs"][0]["value"] = invalid;
        let checked = server
            .check(Parameters(FlowSource {
                yaml: Some(doc.to_string()),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert!(!checked.valid);
    }
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn object_transform_example_runs_offline_and_redacts_sensitive_results() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(temp.path(), &json!({}));
    let yaml = include_str!("../../postman-flow/examples/multi_domain/object_transform.flow.yaml");
    let checked = server
        .check(Parameters(FlowSource {
            yaml: Some(yaml.into()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(checked.valid);
    let mock = Script::default();
    let result = server
        .run_with_transport(args(json!({"yaml": yaml})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(
        serde_json::to_value(&result.outputs).unwrap(),
        json!({"keys":["sel-101","sel-202"],"selected":["r3"],"private":"[REDACTED]"})
    );
    assert_eq!(result.redacted_outputs, ["private"]);
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("SYNTHETIC_SECRET_366"));
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn policy_catalog_and_budget_are_enforced_before_any_domain_step_runs() {
    let temp = tempfile::tempdir().unwrap();
    let db = Connection::open(temp.path().join("data.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE t(id INTEGER);CREATE TABLE other(id INTEGER)")
        .unwrap();
    for (host, table) in [
        (json!({}), "t"),
        (json!({"insert":true,"table_allowlist":["t"]}), "other"),
    ] {
        let server = configured(
            temp.path(),
            &json!({"datasources":{"db":{"dialect":"sqlite","path":"data.sqlite","write_policy":host}}}),
        );
        let mut doc = draft(
            json!([http("https://denied.test"),{"kind":"sql","id":"write","dialect":"sqlite","datasource":"db","sql":format!("INSERT INTO {table} VALUES (1)"),"mode":"write"}]),
        );
        doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":host}});
        let mock = Script::default();
        let e = server
            .run_with_transport(args(json!({"document":doc})), mock.clone())
            .await
            .err()
            .unwrap();
        assert!(e.contains("SqlTableDenied") || e.contains("SqlWriteDenied"));
        assert_eq!(mock.calls(), 0);
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let config = FlowMcpConfig {
        root: temp.path().into(),
        domains: DomainSet::HTTP,
        max_steps: 4,
        enable_run: true,
        policy: Some(policy_file(
            temp.path(),
            &json!({"domains":["sql"],"budgets":{"max_steps":1}}),
        )),
        ..Default::default()
    };
    let server = FlowMcpServer::with_config(config).unwrap();
    assert!(server
        .schema(Parameters(SchemaArguments::default()))
        .unwrap()
        .0
        .domains
        .is_empty());
    let doc =
        draft(json!([{"id":"x","kind":"iteration_outcome"},{"id":"y","kind":"iteration_outcome"}]));
    let error = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .err()
        .unwrap();
    assert!(error.contains("StepLimitExceeded"));
}

#[tokio::test]
async fn invalid_json_templates_are_rejected_before_http_or_sql_writes() {
    let temp = tempfile::tempdir().unwrap();
    let db = Connection::open(temp.path().join("data.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE t(id INTEGER)").unwrap();
    let write = json!({"insert":true,"table_allowlist":["t"]});
    let server = configured(
        temp.path(),
        &json!({
            "http_allowlist":[{"schemes":["https"],"host":"ok.test"}],
            "datasources":{"db":{"dialect":"sqlite","path":"data.sqlite","write_policy":write}}
        }),
    );
    for api_call in [false, true] {
        let mut step = http("https://ok.test");
        step["method"] = json!("POST");
        step["body"] = json!({"kind":"json_template","value":"{private-body-canary"});
        let mut doc = draft(json!([
            {"id":"insert","kind":"sql","datasource":"db","dialect":"sqlite",
             "mode":"write","sql":"INSERT INTO t VALUES (1)"},
            step
        ]));
        doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":write}});
        let field = if api_call {
            doc["apis"] = json!({"post":{"parameters":["body"],"request":{
                "method":"POST","url":"https://ok.test",
                "body":{"kind":"json_template","value":{"input":"body"}}
            }}});
            doc["flow"]["steps"][1] = json!({
                "id":"fetch","kind":"http","api":"post",
                "bindings":{"body":"{private-body-canary"}
            });
            "flow.steps[1].bindings"
        } else {
            "flow.steps[1].body.value"
        };
        let source = FlowSource {
            document: Some(serde_json::from_value(doc.clone()).unwrap()),
            ..Default::default()
        };
        let validation = server.check(Parameters(source)).unwrap().0;
        assert!(!validation.valid);
        assert_eq!(validation.diagnostics.len(), 1);
        assert_eq!(validation.diagnostics[0].code, "InvalidRequest");
        assert_eq!(validation.diagnostics[0].location.field, field);
        assert_eq!(
            validation.diagnostics[0].location.step_id.as_deref(),
            Some("fetch")
        );
        assert!(!serde_json::to_string(&validation)
            .unwrap()
            .contains("private-body-canary"));

        let mock = Script::default();
        let run_error = server
            .run_with_transport(args(json!({"document":doc})), mock.clone())
            .await
            .err()
            .unwrap();
        assert!(run_error.contains("InvalidRequest"));
        assert!(run_error.contains(field));
        assert!(!run_error.contains("private-body-canary"));
        assert_eq!(mock.calls(), 0);
        assert_eq!(
            db.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[derive(Default, Clone)]
struct Stall(Arc<std::sync::atomic::AtomicBool>);
impl HttpTransport for Stall {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        struct Dropped<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Dropped<'_> {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = Dropped(&self.0);
        std::future::pending().await
    }
}
#[tokio::test]
async fn wall_deadline_cancels_transport_and_rolls_back_the_open_sqlite_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let db = Connection::open(temp.path().join("data.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE t(id INTEGER)").unwrap();
    let write = json!({"insert":true,"table_allowlist":["t"]});
    let server = configured(
        temp.path(),
        &json!({"http_allowlist":[{"schemes":["http"],"host":"local.test"}],"datasources":{"db":{"dialect":"sqlite","path":"data.sqlite","write_policy":write}},"budgets":{"run_timeout_ms":250,"max_request_timeout_ms":5000}}),
    );
    let mut doc = draft(json!([
        {"id":"begin","kind":"sql_transaction","action":"begin","transaction":"tx","dialect":"sqlite","datasource":"db","mode":"write"},
        {"id":"insert","kind":"sql","sql":"INSERT INTO t VALUES (1)","transaction":"tx","dialect":"sqlite","datasource":"db","mode":"write"},
        http("http://local.test/"),
        {"id":"commit","kind":"sql_transaction","action":"commit","transaction":"tx","dialect":"sqlite","datasource":"db"}
    ]));
    doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":write}});
    let stall = Stall::default();
    let output = server
        .run_with_transport(args(json!({"document":doc})), stall.clone())
        .await
        .unwrap();
    assert_eq!(output.outcome, "timed_out");
    let d = &output.diagnostics[0];
    assert_eq!(d.code, "RunTimeout");
    assert_eq!(d.execution.category, FailureCategory::RunTimeout);
    assert_eq!(d.execution.origin, FailureOrigin::Step);
    assert_eq!(d.execution.step_index, Some(2));
    assert_eq!(d.location.step_id.as_deref(), Some("fetch"));
    assert_eq!(d.location.field, "flow.steps[2]");
    assert!(output
        .steps
        .iter()
        .any(|s| s.id == "insert" && s.outcome == "succeeded"));
    assert!(stall.0.load(std::sync::atomic::Ordering::SeqCst));
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("ROLLBACK").unwrap();
}

#[tokio::test]
async fn unsupported_version_prevents_all_requests() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(
        dir.path(),
        &json!({"http_allowlist":[{"schemes":["https"],"host":"ok.test"}]}),
    );
    let mock = Script::default();
    for version in [1, 3] {
        let doc = json!({"schema_version":version,"flow":{"name":"test","steps":[{"id":"s","kind":"http","method":"GET","url":"https://ok.test/"}]}});
        let error = server
            .run_with_transport(args(json!({"document":doc})), mock.clone())
            .await
            .err()
            .unwrap();
        assert!(
            error.contains("UnsupportedVersion") && error.contains("schema_version: 2"),
            "{error}"
        );
    }
    assert_eq!(mock.calls(), 0);
}

#[tokio::test]
async fn configured_connection_details_are_redacted_across_profiles_and_display_fields() {
    let temp = tempfile::tempdir().unwrap();
    let config = json!({"datasources":{
        "db":{"dialect":"sqlite","path":"private-db.sqlite"},
        "other":{"dialect":"mysql","url":"mysql://private-user:p%40ss-canary@host.invalid/example"}
    }});
    let policy = HostSecurityPolicy::load(&policy_file(temp.path(), &config)).unwrap();
    let debug = format!("{policy:?}");
    for value in [
        "private-db.sqlite",
        "private-user",
        "canary",
        "host.invalid",
    ] {
        assert!(!debug.contains(value));
    }
    let standalone = FlowMcpServer::with_config(FlowMcpConfig {
        root: temp.path().into(),
        datasources: vec![policy_file(temp.path(), &config)],
        ..Default::default()
    })
    .unwrap();
    let doc = json!({"schema_version":2,"flow":{"name":"private-user","inputs":[{"name":"data"}],"steps":[{"kind":"iteration_outcome","id":"private-db.sqlite"}],"outputs":[{"name":"public_value","value":{"input":"data"}}]}});
    for server in [standalone, configured(temp.path(), &config)] {
        let input = args(
            json!({"document":doc,"inputs":{"data":["p@ss-canary",temp.path().join("private-db.sqlite")]}}),
        );
        let result = server
            .run_with_transport(input, Script::default())
            .await
            .unwrap();
        assert_eq!(result.outcome, "succeeded");
        assert_eq!(result.outputs["public_value"], "[REDACTED]");
        assert_eq!(result.flow_name, "[REDACTED]");
        assert_eq!(result.steps[0].id, "[REDACTED]");
        assert!(!serde_json::to_string(&result).unwrap().contains("canary"));
    }
}

#[tokio::test]
async fn postgres_policy_owns_connections_and_preflights_before_http() {
    let dir = tempfile::tempdir().unwrap();
    let metadata = dir.path().join("metadata.yml");
    let mut config = FlowMcpConfig {
        root: dir.path().into(),
        datasources: vec![metadata.clone()],
        ..Default::default()
    };
    let mut doc = draft(
        json!([http("https://api.test/"),{"kind":"sql","id":"read","datasource":"db","dialect":"postgres","sql":"SELECT 1"}]),
    );
    doc["datasources"] = json!({"db":{"dialect":"postgres"}});
    let script = Script::default();
    fs::write(&metadata, "datasources: {db: {dialect: postgres}}").unwrap();
    let server = FlowMcpServer::with_config(config.clone()).unwrap();
    assert!(
        server
            .check(Parameters(args(json!({"document":doc})).source))
            .unwrap()
            .0
            .valid
    );
    assert!(server
        .run_with_transport(args(json!({"document":doc})), script.clone())
        .await
        .is_err());

    let policy = json!({"http_allowlist":[{"host":"api.test","schemes":["https"]}],"datasources":{"db":{"dialect":"postgres","url":"postgres://role:p%40ss-canary@host.invalid/db","write_policy":{"insert":true,"table_allowlist":["items"]}}}});
    config.policy = Some(policy_file(dir.path(), &policy));
    let server = FlowMcpServer::with_config(config.clone()).unwrap();
    for denied in [
        json!({"dialect":"mysql"}),
        json!({"dialect":"postgres","sensitive":true}),
        json!({"dialect":"postgres","write_policy":{"insert":true,"table_allowlist":["items"]}}),
    ] {
        doc["datasources"]["db"] = denied;
        assert!(server
            .run_with_transport(args(json!({"document":doc})), script.clone())
            .await
            .is_err());
    }
    assert_eq!(script.calls(), 0);
    for fields in [
        "url: 'postgres://private:canary@other/db'",
        "write_policy: {delete: true, table_allowlist: [items]}",
    ] {
        fs::write(
            &metadata,
            format!("datasources: {{db: {{dialect: postgres, {fields}}}}}"),
        )
        .unwrap();
        let err = FlowMcpServer::with_config(config.clone())
            .err()
            .expect("cannot widen policy");
        assert!(!err.contains("canary"));
    }
    let echo = json!({"schema_version":2,"flow":{"name":"echo","inputs":[{"name":"value"}],"steps":[{"kind":"iteration_outcome","id":"ok"}],"outputs":[{"name":"shown","value":{"input":"value"}}]}});
    let mut protected = policy.clone();
    protected["datasources"]["other"] =
        json!({"dialect":"postgres","url":"postgres://other:314159@host.invalid/db"});
    protected["datasources"]["mixed"] =
        json!({"dialect":"postgres","url":"postgres://reader:pw%40canary:tail@host.invalid/db"});
    let mut echo = echo;
    echo["flow"]["name"] = json!("pw%40canary:tail");
    let server = configured(dir.path(), &protected);
    for value in [
        json!("p%40ss-canary"),
        json!("p@ss-canary"),
        json!(314159),
        json!("pw%40canary:tail"),
        json!("pw%40canary%3Atail"),
        json!("pw@canary:tail"),
    ] {
        let result = server
            .run_with_transport(
                args(json!({"document":echo,"inputs":{"value":value}})),
                script.clone(),
            )
            .await
            .unwrap();
        assert_eq!(result.outputs["shown"], "[REDACTED]");
        assert_eq!(result.flow_name, "[REDACTED]");
        assert!(!serde_json::to_string(&result).unwrap().contains("canary"));
    }
}

#[tokio::test]
async fn postgres_connections_obey_the_mcp_deadline_and_hide_driver_errors() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "postgres://role:private-canary@{}/db?sslmode=require",
        listener.local_addr().unwrap()
    );
    let server = configured(
        dir.path(),
        &json!({"budgets":{"run_timeout_ms":300},
        "datasources":{"db":{"dialect":"postgres","url":url}}}),
    );
    let mut doc = draft(
        json!([{"kind":"sql","id":"read","datasource":"db","dialect":"postgres","sql":"SELECT 1"}]),
    );
    doc["datasources"] = json!({"db":{"dialect":"postgres"}});
    let run = || server.run_with_transport(args(json!({"document":doc})), Script::default());
    // The listener never answers the TLS negotiation.
    let result = run().await.unwrap();
    assert_eq!(result.outcome, "timed_out");
    assert_eq!(result.diagnostics.last().unwrap().code, "RunTimeout");
    drop(listener);
    let result = run().await.unwrap();
    assert_eq!(result.outcome, "failed");
    assert_eq!(result.diagnostics[0].code, "SqlDriver");
    let response = serde_json::to_string(&result).unwrap();
    for private in ["private-canary", "postgres://", "127.0.0.1", "refused"] {
        assert!(!response.contains(private));
    }
}

#[tokio::test]
async fn recovered_checks_keep_each_invocation_and_the_original_included_field() {
    let temp = tempfile::tempdir().unwrap();
    let mut fetch = http("https://service.test/");
    fetch["checks"] = json!([
        {"kind":"header_exists","name":"Server"},
        {"kind":"status","equals":201},
        {"kind":"body_contains","equals":"expected-canary"}
    ]);
    fs::write(
        temp.path().join("checks.yml"),
        json!({"flow":{"steps":[fetch]}}).to_string(),
    )
    .unwrap();
    let doc = draft(json!([
        {"kind":"for_each","id":"outer","items":{"literal":[1,2]},"as":"batch","max_iterations":2,
         "steps":[{"kind":"for_each","id":"inner","items":{"literal":[1,2]},"as":"item",
          "max_iterations":2,"on_error":"continue","steps":[
            {"kind":"iteration_outcome","id":"z_last_in_map"},
            {"include":"checks.yml","prefix":"part"}
          ]}]}
    ]));
    let response = |status, body: &str| {
        HttpResponse::new(status, vec![("Server".into(), "test".into())], body.into())
    };
    let script = Script::returning(vec![
        response(201, "expected-canary"),
        response(409, "response-canary"),
        response(201, "expected-canary"),
        response(503, "expected-canary"),
    ]);
    let result = FlowMcpServer::new(temp.path(), None)
        .unwrap()
        .run_with_transport(args(json!({"document":doc})), script)
        .await
        .unwrap();
    assert_eq!(result.outcome, "completed_with_errors");
    assert_eq!(result.diagnostics.len(), 3);
    let wire = serde_json::to_value(result).unwrap();
    assert!(wire.get("omitted_diagnostics").is_none());
    assert!(!wire.to_string().contains("canary"));
    for (i, (outer, check)) in [(0, 1), (0, 2), (1, 1)].into_iter().enumerate() {
        let d = &wire["diagnostics"][i];
        assert_eq!(d["code"], "HttpCheck");
        assert_eq!(
            d["location"],
            json!({"file":"checks.yml","field":format!("flow.steps[0].checks[{check}]"),"step_id":"part_fetch"})
        );
        let execution = &d["execution"];
        assert_eq!(execution["category"], "http_check");
        assert_eq!(execution["origin"], "step");
        assert_eq!(execution["step_index"], 1);
        assert_eq!(execution["check_index"], check);
        assert_eq!(
            execution["iteration"],
            json!([{"step_id":"outer","index":outer},{"step_id":"inner","index":1}])
        );
        if check == 1 {
            assert_eq!(
                execution["context"],
                json!({"expected_status":201,"actual_status":if outer==0 {409} else {503}})
            );
        } else {
            assert!(execution.get("context").is_none());
        }
    }
}

struct Fails(HttpError);
impl HttpTransport for Fails {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        Err(self.0.clone())
    }
}

#[tokio::test]
async fn typed_policy_evidence_is_scoped_to_one_exchange_and_distinct_from_transport() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(
        temp.path(),
        &json!({"http_allowlist":[{"host":"ok.test","schemes":["https"],"allow_redirects":true}]}),
    );
    let mut first = http("https://denied.test");
    first["id"] = json!("denied");
    let doc = draft(
        json!([{"kind":"for_each","id":"group","items":{"literal":[1]},"as":"entry",
        "max_iterations":1,"on_error":"continue","steps":[first,http("https://ok.test")]}]),
    );
    for (error, category, kind) in [
        (
            HttpError::invalid_request("HTTP target denied by host policy"),
            FailureCategory::HttpTransport,
            Some("invalid_request"),
        ),
        (
            HttpError::network("network-canary"),
            FailureCategory::HttpTransport,
            Some("network"),
        ),
        (
            HttpError::invalid_response("response-canary"),
            FailureCategory::HttpTransport,
            Some("invalid_response"),
        ),
        (
            HttpError::ResponseTooLarge {
                limit_bytes: 10,
                size_bytes: 20,
            },
            FailureCategory::HttpTransport,
            Some("response_too_large"),
        ),
        (
            HttpError::RedirectLimitExceeded {
                max_hops: 2,
                chain: vec![],
            },
            FailureCategory::HttpTransport,
            Some("redirect_limit_exceeded"),
        ),
        (
            HttpError::Timeout { timeout_ms: 5 },
            FailureCategory::HttpTimeout,
            None,
        ),
        (HttpError::Cancelled, FailureCategory::Cancelled, None),
    ] {
        let run = server
            .run_with_transport(args(json!({"document":doc})), Fails(error))
            .await
            .unwrap();
        assert_eq!(run.diagnostics.len(), 2);
        assert_eq!(
            run.diagnostics[0].execution.category,
            FailureCategory::HostPolicy
        );
        let d = &run.diagnostics[1];
        assert_eq!(d.code, "HttpTransport");
        assert_eq!(d.execution.category, category);
        assert_eq!(
            d.execution
                .context
                .get("transport_error")
                .and_then(Value::as_str),
            kind
        );
        assert_eq!(d.location.field, "flow.steps[0].steps[1]");
        assert!(!serde_json::to_string(&run).unwrap().contains("canary"));
    }
    let doc = draft(json!([http("https://ok.test")]));
    let script = Script::returning(vec![redirect("https://blocked.test/redirect-canary")]);
    let result = server
        .run_with_transport(args(json!({"document":doc})), script)
        .await
        .unwrap();
    assert_eq!(
        result.diagnostics[0].execution.category,
        FailureCategory::HostPolicy
    );
    assert!(!serde_json::to_string(&result).unwrap().contains("canary"));
}

#[tokio::test]
async fn diagnostics_recheck_labels_paths_and_numeric_context_against_late_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let server = configured(
        temp.path(),
        &json!({
            "http_allowlist":[{"host":"ok.test","schemes":["https"]}],
            "datasources":{"db":{"dialect":"postgres","url":"postgres://user-canary:418@host.invalid/example"}}
        }),
    );
    let mut step = http("https://ok.test");
    step["id"] = json!("user-canary");
    step["body"] = json!({"kind":"raw","value":"request-canary"});
    step["checks"] = json!([{"kind":"status","equals":418}]);
    let mut later = http("https://ok.test");
    later["headers"] = json!([
        {"name":"Authorization","value":"Bearer loop-canary"},
        {"name":"X-Api-Key","value":"503"}
    ]);
    let mut doc = draft(json!([
        {"kind":"for_each","id":"loop-canary","as":"row","items":{"literal":[1]},"max_iterations":1,
         "on_error":"continue","steps":[step, later]}
    ]));
    doc["flow"]["inputs"] = json!([{"name":"credential","sensitive":true}]);
    let path = "file-canary.flow.yml";
    fs::write(temp.path().join(path), doc.to_string()).unwrap();
    let script = Script::returning(vec![
        HttpResponse::new(503, vec![], "response-canary".into()),
        HttpResponse::new(
            200,
            vec![("Set-Cookie".into(), "sid=checks[0]".into())],
            "{}".into(),
        ),
    ]);
    let result = server
        .run_with_transport(
            args(json!({"path":path,"inputs":{"credential":"file-canary"}})),
            script,
        )
        .await
        .unwrap();
    assert_eq!(result.outcome, "completed_with_errors");
    let wire = serde_json::to_value(result).unwrap();
    let d = &wire["diagnostics"][0];
    assert_eq!(
        d["location"],
        json!({"file":"[REDACTED]","field":"[REDACTED]","step_id":"[REDACTED]"})
    );
    assert_eq!(
        d["execution"]["iteration"],
        json!([{"step_id":"[REDACTED]","index":0}])
    );
    assert!(d["execution"].get("context").is_none(), "{wire}");
    for secret in ["canary", "503", "418", "checks[0]"] {
        assert!(!wire.to_string().contains(secret), "{wire}");
    }
}

#[tokio::test]
async fn count_and_wire_budgets_report_all_omissions_even_when_trace_detail_runs_out() {
    let temp = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(temp.path(), None).unwrap();
    for (passed, id) in [
        (0, "fetch".to_string()),
        (90, "fetch".to_string()),
        (90, "é\"".repeat(300)),
    ] {
        let mut fetch = http("https://ok.test");
        fetch["id"] = json!(id);
        let checks = |n, status| vec![json!({"kind":"status","equals":status}); n];
        let mut list = checks(passed, 200);
        list.extend(checks(70, 404));
        fetch["checks"] = json!(list);
        let doc = draft(json!([fetch]));
        let result = server
            .run_with_transport(
                args(json!({"document":doc})),
                Script::returning(vec![HttpResponse::success("{}".into())]),
            )
            .await
            .unwrap();
        assert_eq!(result.diagnostics[0].execution.check_index, Some(passed));
        let kept = result.diagnostics.len();
        assert_eq!(kept + result.omitted_diagnostics, 70);
        assert!(serde_json::to_vec(&result.diagnostics).unwrap().len() <= 16 * 1024);
        if id == "fetch" {
            assert_eq!(kept, 32);
        } else {
            assert!(kept < 32);
        }
    }
    let doc = draft(
        json!([{"kind":"for_each","id":"group","items":{"literal":vec![0;100]},"max_iterations":100,
        "on_error":"continue","as":"row","steps":[http("https://denied.test")]}]),
    );
    let result = configured(temp.path(), &json!({}))
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(result.outcome, "completed_with_errors");
    assert_eq!(result.diagnostics.len(), 32);
    assert_eq!(result.omitted_diagnostics, 68);
}

#[tokio::test]
async fn sqlite_failures_keep_codes_and_origins_without_statement_or_driver_data() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(
        dir.path(),
        &json!({"datasources":{"db":{"dialect":"sqlite","path":"private-canary.sqlite"}}}),
    );
    let base = json!({"id":"read","kind":"sql","dialect":"sqlite","datasource":"db",
        "sql":"SELECT :label AS label", "params":{"label":{"literal":"bound-canary"}}});
    for (edits, code, category) in [
        (
            json!({"assertions":[
                {"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":1}},
                {"actual":{"kind":"cell","row":0,"column":"label"},"predicate":"eq","expected":{"literal":"expected-canary"}}
            ]}),
            "SqlAssertion",
            FailureCategory::SqlAssertion,
        ),
        (
            json!({"exports":{"v":{"projection":{"kind":"cell","row":0,"column":"missing-canary"}}}}),
            "SqlProjection",
            FailureCategory::SqlProjection,
        ),
        (
            json!({"sql":"SELECT :label FROM table_canary"}),
            "SqlDriver",
            FailureCategory::SqlDriver,
        ),
    ] {
        let mut query = base.clone();
        query
            .as_object_mut()
            .unwrap()
            .extend(edits.as_object().unwrap().clone());
        let mut doc = draft(json!([query]));
        doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
        let run = server
            .run_with_transport(args(json!({"document":doc})), Script::default())
            .await
            .unwrap();
        assert_eq!(run.outcome, "failed");
        let d = &run.diagnostics[0];
        assert_eq!(d.code, code);
        assert_eq!(d.execution.origin, FailureOrigin::Step);
        assert_eq!(d.execution.category, category);
        // #380 supplies assertion events. Older traces retain step-level evidence.
        if let Some(index) = d.execution.assertion_index {
            assert_eq!(index, 1);
            assert_eq!(d.location.field, "flow.steps[0].assertions[1]");
            assert_eq!(d.execution.context["projection"], "cell");
            assert_eq!(d.execution.context["predicate"], "eq");
        } else {
            assert_eq!(d.location.field, "flow.steps[0]");
        }
        let wire = serde_json::to_string(&run).unwrap();
        for private in ["canary", "SELECT", ":label", "no such table"] {
            assert!(!wire.contains(private), "{wire}");
        }
    }

    let mut doc = draft(
        json!([{"id":"begin","kind":"sql_transaction","action":"begin","transaction":"tx","dialect":"sqlite","datasource":"db"}]),
    );
    doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
    let run = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    let d = &run.diagnostics[0];
    assert_eq!(d.code, "SqlUnclosedTransaction");
    assert_eq!(d.execution.category, FailureCategory::SqlTransaction);
    assert_eq!(d.execution.origin, FailureOrigin::RunFinish);
    assert_eq!(d.execution.step_index, None);
    assert_eq!(d.location.field, "flow");
}

#[tokio::test]
async fn guards_bindings_and_loop_termination_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let fail = json!({"id":"guard","kind":"iteration_outcome","when":{"eq":[{"merge":[{"literal":null}]},{"literal":{}}]}});
    let skip = json!({"id":"skipped","kind":"iteration_outcome","when":{"eq":[{"literal":0},{"literal":1}]}});
    let mut fetch = http("https://ok.test");
    fetch["url"] = json!({"step":"skipped","output":"failure_count"});
    let doc = draft(
        json!([{"kind":"for_each","id":"outer","as":"row","items":{"literal":[1,2]},
        "max_iterations":1,"on_error":"continue","steps":[fail,skip,fetch]}]),
    );
    let run = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(run.outcome, "failed");
    assert_eq!(run.diagnostics.len(), 3);
    for (d, (code, category, index)) in run.diagnostics.iter().zip([
        ("ConditionFailed", FailureCategory::Expression, 0),
        ("UnavailableInput", FailureCategory::UnavailableInput, 2),
        ("MaxIterations", FailureCategory::MaxIterations, 0),
    ]) {
        assert_eq!(d.code, code);
        assert_eq!(d.execution.category, category);
        assert_eq!(d.execution.step_index, Some(index));
    }
}

#[tokio::test]
async fn wall_deadline_preserves_the_active_nested_invocation_after_recovered_errors() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(
        dir.path(),
        &json!({"http_allowlist":[{"host":"ok.test","schemes":["https"]}],
        "budgets":{"run_timeout_ms":200,"max_request_timeout_ms":1000}}),
    );
    let mut denied = http("https://blocked.test");
    denied["id"] = json!("blocked");
    let doc = draft(
        json!([{"kind":"for_each","id":"outer","as":"batch","items":{"literal":[1]},
        "max_iterations":1,"steps":[{"kind":"for_each","id":"inner","as":"row","items":{"literal":[1]},
        "max_iterations":1,"on_error":"continue","steps":[denied,http("https://ok.test")]}]}]),
    );
    let run = server
        .run_with_transport(args(json!({"document":doc})), Stall::default())
        .await
        .unwrap();
    assert_eq!(run.outcome, "timed_out");
    let wire = serde_json::to_value(&run).unwrap();
    let d = &wire["diagnostics"][0];
    assert_eq!(d["code"], "RunTimeout");
    assert_eq!(
        d["location"],
        json!({"step_id":"fetch","field":"flow.steps[0].steps[0].steps[1]"})
    );
    assert_eq!(
        d["execution"],
        json!({"category":"run_timeout","origin":"step","step_index":1,
        "iteration":[{"step_id":"outer","index":0},{"step_id":"inner","index":0}]})
    );
    assert_eq!(
        run.diagnostics[1].execution.category,
        FailureCategory::HostPolicy
    );
}

#[tokio::test]
async fn repeat_termination_keeps_the_iteration_that_just_finished() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    for (fail, code, field, index) in [
        (true, "FailureCondition", "fail_when", 0),
        (false, "MaxIterations", "max_iterations", 1),
    ] {
        let doc = draft(json!([{
            "kind":"for_each","id":"outer","items":{"literal":[1]},"as":"row","max_iterations":1,
            "steps":[{
                "kind":"repeat_until","id":"poll","interval_ms":1,"timeout_ms":1000,"max_iterations":2,
                "fail_when":{"eq":[{"literal":true},{"literal":fail}]},
                "until":{"eq":[{"literal":0},{"literal":1}]},
                "steps":[{"kind":"iteration_outcome","id":"body"}]
            }]
        }]));
        let run = server
            .run_with_transport(args(json!({"document":doc})), Script::default())
            .await
            .unwrap();
        // Both steps fail, but only the inner loop owns the termination.
        assert_eq!(run.diagnostics.len(), 1, "{:?}", run.diagnostics);
        assert_eq!(run.omitted_diagnostics, 0);
        for id in ["poll", "outer"] {
            assert!(run
                .steps
                .iter()
                .any(|step| step.id == id && step.outcome == "failed"));
        }
        let d = &run.diagnostics[0];
        assert_eq!(d.code, code);
        assert_eq!(d.location.field, format!("flow.steps[0].steps[0].{field}"));
        assert_eq!(
            serde_json::to_value(&d.execution.iteration).unwrap(),
            json!([
                {"step_id":"outer","index":0},{"step_id":"poll","index":index}
            ])
        );
    }
}

#[tokio::test]
async fn failed_request_preparation_protects_credential_aliases_in_included_locations() {
    let dir = tempfile::tempdir().unwrap();
    let fragment = "verify_step.yml";
    let mut fetch = http("https://api.test/?token=query-canary");
    fetch["id"] = json!("query-canary");
    fetch["headers"] = json!([{"name":"Authorization","value":"Bearer verify_step.yml"}]);
    fetch["body"] = json!({"kind":"json_template","value":{"input":"payload"}});
    fs::write(
        dir.path().join(fragment),
        json!({"flow":{"steps":[fetch]}}).to_string(),
    )
    .unwrap();
    let mut doc = draft(json!([{"include":fragment}]));
    doc["flow"]["inputs"] = json!([{"name":"payload"}]);
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let result = server
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"payload":"{invalid-body-canary"}})),
            Script::default(),
        )
        .await
        .unwrap();
    let d = &result.diagnostics[0];
    assert_eq!(d.code, "HttpRequest");
    assert_eq!(d.location.file.as_deref(), Some("[REDACTED]"));
    assert_eq!(d.location.step_id.as_deref(), Some("[REDACTED]"));
    assert_eq!(d.location.field, "flow.steps[0]");
    let wire = serde_json::to_string(&result).unwrap();
    assert!(
        !wire.contains(fragment) && !wire.contains("canary"),
        "{wire}"
    );
}

#[tokio::test]
async fn expected_policy_refusal_does_not_override_a_repeat_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(dir.path(), &json!({}));
    let mut fetch = http("https://denied.test/");
    // Give the deadline a chance to fire while the expected-error checks
    // are still being delivered. The wait also exceeds the repeat deadline.
    fetch["checks"] = json!(vec![
        json!({"kind":"error","equals":"invalid-request"});
        10_000
    ]);
    let doc = draft(json!([{
        "kind":"repeat_until","id":"poll","interval_ms":100,"timeout_ms":10,"max_iterations":2,
        "until":{"eq":[{"literal":0},{"literal":1}]},"steps":[fetch]
    }]));
    let run = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(run.outcome, "failed");
    assert_eq!(run.diagnostics.len(), 1);
    let d = &run.diagnostics[0];
    assert_eq!(d.code, "Timeout");
    assert_eq!(d.execution.category, FailureCategory::Timeout);
    assert_eq!(d.message, "Loop deadline expired.");
    assert!(d.execution.context.is_empty());
    assert_eq!(
        serde_json::to_value(&d.execution.iteration).unwrap(),
        json!([{"step_id":"poll","index":0}])
    );
}

#[tokio::test]
async fn deadline_during_a_repeat_wait_belongs_to_the_waiting_loop() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let doc = draft(json!([{
        "kind":"repeat_until","id":"outer","interval_ms":500,"timeout_ms":100,"max_iterations":2,
        "until":{"eq":[{"literal":0},{"literal":1}]},
        "steps":[{
            "kind":"repeat_until","id":"inner","interval_ms":1,"timeout_ms":1000,"max_iterations":1,
            "until":{"eq":[{"literal":1},{"literal":1}]},
            "steps":[{"kind":"iteration_outcome","id":"body"}]
        }]
    }]));
    let run = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(run.diagnostics.len(), 1);
    let d = &run.diagnostics[0];
    assert_eq!(d.code, "Timeout");
    assert_eq!(d.location.step_id.as_deref(), Some("outer"));
    assert_eq!(d.location.field, "flow.steps[0]");
    assert_eq!(
        serde_json::to_value(&d.execution.iteration).unwrap(),
        json!([{"step_id":"outer","index":0}])
    );
}

#[tokio::test]
async fn nested_repeats_keep_terminal_iterations_after_trace_saturation_or_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    for (limit, fail) in [(40, false), (100, false), (2, true)] {
        let mut doc = draft(json!([{
            "kind":"repeat_until","id":"outer","interval_ms":1,"timeout_ms":10000,"max_iterations":2,
            "until":{"eq":[{"literal":0},{"literal":1}]},
            "steps":[{
                "kind":"repeat_until","id":"poll","interval_ms":1,"timeout_ms":5000,"max_iterations":limit,
                "fail_when":{"eq":[{"input":"secret_flag"},{"literal":true}]},
                "until":{"eq":[{"literal":0},{"literal":1}]},
                "steps":[{"kind":"iteration_outcome","id":"body"}]
            }]
        }]));
        doc["flow"]["inputs"] = json!([{"name":"secret_flag","sensitive":true}]);
        let run = server
            .run_with_transport(
                args(json!({"document":doc,"inputs":{"secret_flag":fail}})),
                Script::default(),
            )
            .await
            .unwrap();
        let d = &run.diagnostics[0];
        let (code, field, index) = if fail {
            ("FailureCondition", "fail_when", 0)
        } else {
            ("MaxIterations", "max_iterations", limit - 1)
        };
        assert_eq!(d.code, code);
        assert_eq!(d.location.field, format!("flow.steps[0].steps[0].{field}"));
        assert_eq!(
            serde_json::to_value(&d.execution.iteration).unwrap(),
            json!([
                {"step_id":"outer","index":0},{"step_id":"poll","index":index}
            ])
        );
        assert_eq!(run.diagnostics.len(), 1);
    }
}

#[tokio::test]
async fn recovered_inner_limit_does_not_hide_the_enclosing_loops_own_limit() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let doc = draft(json!([{
        "kind":"for_each","id":"outer","as":"item",
        "items":{"coalesce":[{"get":{"value":{"literal":{}},"path":["missing"]}},{"literal":[0,1]}]},
        "max_iterations":1,"on_error":"continue","steps":[{
            "kind":"repeat_until","id":"inner","interval_ms":1,"timeout_ms":1000,"max_iterations":1,
            "until":{"eq":[{"literal":0},{"literal":1}]},
            "steps":[{"kind":"iteration_outcome","id":"body"}]
        }]
    }]));
    let run = server
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(run.diagnostics.len(), 2);
    assert_eq!(
        run.diagnostics[0].location.field,
        "flow.steps[0].steps[0].max_iterations"
    );
    assert_eq!(
        run.diagnostics[1].location.field,
        "flow.steps[0].max_iterations"
    );
}

#[tokio::test]
async fn guard_after_live_trace_update_exhaustion_uses_the_finalized_span() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let mut fetch = http("https://ok.test");
    fetch["checks"] = json!(vec![json!({"kind":"status","equals":200}); 30]);
    let doc = draft(json!([
        {"kind":"for_each","id":"many","as":"item","items":{"literal":vec![0;100]},
         "max_iterations":100,"steps":[fetch]},
        {"id":"guard","kind":"iteration_outcome","when":{"eq":[{"merge":[{"literal":null}]},{"literal":{}}]}}
    ]));
    let script = Script::returning(vec![HttpResponse::success("{}".into()); 100]);
    let run = server
        .run_with_transport(args(json!({"document":doc})), script.clone())
        .await
        .unwrap();
    assert_eq!(script.calls(), 100);
    assert_eq!(run.diagnostics.len(), 1);
    assert_eq!(run.diagnostics[0].code, "ConditionFailed");
    assert_eq!(run.diagnostics[0].location.field, "flow.steps[1].when");
}

#[tokio::test]
async fn invalid_items_keeps_the_top_level_get_or_coalesce_field() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let missing = json!({"get":{"value":{"literal":{}},"path":["missing"]}});
    for items in [missing.clone(), json!({"coalesce":[missing,missing]})] {
        let doc = draft(json!([{
            "kind":"for_each","id":"rows","as":"row","items":items,"max_iterations":1,
            "steps":[{"kind":"iteration_outcome","id":"body"}]
        }]));
        let run = server
            .run_with_transport(args(json!({"document":doc})), Script::default())
            .await
            .unwrap();
        assert_eq!(run.diagnostics[0].code, "InvalidItems");
        assert_eq!(run.diagnostics[0].location.field, "flow.steps[0].items");
    }
}

#[tokio::test]
async fn failed_bindings_and_invalid_urls_protect_credential_aliases_in_fragment_paths() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("common")).unwrap();
    let file = "common/verify_step.yml";
    let server = configured(dir.path(), &json!({}));
    let mut unresolved = http("");
    unresolved["url"] = json!({"get":{"value":{"literal":{}},"path":["missing"]}});
    let mut form = unresolved.clone();
    form["body"] =
        json!({"kind":"url_encoded","value":{"literal":"token=common%2Fverify_step.yml"}});
    unresolved["headers"] = json!([{"name":"Authorization","value":{"input":"origin"}}]);
    let relative = http("/api?token=common/verify_step.yml");
    let mut signed = relative.clone();
    signed["auth"] = json!({"type":"hmac_sha256","secret":{"literal":"signing-canary"}});
    for (fetch, code, category) in [
        (
            unresolved,
            "UnavailableInput",
            FailureCategory::UnavailableInput,
        ),
        (form, "UnavailableInput", FailureCategory::UnavailableInput),
        (signed, "HttpSigning", FailureCategory::HttpRequest),
        (relative, "HttpTransport", FailureCategory::HostPolicy),
    ] {
        fs::write(
            dir.path().join(file),
            json!({"flow":{"steps":[fetch]}}).to_string(),
        )
        .unwrap();
        let mut source = json!({"document": draft(json!([{"include":file}]))});
        if fetch.get("headers").is_some() {
            source["document"]["flow"]["inputs"] = json!([{"name":"origin"}]);
            source["inputs"] = json!({"origin":format!("Bearer {file}")});
        }
        let run = server
            .run_with_transport(args(source), Script::default())
            .await
            .unwrap();
        let d = &run.diagnostics[0];
        assert_eq!(d.code, code);
        assert_eq!(d.execution.category, category);
        assert_eq!(d.location.file.as_deref(), Some("[REDACTED]"), "{code}");
        let wire = serde_json::to_string(&run).unwrap();
        assert!(
            !wire.contains(file) && !wire.contains("signing-canary"),
            "{wire}"
        );
    }
}

#[tokio::test]
async fn redacted_transport_code_keeps_policy_evidence_and_all_failed_checks() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(dir.path(), &json!({}));
    let mut fetch = http("https://denied.test");
    fetch["checks"] = json!(vec![json!({"kind":"error","equals":"timeout"}); 70]);
    let mut doc = draft(json!([fetch]));
    doc["flow"]["inputs"] = json!([{"name":"private","sensitive":true}]);
    let run = server
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"private":"Http"}})),
            Script::default(),
        )
        .await
        .unwrap();
    assert_eq!(run.diagnostics.len(), 32);
    assert_eq!(run.omitted_diagnostics, 38);
    assert!(!run.omitted_diagnostics_redacted);
    for (index, d) in run.diagnostics.iter().enumerate() {
        assert_eq!(d.execution.category, FailureCategory::HostPolicy);
        assert_eq!(d.execution.check_index, Some(index));
        assert_eq!(d.location.field, format!("flow.steps[0].checks[{index}]"));
        assert!(!d.code.contains("Http"));
    }
}

#[tokio::test]
async fn redacted_items_code_keeps_its_category_and_source_field() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let mut doc = draft(json!([{
        "kind":"for_each","id":"rows","as":"row","items":{"input":"private"},"max_iterations":1,
        "steps":[{"kind":"iteration_outcome","id":"body"}]
    }]));
    doc["flow"]["inputs"] = json!([{"name":"private","sensitive":true}]);
    let run = server
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"private":"Items"}})),
            Script::default(),
        )
        .await
        .unwrap();
    let d = &run.diagnostics[0];
    assert!(!d.code.contains("Items"));
    assert_eq!(d.execution.category, FailureCategory::InvalidItems);
    assert_eq!(d.location.field, "flow.steps[0].items");
}

#[tokio::test]
async fn failed_repeat_predicates_keep_the_field_after_redaction_or_trace_saturation() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let bad = json!({"merge":[{"literal":null}]});
    let decisions = vec![json!({"coalesce":[{"literal":1}]}); 70];
    for (role, predicate) in [
        ("until", json!({"eq":[{"input":"private"},bad]})),
        ("until", json!({"eq":[{"array":decisions},bad]})),
        ("fail_when", json!({"eq":[{"input":"private"},bad]})),
    ] {
        let mut poll = json!({
            "kind":"repeat_until","id":"poll","interval_ms":1,"timeout_ms":1000,"max_iterations":2,
            "until":{"eq":[{"literal":0},{"literal":1}]},
            "steps":[{"kind":"iteration_outcome","id":"body"}]
        });
        poll[role] = predicate;
        let mut doc = draft(json!([poll]));
        doc["flow"]["inputs"] = json!([{"name":"private","sensitive":true}]);
        let run = server
            .run_with_transport(
                args(json!({"document":doc,"inputs":{"private":"predicate-canary"}})),
                Script::default(),
            )
            .await
            .unwrap();
        let d = &run.diagnostics[0];
        assert_eq!(d.code, "ConditionFailed");
        assert_eq!(d.location.field, format!("flow.steps[0].{role}"));
        assert_eq!(d.execution.iteration[0].index, Some(0));
        assert!(!serde_json::to_string(&run)
            .unwrap()
            .contains("predicate-canary"));
    }
}

#[tokio::test]
async fn unavailable_repeat_carry_points_to_the_failed_binding() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    for (initial, field) in [
        (
            json!({"get":{"value":{"literal":{}},"path":["missing"]}}),
            "initial",
        ),
        (json!({"literal":0}), "from"),
    ] {
        let doc = draft(json!([{
            "kind":"repeat_until","id":"poll","interval_ms":1,"timeout_ms":1000,"max_iterations":2,
            "until":{"eq":[{"literal":0},{"literal":1}]},
            "carry":[{"name":"count","initial":initial,"from":{"step":"body","name":"failure_count"}}],
            "steps":[{"kind":"iteration_outcome","id":"body","when":{"eq":[{"literal":0},{"literal":1}]}}]
        }]));
        let run = server
            .run_with_transport(args(json!({"document":doc})), Script::default())
            .await
            .unwrap();
        let d = &run.diagnostics[0];
        assert_eq!(d.code, "UnavailableCarry");
        assert_eq!(d.location.field, format!("flow.steps[0].carry[0].{field}"));
    }
}

#[tokio::test]
async fn credential_matching_the_omission_count_hides_the_number_but_signals_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let mut fetch = http("https://ok.test");
    fetch["headers"] = json!([{"name":"X-Api-Key","value":"418"}]);
    fetch["checks"] = json!(vec![json!({"kind":"status","equals":404}); 450]);
    let run = server
        .run_with_transport(
            args(json!({"document":draft(json!([fetch]))})),
            Script::returning(vec![HttpResponse::success("{}".into())]),
        )
        .await
        .unwrap();
    assert_eq!(run.diagnostics.len(), 32);
    let wire = serde_json::to_value(run).unwrap();
    assert_eq!(wire["omitted_diagnostics_redacted"], true);
    assert!(wire.get("omitted_diagnostics").is_none());
    assert!(!wire.to_string().contains("418"));
}
