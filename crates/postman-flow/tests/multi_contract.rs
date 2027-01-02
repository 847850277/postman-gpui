#![cfg(all(feature = "http", feature = "sql"))]
use futures::{FutureExt, StreamExt};
use postman_flow::{
    kernel::{self, RunOutcome},
    multi::{
        self, CompileOptions, CompiledFlow, DatasourceConfig, DomainSet, MultiEvent, MultiSession,
    },
    sql,
};
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

fn compile(doc: &Value, domains: DomainSet) -> Result<CompiledFlow, multi::FlowProblem> {
    multi::parse_document(&doc.to_string())?.compile(&CompileOptions {
        domains,
        ..Default::default()
    })
}
fn flow(steps: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"contract","steps":steps}})
}
fn sqlite_query() -> Value {
    json!({"id":"query","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT 1"})
}
fn http_get() -> Value {
    json!({"id":"get","kind":"http","method":"GET","url":"http://fixture.test/"})
}
fn with_db(mut doc: Value) -> Value {
    doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
    doc
}
fn collect(items: Value) -> Value {
    json!({"kind":"for_each","id":"each","as":"item","max_iterations":4,"items":{"literal":["x"]},"steps":items})
}

#[test]
fn strict_yaml_rejects_lossy_encodings_and_bounds_source_before_compilation() {
    let source =
        "schema_version: 2\nflow: {name: test, steps: [{kind: iteration_outcome, id: ok}]}\n";
    for tag in ["!private", "!<tag:example.test,2026:private>", "!!unknown"] {
        assert!(
            multi::parse_document(&source.replace("name: test", &format!("name: {tag} test")))
                .is_err()
        );
    }
    let aliased = format!(
        "%TAG !p! tag:example.test,2026:\n---\n{}",
        source.replace("name: test", "name: !p!private test")
    );
    for bad in [
        aliased,
        source.replace("name: test", "name: test, name: overwritten"),
        source.replace("name: test", "2: value"),
        source.replace("name: test", "name: .inf"),
        source.replace("id: ok", "id: ok, extra: true"),
        format!("{source}\nextra: true"),
        format!("{source}datasources: null"),
        source.replace(
            "name: test",
            &format!("name: {}0{}", "[".repeat(100), "]".repeat(100)),
        ),
        format!("{source}#{}", "x".repeat(2 * 1024 * 1024)),
    ] {
        assert!(multi::parse_document(&bad).is_err());
    }
    assert!(multi::parse_document(
        &source.replace("name: test", "name: 'literal !<https://example.test/type>'")
    )
    .is_ok());
}

#[test]
fn tagged_actions_and_projections_reject_stray_fields() {
    let mut bad_sql = sqlite_query();
    bad_sql["path"] = json!("private.sqlite");
    let mut bad_export = sqlite_query();
    bad_export["exports"] = json!({"n":{"projection":{"kind":"row_count","column":"wrong"}}});
    let mut bad_assert = sqlite_query();
    bad_assert["assertions"] =
        json!([{"actual":{"kind":"rows","row":1},"predicate":"eq","expected":{"literal":[]}}]);
    let mut bad_http = http_get();
    bad_http["body"] = json!({"kind":"none","value":"ignored"});
    let mut stray = http_get();
    stray["bindings"] = json!({});
    for bad in [
        bad_sql,
        bad_export,
        bad_assert,
        bad_http,
        stray,
        json!({"kind":"sql_transaction","id":"t","datasource":"db","dialect":"sqlite","transaction":"tx","action":"begin","sql":"begin"}),
    ] {
        let doc = with_db(flow(json!([bad])));
        assert!(compile(&doc, DomainSet::ALL).is_err(), "{doc}");
    }
}

