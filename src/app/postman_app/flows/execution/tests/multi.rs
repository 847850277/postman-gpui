use super::*;
use postman_flow::{multi as m, sql};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

fn database() -> (tempfile::TempDir, sql::DatasourceProfile, sql::SqlRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE entries(id INTEGER)")
        .unwrap();
    let profile = sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["entries"]));
    let runtime = sql::SqlRuntime::new(BTreeMap::from([("db".into(), profile.clone())]));
    (dir, profile, runtime)
}
fn source(steps: serde_json::Value) -> m::Document {
    m::parse_document(&json!({"schema_version":2,
        "datasources":{"db":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["entries"]}}},
        "flow":{"name":"Mixed runtime", "steps":steps}
    }).to_string()).unwrap()
}

#[tokio::test]
async fn transformed_secret_outputs_stay_redacted_in_desktop_projection() {
    let doc = m::parse_document(include_str!(
        "../../../../../../crates/postman-flow/tests/fixtures/encoding.flow.yml"
    ))
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        doc.compile(&Default::default()).unwrap(),
        controlled(Ok(HttpResponse::new(200, vec![], "".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Succeeded);
    let output = run.results.outputs_json().unwrap();
    for s in ["synthetic value", "synthetic%20value", "synthetic+value"] {
        assert!(!output.contains(s));
    }
    assert!(output.contains("9007199254740993"));
}

#[tokio::test]
async fn pure_assertion_projects_checks_without_http_work() {
    let doc = m::parse_document(include_str!(
        "../../../../../../crates/postman-flow/tests/fixtures/assert.flow.yml"
    ))
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), false);
    let requests = transport.requests.clone();
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        doc.compile(&Default::default()).unwrap(),
        transport,
        MultiSession::default(),
        cancelled,
        sender,
    ));
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Succeeded);
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(run
        .results
        .nodes
        .iter()
        .any(|n| n.step == "invariant" && n.check_count == 1 && n.checks[0].success));
}

#[tokio::test]
async fn group_and_flow_cleanup_results_keep_their_scope_paths() {
    let doc = m::parse_document(include_str!(
        "../../../../../../crates/postman-flow/tests/fixtures/cleanup.flow.yml"
    ))
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        doc.compile(&Default::default()).unwrap(),
        controlled(Ok(HttpResponse::new(200, vec![], "".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Succeeded);
    for path in [
        "scenario / poll / Iteration 1 / observe",
        "scenario / poll / step_cleanup",
        "scenario / group_cleanup",
        "flow_cleanup",
        "$flow",
    ] {
        assert!(
            run.results
                .nodes
                .iter()
                .any(|n| n.path == path && n.status == Status::Succeeded),
            "missing {path}"
        );
    }
}

#[tokio::test]
async fn cancelled_desktop_run_drains_and_projects_cleanup() {
    let doc=m::parse_document(&json!({"schema_version":2,"flow":{"name":"Cleanup","steps":[{"kind":"http","id":"wait","method":"GET","url":"https://example.test/","finally":{"steps":[{"kind":"iteration_outcome","id":"clean"}]}}]}}).to_string()).unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), true);
    let requests = transport.requests.clone();
    let (sender, mut receiver) = mpsc::channel(64);
    let (cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        doc.compile(&Default::default()).unwrap(),
        transport,
        MultiSession::default(),
        cancelled,
        sender,
    ));
    tokio::time::timeout(Duration::from_secs(3), async {
        while requests.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.send(()).unwrap();
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Cancelled);
    assert!(run
        .results
        .nodes
        .iter()
        .any(|n| n.step == "clean" && n.status == Status::Succeeded));
    assert!(run
        .results
        .nodes
        .iter()
        .any(|n| n.values.iter().any(|v| v.name == "Cleanup")));
}

