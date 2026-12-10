use postman_flow::DomainSet;
use postman_flow_mcp::*;
use postman_http::{
    request::{HttpMethod, MultipartPart, RedirectPolicy, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use rmcp::handler::server::wrapper::Parameters;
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

#[tokio::test]
async fn converted_and_encoded_outputs_never_expose_sensitive_originals() {
    let dir = tempfile::tempdir().unwrap();
    let host = configured(dir.path(), &json!({}));
    let doc: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/encoding.flow.yml"
    ))
    .unwrap();
    let result = host
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["id"], "9007199254740993");
    assert_eq!(result.outputs["component"], "[REDACTED]");
    assert_eq!(result.outputs["form"], "[REDACTED]");
    let json = serde_json::to_string(&result).unwrap();
    for s in ["synthetic value", "synthetic%20value", "synthetic+value"] {
        assert!(!json.contains(s));
    }
    let result = host
        .run_with_transport(
            args(json!({"document":doc,"inputs":{"id":"synthetic-invalid-value"}})),
            Script::default(),
        )
        .await
        .unwrap();
    assert_eq!(result.outcome, "failed");
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("synthetic-invalid-value"));
}

#[tokio::test]
async fn pure_assertions_run_without_transport_and_have_distinct_failure_codes() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(dir.path(), &json!({}));
    for (condition, expected) in [
        (json!({"eq":[{"literal":1},{"literal":1}]}), None),
        (
            json!({"eq":[{"literal":1},{"literal":2}]}),
            Some("AssertionFailed"),
        ),
        (
            json!({"eq":[{"len":{"literal":null}},{"literal":0}]}),
            Some("AssertionEvaluation"),
        ),
    ] {
        let mock = Script::default();
        let result=server.run_with_transport(args(json!({"document":draft(json!([{"id":"check","kind":"assert","condition":condition}]))})),mock.clone()).await.unwrap();
        assert_eq!(mock.calls(), 0);
        assert_eq!(
            result.outcome,
            if expected.is_some() {
                "failed"
            } else {
                "succeeded"
            }
        );
        assert_eq!(
            result.diagnostics.first().map(|d| d.code.as_str()),
            expected
        );
    }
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

#[tokio::test]
async fn disabled_gate_precedes_source_io_and_policy_is_host_only() {
    let temp = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(temp.path(), None).unwrap();
    let result = server
        .run_flow(Parameters(args(json!({"path":"../missing.flow.yaml"}))))
        .await;
    assert!(result.err().unwrap().contains("execution disabled"));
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
    let p = policy_file(temp.path(), &json!({}));
    for (enabled, policy) in [(true, None), (false, Some(p))] {
        assert!(FlowMcpServer::with_config(FlowMcpConfig {
            root: temp.path().into(),
            enable_run: enabled,
            policy,
            ..Default::default()
        })
        .is_err());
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
        .get_dsl_schema(Parameters(SchemaArguments::default()))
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
async fn invalid_json_templates_are_rejected_before_saving_or_sql_writes() {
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
        let validation = server.validate_flow(Parameters(source)).unwrap().0;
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

        let save_error = server
            .create_flow(Parameters(CreateFlowArguments {
                path: "rejected.flow.yaml".into(),
                document: serde_json::from_value(doc.clone()).unwrap(),
                overwrite: false,
            }))
            .err()
            .unwrap();
        assert!(!temp.path().join("rejected.flow.yaml").exists());
        let mock = Script::default();
        let run_error = server
            .run_with_transport(args(json!({"document":doc})), mock.clone())
            .await
            .err()
            .unwrap();
        for error in [save_error, run_error] {
            assert!(error.contains("InvalidRequest"));
            assert!(error.contains(field));
            assert!(!error.contains("private-body-canary"));
        }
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

#[tokio::test]
async fn host_timeout_drains_cleanup_and_reports_its_separate_budget() {
    for stalled_cleanup in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let server = configured(
            dir.path(),
            &json!({"http_allowlist":[{"schemes":["https"],"host":"example.test"}],"budgets":{"run_timeout_ms":20,"cleanup_timeout_ms":20}}),
        );
        let mut request = http("https://example.test/pending");
        let mut cleanup = if stalled_cleanup {
            http("https://example.test/release")
        } else {
            json!({"kind":"iteration_outcome"})
        };
        cleanup["id"] = json!("release");
        request["finally"] = json!({"steps":[cleanup]});
        let result = server
            .run_with_transport(
                args(json!({"document":draft(json!([request]))})),
                Stall::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.outcome, "timed_out");
        assert_eq!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "HostCleanupTimeout"),
            stalled_cleanup
        );
        if !stalled_cleanup {
            assert_eq!(result.cleanup.len(), 1);
            assert!(result.cleanup[0].success);
        }
    }
}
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
    assert_eq!(output.diagnostics[0].code, "RunTimeout");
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
async fn v1_uses_the_same_network_gate_and_redacts_legacy_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let server = configured(
        dir.path(),
        &json!({"http_allowlist":[{"schemes":["https"],"host":"ok.test"}]}),
    );
    let mut doc = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{"id":"s","request":{"kind":"http","method":"GET","url":{"literal":"https://ok.test/"}},"exports":[{"name":"token","path":"$.token","sensitive":true}]}],"outputs":[{"name":"result","value":{"output":{"step":"s","name":"token"}}}]}});
    let mock = Script::returning(vec![HttpResponse::success(
        r#"{"token":"legacy-secret"}"#.into(),
    )]);
    let result = server
        .run_with_transport(args(json!({"document":doc})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["result"], "[REDACTED]");
    doc["flow"]["steps"][0]["request"]["url"] = json!({"literal":"https://blocked.test/"});
    let result = server
        .run_with_transport(args(json!({"document":doc})), mock.clone())
        .await
        .unwrap();
    assert_eq!(result.outcome, "failed");
    assert_eq!(mock.calls(), 1);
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
    let server = configured(temp.path(), &config);
    let doc = json!({"schema_version":2,"flow":{"name":"private-user","inputs":[{"name":"data"}],"steps":[{"kind":"iteration_outcome","id":"private-db.sqlite"}],"outputs":[{"name":"public_value","value":{"input":"data"}}]}});
    let result=server.run_with_transport(args(json!({"document":doc,"inputs":{"data":["p@ss-canary",temp.path().join("private-db.sqlite")]}})),Script::default()).await.unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["public_value"], "[REDACTED]");
    assert_eq!(result.flow_name, "[REDACTED]");
    assert_eq!(result.steps[0].id, "[REDACTED]");
    assert!(!serde_json::to_string(&result).unwrap().contains("canary"));
}