#[test]
fn unavailable_domains_unknown_catalogs_guardrails_and_cross_scope_references_fail_statically() {
    let h = http_get();
    let s = sqlite_query();
    let utility = json!({"id":"outcome","kind":"iteration_outcome"});
    assert!(compile(&flow(json!([utility])), DomainSet::NONE).is_ok());
    assert!(compile(&flow(json!([h])), DomainSet::SQL).is_err());
    assert!(compile(&with_db(flow(json!([s]))), DomainSet::HTTP).is_err());
    assert!(compile(&flow(json!([s])), DomainSet::ALL).is_err());
    let mut wrong = s.clone();
    wrong["dialect"] = json!("mysql");
    let mut syntax = s.clone();
    syntax["sql"] = json!("SELECT (");
    let mut denied = s.clone();
    denied["sql"] = json!("DELETE FROM users WHERE id=1");
    denied["mode"] = json!("write");
    let mut inline = h.clone();
    inline["url"] = json!({"step":"query","output":"undeclared"});
    let mut bad_param = s.clone();
    bad_param["sql"] = json!("SELECT :x");
    bad_param["params"] = json!({"x":{"step":"get","output":"absent"}});
    let mut bad_input = h.clone();
    bad_input["url"] = json!({"concat":[{"input":"unknown"}]});
    let mut child = http_get();
    child["exports"] = json!([{"name":"id","path":"$.id"}]);
    for steps in [
        json!([{"id":"x","kind":"unregistered"}]),
        json!([wrong]),
        json!([syntax]),
        json!([denied]),
        json!([s, inline]),
        json!([h, bad_param]),
        json!([bad_input]),
        json!([{"id":"x","kind":"http","api":"absent"}]),
        json!([collect(json!([child])),{"id":"late","kind":"http","method":"GET","url":{"step":"get","output":"id"}}]),
    ] {
        assert!(
            compile(&with_db(flow(steps.clone())), DomainSet::ALL).is_err(),
            "{steps}"
        );
    }
    let mut unused = flow(json!([utility]));
    unused["apis"] = json!({"broken":{"parameters":["local"],"request":{"method":"GET","url":{"input":"other"}}}});
    assert!(compile(&unused, DomainSet::ALL).is_err());
    let mut deep = utility;
    for i in 0..4 {
        deep = collect(json!([deep]));
        deep["id"] = json!(format!("loop{i}"));
        deep["as"] = json!(format!("item{i}"));
    }
    assert!(compile(&flow(json!([deep])), DomainSet::ALL).is_err());
}

#[test]
fn schema_variants_and_references_are_local_and_domain_scoped() {
    for (domains, http, sql) in [
        (DomainSet::ALL, true, true),
        (DomainSet::HTTP, true, false),
        (DomainSet::SQL, false, true),
        (DomainSet::NONE, false, false),
    ] {
        let schema = multi::multi_flow_schema_json(domains);
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert_eq!(schema["properties"].get("apis").is_some(), http);
        assert_eq!(schema["properties"].get("datasources").is_some(), sql);
        assert_eq!(validator.is_valid(&flow(json!([http_get()]))), http);
        assert_eq!(validator.is_valid(&flow(json!([sqlite_query()]))), sql);
        assert_eq!(validator.is_valid(&flow(json!([{"id":"begin","kind":"sql_transaction","dialect":"sqlite","datasource":"main","action":"begin","transaction":"t"}]))),sql);
        assert!(validator.is_valid(&flow(json!([{"id":"state","kind":"iteration_outcome"}]))));
        assert!(!validator.is_valid(&flow(json!([{"id":"other","kind":"other"}]))));
        for source in [
            include_str!("../examples/multi_domain/api_db_verification.flow.yaml"),
            include_str!("../examples/multi_domain/accounts.flow.yaml"),
            include_str!("../examples/multi_domain/binance_price_monitor.flow.yaml"),
            include_str!("../examples/multi_domain/controlled_batch_renewal.flow.yaml"),
        ] {
            let doc: Value = yaml_serde::from_str(source).unwrap();
            assert_eq!(
                validator.is_valid(&doc),
                http && sql,
                "{:?}",
                validator.iter_errors(&doc).next().map(|e| e.to_string())
            );
        }
    }
}

