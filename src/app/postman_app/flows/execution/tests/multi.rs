use super::*;
use postman_flow::{multi as m, sql};
use serde_json::json;
use std::collections::BTreeMap;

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