#[tokio::test]
async fn module_execution_returns_source_identity_and_only_protected_values() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("modules")).unwrap();
    fs::write(
        dir.path().join("modules/encode.flow.yml"),
        include_str!("../../postman-flow/tests/fixtures/modules/encode.flow.yml"),
    )
    .unwrap();
    let server = configured(dir.path(), &json!({}));
    let source = include_str!("../../postman-flow/tests/fixtures/modules/entry.flow.yml");
    let result = server
        .run_with_transport(args(json!({"yaml":source})), Script::default())
        .await
        .unwrap();
    assert_eq!(result.outcome, "succeeded");
    assert_eq!(result.outputs["result"], "[REDACTED]");
    let child = result
        .steps
        .iter()
        .find(|s| s.id == "encode::validate")
        .unwrap();
    assert_eq!(
        child.source.as_ref().unwrap().file,
        "modules/encode.flow.yml"
    );
    assert_eq!(child.group_path, ["encode"]);
    let text = serde_json::to_string(&result).unwrap();
    assert!(!text.contains("synthetic module") && !text.contains("synthetic%20module"));
}

#[tokio::test]
async fn classifications_retain_counts_reasons_and_original_failures_without_io() {
    let dir = tempfile::tempdir().unwrap();
    let host = configured(dir.path(), &json!({}));
    let doc: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/outcomes.flow.yml"
    ))
    .unwrap();
    for (ready, actual, kind) in [
        (false, 1, "blocked"),
        (true, 1, "xfail"),
        (true, 2, "xpass"),
    ] {
        let mock = Script::default();
        let result = host
            .run_with_transport(
                args(json!({"document":doc,"inputs":{"ready":ready,"actual":actual}})),
                mock.clone(),
            )
            .await
            .unwrap();
        assert_eq!(mock.calls(), 0);
        let v = serde_json::to_value(&result).unwrap();
        assert_eq!(v["outcomes"]["counts"][kind], 1);
        if ready {
            assert_eq!(v["steps"][0]["outcome"], kind);
            assert_eq!(
                v["steps"][0]["classification"]["known_issue"]["reference"],
                "#123"
            );
            assert_eq!(v["cleanup"][0]["success"], true);
        } else {
            assert_eq!(result.outcome, "blocked");
            assert!(result.outputs.is_empty() && result.cleanup.is_empty());
            assert_eq!(
                v["steps"][0]["classification"]["reason"],
                "Required sample is available"
            );
        }
    }
    let secret = "synthetic-outcome-secret";
    let doc = json!({"schema_version":2,"flow":{"name":"Redaction","inputs":[{"name":"credential","default":secret,"sensitive":true}],"steps":[{"id":"check","kind":"assert","condition":{"eq":[{"input":"credential"},{"literal":"different"}]},"known_issue":{"reference":secret,"reason":secret,"expected":{"code":"AssertionFailed","assertions":["condition"]}}}]}});
    let result = host
        .run_with_transport(args(json!({"document":doc})), Script::default())
        .await
        .unwrap();
    assert!(!serde_json::to_string(&result).unwrap().contains(secret));
    assert!(!format!("{result:?}").contains(secret));
}