#[test]
fn shared_datasource_profile_covers_each_documents_requirements() {
    let check = |doc: &Value, actual: Value| {
        let catalog = sql::SqlCompileCatalog {
            profiles: [("db".into(), serde_json::from_value(actual).unwrap())].into(),
        };
        multi::parse_document(&doc.to_string())
            .unwrap()
            .compile(&CompileOptions {
                catalog: Some(Arc::new(catalog)),
                ..Default::default()
            })
    };
    let shared = json!({
        "dialect": "sqlite",
        "sensitive": true,
        "write_policy": {"update": true, "table_allowlist": ["roster", "audit"]}
    });
    let mut doc = with_db(flow(json!([sqlite_query()])));
    check(&doc, shared.clone()).unwrap();

    let update = &mut doc["flow"]["steps"][0];
    update["sql"] = json!("UPDATE roster SET active = 1 WHERE id = 1");
    update["mode"] = json!("write");
    assert!(matches!(
        check(&doc, shared.clone()),
        Err(multi::FlowProblem::Compile(_))
    ));

    doc["datasources"]["db"] = json!({
        "dialect": "sqlite",
        "sensitive": true,
        "write_policy": {"update": true, "table_allowlist": ["roster"]}
    });
    check(&doc, shared.clone()).unwrap();
    for (field, value) in [
        ("dialect", json!("mysql")),
        ("sensitive", json!(false)),
        ("write_policy", json!({"table_allowlist": ["roster"]})),
        (
            "write_policy",
            json!({"update": true, "table_allowlist": ["audit"]}),
        ),
    ] {
        let mut actual = shared.clone();
        actual[field] = value;
        assert!(
            matches!(check(&doc, actual), Err(multi::FlowProblem::Document(_))),
            "{field}"
        );
    }
    for op in ["insert", "delete", "upsert"] {
        let mut required = doc.clone();
        required["datasources"]["db"]["write_policy"][op] = json!(true);
        assert!(
            matches!(
                check(&required, shared.clone()),
                Err(multi::FlowProblem::Document(_))
            ),
            "{op}"
        );
    }
}

#[test]
fn config_paths_and_credentials_are_private_and_metadata_is_checked_before_io() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private.sqlite");
    let profile = sql::DatasourceProfile::sqlite(&path, Default::default());
    let config = sql::SqlRuntime::new([("db".into(), profile.clone())].into());
    for mismatch in [
        json!({"dialect":"mysql"}),
        json!({"dialect":"sqlite","sensitive":true}),
        json!({"dialect":"sqlite","write_policy":{"update":true}}),
    ] {
        let mut doc = flow(json!([http_get()]));
        doc["datasources"] = json!({"db":mismatch});
        let parsed = multi::parse_document(&doc.to_string()).unwrap();
        assert!(parsed
            .compile(&CompileOptions {
                catalog: Some(config.catalog()),
                ..Default::default()
            })
            .is_err());
        let compiled = compile(&doc, DomainSet::ALL).unwrap();
        assert!(multi::execute_document(
            compiled,
            Pending(&AtomicBool::new(false)),
            MultiSession {
                sql: Some(config.clone()),
                ..Default::default()
            }
        )
        .is_err());
    }
    let env = "POSTMAN_FLOW_F4_TEST_DSN";
    std::env::set_var(env, "mysql://user:mysqlPrivate@127.0.0.1:1/business");
    let mut ds = DatasourceConfig::default();
    ds.add_file(&format!("datasources: {{a: {{dialect: mysql, url_env: {env}}}, b: {{dialect: sqlite, path: hiddenPrivate.sqlite}}}}"),dir.path()).unwrap();
    std::env::remove_var(env);
    assert_eq!(ds.runtime().catalog().profiles.len(), 2);
    for msg in [
        format!("{ds:?}"),
        format!("{:?}", ds.runtime()),
        format!("{profile}"),
    ] {
        for secret in [
            "mysqlPrivate",
            "hiddenPrivate",
            "private.sqlite",
            "127.0.0.1",
        ] {
            assert!(!msg.contains(secret));
        }
    }
    for field in ["url", "url_env", "path", "password"] {
        let mut doc = with_db(flow(json!([sqlite_query()])));
        doc["datasources"]["db"][field] = json!("sensitive-canary");
        let err = multi::parse_document(&doc.to_string())
            .err()
            .expect("metadata only");
        assert!(!err.to_string().contains("sensitive-canary"));
    }
    assert_eq!(profile.pool_snapshot().acquired, 0);
    assert!(!path.exists());
}