#[tokio::test]
async fn legacy_output_failures_keep_redacted_diagnostic_details() {
    let source = r#"schema_version: 1
flow:
  name: Output failure
  steps:
    - id: skipped
      when: {eq: [{literal: 1}, {literal: 2}]}
      request: {kind: http, method: GET, url: {literal: 'https://example.test'}}
      exports: [{name: value, path: '$.value'}]
  outputs: [{name: output-SYNTH, value: {output: {step: skipped, name: value}}}]
"#;
    let doc = m::parse_document(source).unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let mut inspector = postman_flow::protocol::HttpInspector::default();
    inspector.protect("output-SYNTH");
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(super::super::multi::drive(
        doc.compile(&Default::default()).unwrap(),
        controlled(Ok(HttpResponse::new(200, vec![], "{}".into())), false),
        MultiSession::default(),
        inspector,
        cancelled,
        sender,
    ));
    let mut diagnostic = None;
    let mut finished = None;
    while let Some(message) = receiver.recv().await {
        match message {
            Message::Diagnostic { code, value, .. } => {
                assert_eq!(code, "RunFailed");
                let raw = value.value().unwrap();
                assert!(raw["message"].as_str().is_some_and(|s| !s.is_empty()));
                assert!(!value.json().unwrap().contains("SYNTH"));
                assert!(value.redacted_paths().contains(&"/message".into()));
                diagnostic = Some(value);
            }
            Message::Cancelling => run.cancelling(),
            Message::Finished(status) => {
                finished = Some(status);
                break;
            }
            Message::Event(event, observed) => {
                run.event(event, observed);
            }
            _ => {}
        }
    }
    worker.await.unwrap();
    assert!(
        diagnostic.is_some(),
        "Flow output failure must explain why the run failed"
    );
    assert_eq!(finished, Some(Status::Failed));
}

#[tokio::test]
async fn sql_failures_in_continue_loops_keep_scoped_structured_evidence() {
    let (_dir, _, runtime) = database();
    let doc = source(json!([{
        "id":"loop", "kind":"for_each", "items":{"literal":[1,2]}, "as":"item", "max_iterations":2, "on_error":"continue",
        "steps":[
            {"id":"query", "kind":"sql", "datasource":"db", "dialect":"sqlite", "sql":"SELECT id FROM missing_table",
                "exports":{"data":{"projection":{"kind":"rows"}}}},
            {"id":"outcome", "kind":"iteration_outcome"}
        ]
    } ]));
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let plan = doc
        .compile(&m::CompileOptions {
            catalog: Some(runtime.catalog()),
            ..Default::default()
        })
        .unwrap();
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), false);
    let requests = transport.requests.clone();
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        transport,
        MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let logs = finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(run.status, Status::CompletedWithErrors);
    let failures: Vec<_> = run
        .results
        .nodes
        .iter()
        .filter(|n| n.step == "query")
        .collect();
    assert_eq!(failures.len(), 2);
    assert_ne!(failures[0].path, failures[1].path);
    for node in failures {
        assert_eq!(node.owner, "loop");
        assert_eq!(node.status, Status::Failed);
        let error = node.values.iter().find(|v| v.name == "Error").unwrap();
        assert!(error.value.value().unwrap()["code"].is_string());
        assert!(!error.value.json().unwrap().contains("missing_table"));
    }
    assert!(logs.iter().any(|s| s.contains("Sql")));
}

