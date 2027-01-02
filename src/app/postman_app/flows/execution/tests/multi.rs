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
async fn output_failures_keep_redacted_diagnostic_details() {
    let source = r#"schema_version: 2
flow:
  name: Output failure
  steps:
    - id: skipped
      when: {eq: [{literal: 1}, {literal: 2}]}
      kind: http
      method: GET
      url: 'https://example.test'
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
        Default::default(),
        cancelled,
        sender,
    ));
    let mut diagnostic = None;
    let mut finished = None;
    while let Some(message) = receiver.recv().await {
        match message {
            Message::Diagnostic { code, value, .. } => {
                assert_eq!(code, "UnavailableOutput");
                let raw = value.value().unwrap();
                assert!(raw["message"].as_str().is_some_and(|s| !s.is_empty()));
                assert!(!value.json().unwrap().contains("SYNTH"));
                assert!(value.redacted_paths().contains(&"/message".into()));
                diagnostic = Some(value);
            }
            message @ Message::Finished(..) => {
                run.apply(message);
                finished = Some(run.status);
                break;
            }
            message => {
                run.apply(message);
            }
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

#[test]
fn stalled_cancellation_acknowledges_before_blocking_drop_and_releases_afterward() {
    use futures::StreamExt;
    use std::sync::{mpsc, Mutex};

    struct Lease {
        gate: mpsc::Receiver<()>,
        blocked: mpsc::Sender<()>,
        dropped: mpsc::Sender<()>,
    }
    struct Stalled {
        lease: Mutex<Option<Lease>>,
        started: Arc<tokio::sync::Notify>,
    }
    impl HttpTransport for Stalled {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            // Cancellation drops the in-flight future inside the next poll.
            let _lease = self.lease.lock().unwrap().take().unwrap();
            self.started.notify_one();
            std::future::pending().await
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            // Model a dirty lease waiting for its worker's connection mutex.
            let _ = self.blocked.send(());
            let _ = self.gate.recv();
            let _ = self.dropped.send(());
        }
    }

    let doc = document("https://example.test");
    let plan = plan(&doc);
    let (release, gate) = mpsc::channel();
    let (blocked, blocking) = mpsc::channel();
    let (dropped, done) = mpsc::channel();
    let (ack, terminal) = mpsc::channel();
    // A timeout on the worker runtime itself cannot detect a synchronous Drop.
    let worker = std::thread::spawn(move || {
        let started = Arc::new(tokio::sync::Notify::new());
        let transport = Stalled {
            lease: Mutex::new(Some(Lease {
                gate,
                blocked,
                dropped,
            })),
            started: started.clone(),
        };
        let mut stream =
            m::execute_document(plan.clone(), transport, MultiSession::default()).unwrap();
        let mut trace = m::ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(trace.attach(&stream));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            loop {
                tokio::select! {
                    _ = started.notified() => break,
                    item = stream.next() => {
                        trace.observe(&item.unwrap(), Some(&stream));
                    }
                }
            }
        });
        let (finished, _) = runtime.block_on(super::super::multi::finish_run(
            stream,
            trace,
            &Default::default(),
            Some(Duration::from_millis(10)),
        ));
        drop(runtime);
        let _ = ack.send(finished);
    });
    blocking.recv_timeout(Duration::from_secs(1)).unwrap();
    let finished = terminal
        .recv_timeout(Duration::from_secs(1))
        .expect("neither cancellation nor runtime shutdown may wait for the lease");
    assert_eq!(
        finished.summary.outcome,
        Some(postman_flow::kernel::RunOutcome::Cancelled)
    );
    let mut run = Run::from_summary(1, 0, &doc.summary().unwrap());
    run.apply(Message::Finished(Box::new(finished)));
    assert_eq!(run.status, Status::Cancelled);
    assert_eq!(run.steps[0].status, Status::Cancelled);
    assert_eq!(run.steps[1].status, Status::NotExecuted);
    assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Empty));
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.join().unwrap();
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
        r#"schema_version: 2