struct Random;
impl kernel::RandomProvider for Random {
    fn uuid(&self) -> uuid::Uuid {
        uuid::Uuid::nil()
    }
    fn random_int(&self) -> u64 {
        123
    }
}
struct TypedEcho;
impl HttpTransport for TypedEcho {
    async fn execute(&self, r: Request, o: RequestOptions) -> Result<HttpResponse, HttpError> {
        assert_eq!(o.timeout_ms, Some(1234));
        let body: Value = serde_json::from_str(r.body.as_text().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"ratio":"1.0206","timestamp":"2025-01-02T03:04:05+08:00","ok":true,"nested":[123,{"null":null}],"failures":[]})
        );
        Ok(HttpResponse::new(
            201,
            vec![],
            json!({"value":123}).to_string(),
        ))
    }
}

#[tokio::test]
async fn typed_http_body_decimal_calc_random_and_nested_repeat_carry_use_kernel_scope() {
    let d = r#"
schema_version: 2
flow:
  name: typed
  inputs:
    - name: exact
      default: {typed: {sensitive: false, value: {type: decimal, value: {coefficient: '10206', scale: 2}}}}
    - name: at
      default: {typed: {sensitive: false, value: {type: timestamp, value: {value: '2025-01-02T03:04:05+08:00', timezone: null}}}}
  steps:
    - kind: for_each
      id: outer
      as: n
      items: {literal: [100]}
      max_iterations: 1
      steps:
        - kind: repeat_until
          id: poll
          max_iterations: 2
          interval_ms: 1
          timeout_ms: 10000
          carry: [{name: carried, initial: {literal: 0}, from: {step: echo, name: value}}]
          until: {eq: [{step: echo, output: value}, {literal: 123}]}
          steps:
            - kind: http
              id: echo
              when: {eq: [{input: carried}, {literal: 0}]}
              method: POST
              url: http://fixture.test/
              options: {timeout_ms: 1234}
              body:
                kind: json
                value:
                  object:
                    ratio: {calc: 'round(exact / n, 4)'}
                    timestamp: {input: at}
                    ok: {literal: true}
                    nested: {array: [{input: $randomInt}, {object: {'null': {literal: null}}}]}
                    failures: {iteration_failures: true}
              checks: [{kind: status, equals: 201}]
              exports: [{name: value, path: $.value}]
  outputs: [{name: exact_sum, value: {calc: '0.1 + 0.2'}}]
"#;
    let p = multi::parse_document(d)
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let mut run = multi::execute_document(
        p,
        TypedEcho,
        MultiSession {
            random: Arc::new(Random),
            ..Default::default()
        },
    )
    .unwrap();
    while let Some(event) = run.next().await {
        if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = event.unwrap() {
            assert_eq!(report.outcome, RunOutcome::Succeeded, "{report:?}");
            assert_eq!(
                report.outputs["exact_sum"].to_json(),
                json!({"$flow":"decimal","value":"0.3"})
            );
            return;
        }
    }
    panic!("missing terminal report");
}

struct Pending<'a>(&'a AtomicBool);
impl HttpTransport for Pending<'_> {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        self.0.store(true, Ordering::SeqCst);
        futures::future::pending().await
    }
}