#[tokio::test]
async fn cancelling_mixed_run_rolls_back_sql_before_acknowledging_completion() {
    let (dir, profile, runtime) = database();
    let doc = source(json!([
        {"id":"begin", "kind":"sql_transaction", "datasource":"db", "dialect":"sqlite", "mode":"write", "action":"begin", "transaction":"t"},
        {"id":"insert", "kind":"sql", "datasource":"db", "dialect":"sqlite", "mode":"write", "transaction":"t", "sql":"INSERT INTO entries VALUES (1)"},
        {"id":"wait", "kind":"http", "method":"GET", "url":"https://example.test"}
    ]));
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let plan = doc
        .compile(&m::CompileOptions {
            catalog: Some(runtime.catalog()),
            ..Default::default()
        })
        .unwrap();
    let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), true);
    let requests = transport.requests.clone();
    let (sender, mut receiver) = mpsc::channel(64);
    let (cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        transport,
        MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    tokio::time::timeout(Duration::from_secs(3), async {
        while requests.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.send(()).unwrap();
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(profile.pool_snapshot().active, 0);
    let db = rusqlite::Connection::open(dir.path().join("db.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM entries", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn datasource_password_is_redacted_from_http_details_and_outputs() {
    // Resolve a real host configuration; no database connection is needed.
    #[derive(serde::Deserialize)]
    struct Config {
        datasources: m::DatasourceProfiles,
    }
    let config: Config = yaml_serde::from_str(
        "datasources: {db: {dialect: mysql, url: 'mysql://user:datasource-SYNTH@localhost/db'}}\n",
    )
    .unwrap();
    let mut inspector = postman_flow::protocol::HttpInspector::default();
    let config = config
        .datasources
        .resolve(std::path::Path::new("."), |s| inspector.protect(s))
        .unwrap();
    assert!(inspector.is_sensitive("echo", &json!("datasource-SYNTH")));

    for source in [
        r#"schema_version: 1
flow:
  name: Datasource secret echo
  steps:
    - id: fetch
      request:
        kind: http
        method: GET
        url: {literal: 'https://example.test'}
        headers: [{name: {literal: X-Echo}, value: {literal: datasource-SYNTH}}]
      exports: [{name: echo, path: '$.echo'}]
  outputs: [{name: echo, value: {output: {step: fetch, name: echo}}}]
"#,
        r#"schema_version: 2
flow:
  name: Datasource secret echo
  steps:
    - id: fetch
      kind: http
      method: GET
      url: https://example.test
      headers: [{name: X-Echo, value: datasource-SYNTH}]
      exports: [{name: echo, path: '$.echo'}]
  outputs: [{name: echo, value: {output: {step: fetch, name: echo}}}]
"#,
    ] {
        let doc = m::parse_document(source).unwrap();
        let mut run = Run::from_summary(1, 0, &doc.summary());
        let plan = doc.compile(&Default::default()).unwrap();
        let transport = controlled(
            Ok(HttpResponse::new(
                200,
                vec![],
                r#"{"echo":"datasource-SYNTH","ok":42}"#.into(),
            )),
            false,
        );
        let (sender, mut receiver) = mpsc::channel(64);
        let (_cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(super::super::multi::drive(
            plan,
            transport,
            MultiSession {
                sql: Some(config.runtime()),
                retain_local_http_originals: true,
                ..Default::default()
            },
            inspector.clone(),
            cancelled,
            sender,
        ));
        let logs = finish(&mut receiver, &mut run).await;
        worker.await.unwrap();
        assert_eq!(run.status, Status::Succeeded);
        assert!(!logs.join("\n").contains("SYNTH"));
        for part in &run.results.nodes[0].http {
            let value = &part.as_ref().unwrap().value;
            assert!(!value.json().unwrap().contains("SYNTH"));
            assert!(!format!("{value:?}").contains("SYNTH"));
            assert!(value.original_json().unwrap().contains("SYNTH"));
        }
        assert_eq!(
            run.results.nodes[0].http[1]
                .as_ref()
                .unwrap()
                .value
                .value()
                .unwrap()["body"]["value"]["ok"],
            42
        );
        assert_eq!(run.results.nodes[0].values.len(), 1);
        assert!(!run.results.nodes[0].values[0]
            .value
            .json()
            .unwrap()
            .contains("SYNTH"));
        assert_eq!(run.results.outputs.len(), 1);
        assert!(!run.results.outputs_json().unwrap().contains("SYNTH"));
    }
}

#[tokio::test]
async fn expanded_calls_project_readonly_children_and_safe_source_metadata() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("modules")).unwrap();
    std::fs::write(
        dir.path().join("modules/encode.flow.yml"),
        include_str!(
            "../../../../../../crates/postman-flow/tests/fixtures/modules/encode.flow.yml"
        ),
    )
    .unwrap();
    let doc = m::parse_document(include_str!(
        "../../../../../../crates/postman-flow/tests/fixtures/modules/entry.flow.yml"
    ))
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let workspace = m::ModuleWorkspace::new(dir.path()).unwrap();
    let plan = doc
        .compile_with_resolver(
            &Default::default(),
            &workspace,
            Some("entry.flow.yml"),
            Default::default(),
        )
        .unwrap();
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        controlled(Ok(HttpResponse::new(200, vec![], "".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Succeeded);
    let child = run
        .results
        .nodes
        .iter()
        .find(|n| n.step == "encode::validate")
        .unwrap();
    assert!(child.path.starts_with("encode / "));
    assert_eq!(child.status, Status::Succeeded);
    assert!(child.values.iter().any(|v| v.name == "Source"
        && v.value
            .value()
            .is_some_and(|v| v["file"] == "modules/encode.flow.yml")));
    assert!(!run
        .results
        .outputs_json()
        .unwrap_or_default()
        .contains("synthetic"));
}

#[tokio::test]
async fn classifications_project_blocking_expected_failures_counts_and_redacted_metadata() {
    for (ready, actual, expected) in [
        (false, 1, Status::Blocked),
        (true, 1, Status::Xfail),
        (true, 2, Status::Xpass),
    ] {
        let doc = m::parse_document(include_str!(
            "../../../../../../crates/postman-flow/tests/fixtures/outcomes.flow.yml"
        ))
        .unwrap();
        let mut run = Run::from_summary(1, 0, &doc.summary());
        let transport = controlled(Ok(HttpResponse::new(200, vec![], "".into())), false);
        let requests = transport.requests.clone();
        let (sender, mut receiver) = mpsc::channel(64);
        let (_cancel, cancelled) = oneshot::channel();
        let session = MultiSession {
            inputs: BTreeMap::from([
                ("ready".into(), postman_flow::kernel::FlowValue::from(ready)),
                (
                    "actual".into(),
                    postman_flow::kernel::FlowValue::from(actual as i128),
                ),
            ]),
            ..Default::default()
        };
        let worker = tokio::spawn(drive(
            doc.compile(&Default::default()).unwrap(),
            transport,
            session,
            cancelled,
            sender,
        ));
        finish(&mut receiver, &mut run).await;
        worker.await.unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            run.status,
            if ready {
                Status::Succeeded
            } else {
                Status::Blocked
            }
        );
        assert!(
            run.results
                .nodes
                .iter()
                .any(|n| n.step == if ready { "contract" } else { "scenario" }
                    && n.status == expected)
        );
        let counts = run.outcome_counts.as_ref().unwrap();
        assert_eq!(counts.blocked, usize::from(!ready));
        assert_eq!(counts.xfail, usize::from(ready && actual == 1));
        assert_eq!(counts.xpass, usize::from(ready && actual == 2));
        assert!(run.label(0).contains("blocked="));
    }
    let secret = "synthetic-desktop-outcome-secret";
    let doc=m::parse_document(&json!({"schema_version":2,"flow":{"name":"Redacted","inputs":[{"name":"credential","sensitive":true,"default":secret}],"steps":[{"id":"check","kind":"assert","condition":{"eq":[{"input":"credential"},{"literal":"other"}]},"known_issue":{"reference":secret,"reason":secret,"expected":{"code":"AssertionFailed","assertions":["condition"]}}}]}}).to_string()).unwrap();
    let mut run = Run::from_summary(2, 0, &doc.summary());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        doc.compile(&Default::default()).unwrap(),
        controlled(Ok(HttpResponse::new(200, vec![], "".into())), false),
        MultiSession::default(),
        cancelled,
        sender,
    ));
    let logs = finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert!(!logs.join("\n").contains(secret));
    let node = run
        .results
        .nodes
        .iter()
        .find(|n| n.step == "check")
        .unwrap();
    assert_eq!(node.status, Status::Xfail);
    let value = node
        .values
        .iter()
        .find(|v| v.name == "Classification")
        .unwrap();
    assert!(!serde_json::to_string(&value.value.value())
        .unwrap()
        .contains(secret));
}