flow:
  name: Datasource secret echo
  steps:
    - id: fetch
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
            Default::default(),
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
async fn native_http_edits_round_trip_and_execute_without_persisting_session_data() {
    use crate::app::postman_app::flows::model::{FlowLibrary, StepEdit};
    use postman_flow::{
        kernel::FlowValue, BodyTemplate, ConditionExpr, JsonTemplate, ResponseCheck,
        ResponseExport, TemplatePart, TextTemplate,
    };
    use postman_http::request::{HttpMethod, RequestBody};

    struct Echo;
    impl HttpTransport for Echo {
        async fn execute(
            &self,
            request: Request,
            _: RequestOptions,
        ) -> Result<HttpResponse, HttpError> {
            assert_eq!(request.method, HttpMethod::POST);
            assert_eq!(request.url, "https://example.test/create");
            assert_eq!(
                request.headers,
                [
                    ("X-Value".into(), "runtime-only".into()),
                    ("X-Value".into(), "second".into()),
                ]
            );
            assert_eq!(request.body, RequestBody::Json(r#"{"count":42}"#.into()));
            Ok(HttpResponse::new(
                201,
                vec![],
                r#"{"id":"result-only","echo":"runtime-only"}"#.into(),
            ))
        }
    }

    let mut library = FlowLibrary::default();
    let id = library.create("Create item").unwrap();
    let typed = json!({"typed": FlowValue::from_json(json!(42)).to_typed_json()});
    let secret =
        json!({"typed": FlowValue::from_json(json!("saved-default")).sensitive().to_typed_json()});
    library.edit_inputs(
        id,
        &[
            InputDraft::with_default("count", typed),
            InputDraft::with_default("value", secret),
        ],
        false,
    );
    library.append_step();
    for edit in [
        StepEdit::Name("Create".into()),
        StepEdit::Method(HttpMethod::POST),
        StepEdit::Url(TextTemplate::literal("https://example.test/create")),
        StepEdit::Headers(vec![
            (
                TextTemplate::literal("X-Value"),
                TextTemplate::parts([TemplatePart::input("value")]),
            ),
            (
                TextTemplate::literal("X-Value"),
                TextTemplate::literal("second"),
            ),
        ]),
        StepEdit::Body(BodyTemplate::JsonValue(JsonTemplate::object([(
            "count",
            JsonTemplate::input("count"),
        )]))),
        StepEdit::Condition(Some(ConditionExpr::eq(
            JsonTemplate::input("count"),
            JsonTemplate::literal(42),
        ))),
        StepEdit::Checks(vec![ResponseCheck::StatusEquals(201)]),
        StepEdit::Exports(vec![ResponseExport::json("item", "$.id")]),
    ] {
        library.edit_step(id, "request-1", &edit);
    }
    let saved = library.active().unwrap().snapshot();
    let yaml = saved.yaml().unwrap();
    let reopened = Snapshot::parse(&yaml).unwrap();
    assert_eq!(&reopened, saved);
    let summary = reopened.summary().unwrap();
    assert_eq!(summary.schema_version, 2);
    assert!(summary.inputs[1].sensitive);
    let mut run = Run::from_summary(1, 0, &summary);
    let plan = reopened.compile(&Default::default()).unwrap();
    assert_eq!(plan.schema_version(), 2);
    let values = [
        (
            "count".into(),
            reopened.flow().inputs[0].default.clone().unwrap(),
        ),
        ("value".into(), json!("runtime-only")),
    ]
    .into();
    let inputs = bind_inputs(
        &reopened,
        &crate::app::postman_app::flows::inputs::PreparedInputs(values),
    )
    .unwrap();
    assert_eq!(inputs["count"].to_json(), json!(42));
    assert!(inputs["value"].is_sensitive());
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        Echo,
        MultiSession {
            inputs,
            retain_local_http_originals: true,
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    let logs = finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    assert_eq!(run.status, Status::Succeeded, "{logs:?}");
    let node = &run.results.nodes[0];
    assert_eq!(node.name, "Create");
    assert_eq!(node.check_count, 1);
    assert!(node.checks[0].success);
    assert_eq!(node.values[0].name, "item");
    // The sensitive request also taints the exported value.
    assert_eq!(node.values[0].value.value(), Some(&json!("[REDACTED]")));
    assert!(node.http[1]
        .as_ref()
        .unwrap()
        .value
        .original_json()
        .unwrap()
        .contains("result-only"));
    for part in &node.http {
        let value = &part.as_ref().unwrap().value;
        assert!(value.original_json().unwrap().contains("runtime-only"));
        assert!(!value.json().unwrap().contains("runtime-only"));
    }
    assert!(!logs.join("\n").contains("runtime-only"));
    assert_eq!(reopened.yaml().unwrap(), yaml);
    assert!(!yaml.contains("runtime-only") && !yaml.contains("result-only"));
}

#[tokio::test]
async fn sqlite_results_render_statement_metadata_assertions_and_transaction_outcomes() {
    let (_dir, _, runtime) = database();
    let doc = m::parse_document(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/postman-flow/tests/fixtures/inspection-sql.flow.yml"
    )))
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let plan = doc
        .compile(&m::CompileOptions {
            catalog: Some(runtime.catalog()),
            ..Default::default()
        })
        .unwrap();
    let (sender, mut receiver) = mpsc::channel(64);
    let (_cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        controlled(Ok(HttpResponse::new(200, vec![], "".into())), false),
        MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    finish(&mut receiver, &mut run).await;
    worker.await.unwrap();
    let nodes = &run.results.nodes;
    for (index, action, outcome) in [(0, "begin", "began"), (2, "commit", "committed")] {
        let event = &nodes[index].events[0];
        assert_eq!(event.name, format!("flow.sql.transaction.{action}"));
        assert!(event
            .detail
            .contains(&format!("flow.sql.transaction.requested={action}")));
        assert!(event
            .detail
            .contains(&format!("flow.sql.transaction.outcome={outcome}")));
    }
    let node = &nodes[3];
    assert_eq!(node.status, Status::Failed);
    let summary = node.summary();
    for part in [
        "db.system.name=sqlite",
        "db.operation.name=SELECT",
        "flow.sql.row_count=1",
    ] {
        assert!(summary.contains(part), "{summary}");
    }
    let assertions: Vec<_> = node
        .events
        .iter()
        .filter(|e| e.name == "flow.sql.assertion")
        .collect();
    assert_eq!(assertions.len(), 2);
    for (index, outcome) in ["passed", "failed"].iter().enumerate() {
        let detail = &assertions[index].detail;
        for part in [
            format!("flow.assertion.index={index}"),
            format!("flow.assertion.outcome={outcome}"),
            "flow.assertion.projection=row_count".into(),
            "flow.assertion.predicate=eq".into(),
        ] {
            assert!(detail.contains(&part), "{detail}");
        }
    }
}

#[tokio::test]
async fn cancelling_a_full_mailbox_keeps_credentials_from_the_terminal_item() {
    use m::trace::Attribute;
    let (_dir, _, runtime) = database();
    let doc = m::parse_document(
        r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Late credentials
  steps:
    - {id: read, kind: sql, datasource: db, dialect: sqlite, sql: 'SELECT 42 AS result'}
    - {id: fetch, kind: http, method: GET, url: 'https://example.test'}
  outputs:
    - {name: password, value: {literal: ['503', '314159', '1']}}
"#,
    )
    .unwrap();
    let mut run = Run::from_summary(1, 0, &doc.summary());
    let plan = doc
        .compile(&m::CompileOptions {
            catalog: Some(runtime.catalog()),
            ..Default::default()
        })
        .unwrap();
    // With a single slot, the last StepFinished fills the mailbox and the
    // worker must wait to send the terminal item's credential invalidation.
    let (sender, mut receiver) = mpsc::channel(1);
    let (cancel, cancelled) = oneshot::channel();
    let worker = tokio::spawn(drive(
        plan,
        controlled(
            Ok(HttpResponse::new(503, vec![], "{}".into()).with_elapsed_ms(314159)),
            false,
        ),
        MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
        cancelled,
        sender,
    ));
    loop {
        let message = receiver.recv().await.unwrap();
        let last = matches!(&message, Message::Event(
            RunEvent::Lifecycle(Lifecycle::Step(Status::Succeeded), _), Some(at)
        ) if at.step_id == "fetch");
        run.apply(message);
        if last {
            assert_eq!(run.results.nodes[1].response, Some((503, 314159)));
            assert!(run.results.nodes[0]
                .summary()
                .contains("flow.sql.row_count=1"));
            run.status = Status::Stopping;
            cancel.send(()).unwrap();
            break;
        }
    }
    let mut finished = false;
    while let Some(message) = receiver.recv().await {
        match &message {
            Message::Outputs(..) => panic!("cancellation should win the blocked send"),
            Message::Finished(trace) => {
                finished = true;
                assert_eq!(
                    trace.summary.outcome,
                    Some(postman_flow::kernel::RunOutcome::Succeeded)
                );
                assert!(!trace
                    .spans
                    .iter()
                    .flat_map(|s| &s.attributes)
                    .any(|a| matches!(
                        a,
                        Attribute::HttpStatus(503)
                            | Attribute::HttpElapsedMs(314159)
                            | Attribute::SqlRowCount(1)
                    )));
            }
            _ => {}
        }
        run.apply(message);
    }
    worker.await.unwrap();
    assert!(finished);
    assert_eq!(run.status, Status::Cancelled);
    assert!(run.results.nodes[1].response.is_none());
    assert!(!run.results.nodes[0]
        .summary()
        .contains("flow.sql.row_count=1"));
}