#[tokio::test]
async fn composite_hooks_roll_back_on_finish_cancel_and_stream_drop() {
    struct FailingExporter;
    impl multi::TraceExporter for FailingExporter {
        type Error = &'static str;
        fn export(&mut self, trace: &multi::ExecutionTrace) -> Result<(), Self::Error> {
            assert!(!serde_json::to_string(trace).unwrap().contains("INSERT"));
            Err("offline")
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tx.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE entries(id INTEGER)")
        .unwrap();
    let profile = sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["entries"]));
    let runtime = sql::SqlRuntime::new(BTreeMap::from([("db".into(), profile.clone())]));
    for termination in ["drop", "cancel", "finish"] {
        let mut steps = vec![
            json!({"kind":"sql_transaction","id":"begin","action":"begin","transaction":"tx","mode":"write","datasource":"db","dialect":"sqlite"}),
            json!({"kind":"sql","id":"insert","sql":"INSERT INTO entries VALUES (1)","transaction":"tx","mode":"write","datasource":"db","dialect":"sqlite"}),
        ];
        if termination != "finish" {
            steps.push(http_get());
        }
        let mut doc = flow(json!(steps));
        doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["entries"]}}});
        let p = compile(&doc, DomainSet::ALL).unwrap();
        let polled = AtomicBool::new(false);
        let before = profile.pool_snapshot();
        let mut builder = multi::ExecutionTraceBuilder::new(&p, Default::default());
        let mut run = multi::execute_document(
            p.clone(),
            Pending(&polled),
            MultiSession {
                sql: Some(runtime.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(profile.pool_snapshot(), before);
        if termination != "finish" {
            loop {
                let item = run.next().await.unwrap();
                builder.observe(&item, Some(&run));
                if matches!(
                    item.unwrap(),
                    MultiEvent::Http(postman_flow::FlowEvent::RequestPrepared { .. })
                ) {
                    break;
                }
            }
            assert!(run.next().now_or_never().is_none());
            assert!(polled.load(Ordering::SeqCst));
            assert_eq!(profile.pool_snapshot().active, 1);
            if termination == "cancel" {
                run.cancellation_token().unwrap().cancel();
            }
        }
        let mut outcome = None;
        if termination != "drop" {
            while let Some(event) = run.next().await {
                builder.observe(&event, Some(&run));
                if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) =
                    event.unwrap()
                {
                    outcome = Some(report.outcome);
                    if termination == "finish" {
                        assert_eq!(report.failures[0].origin, kernel::FailureOrigin::RunFinish);
                    }
                }
            }
            assert_eq!(
                outcome,
                Some(if termination == "cancel" {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Failed
                })
            );
        }
        drop(run);
        let trace = builder.finish();
        assert_eq!(trace.summary.outcome, outcome);
        assert_eq!(trace.spans[1].name, "flow.step.sql_transaction");
        assert_eq!(trace.spans[2].name, "flow.step.sql");
        if termination == "finish" {
            assert_eq!(
                trace.summary.first_failure.unwrap().origin,
                kernel::FailureOrigin::RunFinish
            );
        }
        assert_eq!(
            multi::TraceExporter::export(&mut FailingExporter, &trace),
            Err("offline")
        );
        assert_eq!(trace.summary.outcome, outcome);
        assert_eq!(profile.pool_snapshot().active, 0);
        if termination == "drop" {
            assert_eq!(profile.pool_snapshot().discarded, before.discarded + 1);
        }
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

struct BodyProbe(&'static str);
impl HttpTransport for BodyProbe {
    async fn execute(
        &self,
        request: Request,
        _: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        assert_eq!(request.body.as_text(), Some(self.0));
        Ok(HttpResponse::new(200, vec![], String::new()))
    }
}
#[tokio::test]
async fn version_dispatch_preserves_v1_codec_and_floating_point_semantics() {
    let request = json!({"method":"POST","url":{"literal":"http://fixture.test"},"body":{"kind":"json","value":{"calc":"0.1 + 0.2"}}});
    let mut legacy = request.clone();
    legacy["kind"] = json!("http");
    let doc = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{"id":"sum","request":legacy}]}});
    let source = doc.to_string();
    let direct = postman_flow::parse_flow_yaml(&source).unwrap();
    let parsed = multi::parse_document(&source).unwrap();
    let multi::Document::V1(v1) = &parsed else {
        panic!("v1 dispatch")
    };
    assert_eq!(
        postman_flow::write_flow_yaml(v1).unwrap(),
        postman_flow::write_flow_yaml(&direct).unwrap()
    );
    let legacy = parsed.compile(&Default::default()).unwrap();
    let mut typed = request;
    typed["id"] = json!("sum");
    typed["kind"] = json!("http");
    let typed = compile(&flow(json!([typed])), DomainSet::HTTP).unwrap();
    for (plan, wire) in [(legacy, "0.30000000000000004"), (typed, r#""0.3""#)] {
        let events = multi::execute_document(plan, BodyProbe(wire), Default::default())
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        match events.last().unwrap().as_ref().unwrap() {
            MultiEvent::Http(postman_flow::FlowEvent::FlowFinished { success, .. }) => {
                assert!(success)
            }
            MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) => {
                assert_eq!(report.outcome, RunOutcome::Succeeded)
            }
            other => panic!("unexpected terminal event {other:?}"),
        }
    }
}

#[tokio::test]
async fn signed_catalog_requests_redact_custom_signature_and_echoed_values() {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    struct Signed<'a>(&'a str);
    impl HttpTransport for Signed<'_> {
        async fn execute(&self, r: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            assert_eq!(r.url, "http://example.test/pay?asset=BTC");
            assert_eq!(
                r.body.as_text().unwrap(),
                format!("amount=0.3&proof={}", self.0)
            );
            Ok(HttpResponse::new(
                200,
                vec![],
                json!({"receipt":self.0,"public":"x".repeat(20*1024)}).to_string(),
            ))
        }
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(b"private-signing-value").unwrap();
    mac.update(b"asset=BTCamount=0.3");
    let signature = hex::encode(mac.finalize().into_bytes());
    let source = r#"
schema_version: 2
apis:
  pay:
    parameters: [sum, signing_key]
    request:
      method: POST
      url: http://example.test/pay?asset=BTC
      body: {kind: url_encoded, value: {concat: ["amount=", {input: sum}]}}
      auth: {type: hmac_sha256, param: proof, secret: {input: signing_key}}
flow:
  name: signed
  steps:
    - kind: http
      id: pay
      api: pay
      bindings: {sum: {calc: "0.1 + 0.2"}, signing_key: private-signing-value}
      checks: [{kind: status, equals: 200}]
      exports: [{name: receipt, path: $.receipt}, {name: public, path: $.public}]
  outputs: [{name: receipt, value: {step: pay, output: receipt}}, {name: public, value: {step: pay, output: public}}]
"#;
    let plan = multi::parse_document(source)
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let mut events = multi::execute_document(plan, Signed(&signature), Default::default()).unwrap();
    let mut terminal = false;
    while let Some(event) = events.next().await {
        let event = event.unwrap();
        let inspected = format!("{event:?}");
        assert!(!inspected.contains("private-signing-value") && !inspected.contains(&signature));
        if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = event {
            assert_eq!(report.outcome, RunOutcome::Succeeded);
            assert_eq!(report.outputs["receipt"].inspection(), "[REDACTED]");
            assert_eq!(report.outputs["public"].inspection(), "x".repeat(20 * 1024));
            terminal = true;
        }
    }
    assert!(terminal);
}

#[test]
fn postgres_catalog_keeps_connections_out_of_flow_documents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profiles.yaml");
    for scheme in ["postgres", "postgresql"] {
        let url = format!("{scheme}://role:private%40canary@127.0.0.1:1/accounts?sslmode=require");
        std::fs::write(&path,format!("datasources:\n  live: {{dialect: postgres, url: '{url}', sensitive: true}}\n  draft: {{dialect: postgres}}")).unwrap();
        let mut protected = vec![];
        let (config, catalog) = DatasourceConfig::load_catalog(std::slice::from_ref(&path), |s| {
            protected.push(s.to_owned())
        })
        .unwrap();
        assert!(protected.contains(&url));
        assert_eq!(catalog.profiles.len(), 2);
        assert_eq!(catalog.profiles["live"].dialect, sql::SqlDialect::Postgres);
        assert!(catalog.profiles["live"].sensitive);
        assert_eq!(config.runtime().catalog().profiles.len(), 1);
        assert!(!format!("{config:?} {catalog:?}").contains("canary"));
    }
    for fields in [
        "",
        ", url_env: POSTMAN_FLOW_MISSING_PG_364",
        ", url: 'postgres://host/db', url_env: SECRET",
        ", url: null",
        ", url: 'postgres://host/db', url_env: null",
        ", url: 'mysql://role:canary@host/db'",
        ", url: 'postgres://role:canary@host/db?sslmode=bogus'",
        ", path: canary",
    ] {
        let mut cfg = DatasourceConfig::default();
        let err = cfg
            .add_file(
                &format!("datasources: {{db: {{dialect: postgres{fields}}}}}"),
                dir.path(),
            )
            .unwrap_err();
        assert!(!err.contains("canary"));
    }
    for key in ["url", "url_env"] {
        let mut doc = flow(json!([http_get()]));
        doc["datasources"] = json!({"db":{"dialect":"postgres",key:"private-canary"}});
        let err = multi::parse_document(&doc.to_string())
            .err()
            .expect("metadata only");
        assert!(!err.to_string().contains("canary"));
    }
}
