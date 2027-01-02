use super::super::execution::Status;
use super::super::tests::{click, press, replace, settle, setup};
use gpui_kit::{test::TestWindowExt, TestAppContext, VisualTestContext};

fn choose(cx: &mut VisualTestContext, button: &'static str, path: &std::path::Path) {
    settle(cx);
    click(cx, button);
    assert!(cx.did_prompt_for_paths(), "{button} did not open a picker");
    cx.simulate_path_prompt_response(|_| Some(vec![path.to_owned()]));
    settle(cx);
}

#[gpui_kit::test]
fn native_mixed_flow_saves_runs_inspects_and_rejects_unknown_kinds(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db.sqlite");
    rusqlite::Connection::open(&db).unwrap();
    let config = dir.path().join("datasources.yaml");
    std::fs::write(
        &config,
        "datasources: {db: {dialect: sqlite, path: db.sqlite}}\n",
    )
    .unwrap();
    let mut server = mockito::Server::new();
    let request = server
        .mock("GET", "/edited")
        .with_status(200)
        .with_body("{}")
        .expect(2)
        .create();
    let sql = r#"    # SQL comments and scalar style survive HTTP form edits.
    - {id: begin, kind: sql_transaction, dialect: sqlite, datasource: db, action: begin, transaction: t}
    - id: read
      kind: sql
      dialect: sqlite
      datasource: db
      transaction: t
      sql: |
        SELECT :value AS result
      params: {value: {input: secret}}
      exports: {data: {projection: {kind: rows}}}
    - {id: commit, kind: sql_transaction, dialect: sqlite, datasource: db, action: commit, transaction: t}
"#;
    let source = format!("schema_version: 2\ndatasources: {{db: {{dialect: sqlite}}}}\nflow:\n  name: 混合流程\n  inputs: [{{name: secret, default: secret-SYNTH, sensitive: true}}]\n  steps:\n    - {{id: fetch, kind: http, method: GET, url: '{}/original'}}\n{sql}  outputs: [{{name: data, value: {{step: read, output: data}}}}]\n", server.url());
    let path = dir.path().join("mixed.yaml");
    std::fs::write(&path, &source).unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    let console = flows.read_with(cx, |v, _| v.console.clone());
    flows.update(cx, |v, cx| {
        v.configure_files(Some(dir.path().join("recent.json")), cx)
    });
    click(cx, "nav-flows");
    choose(cx, "flow-open", &path);
    replace(cx, "flow-step-url", &format!("{}/edited", server.url()));
    press(cx, "secondary-s");
    settle(cx);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(sql));
    assert!(saved.contains("/edited"));
    assert!(!saved.contains("db.sqlite"));
    click(cx, "flow-check");
    assert_eq!(
        console.read_with(cx, |v, _| v.check_label()),
        "Check passed"
    );
    click(cx, "flow-run");
    assert!(flows.read_with(cx, |v, _| v.execution.runs.is_empty()));
    assert!(console.read_with(cx, |v, _| v
        .current()
        .unwrap()
        .copy_text()
        .contains("DatasourceConfigurationRequired")));
    choose(cx, "flow-datasources", &config);
    assert!(
        flows.read_with(cx, |v, _| v.execution.datasources.is_some()),
        "Datasource file did not load"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    settle(cx);
    let id = flows.read_with(cx, |v, _| v.library.active().unwrap().id());
    cx.update(|w, cx| w.click(format!("flow-node-{}-read", id.0), cx));
    settle(cx);
    assert!(cx.debug_bounds("flow-yaml-editor").is_some());
    flows.read_with(cx, |v, cx| {
        assert!(v.generic_previews[&(id, "read".into())]
            .read(cx)
            .source
            .as_ref()
            .unwrap()
            .contains("SELECT :value"));
    });
    // The readonly fallback remains focusable and keyboard navigation includes every domain.
    cx.update(|w, cx| flows.update(cx, |v, cx| v.focus_inspector(w, cx)));
    press(cx, "secondary-a");
    press(cx, "backspace");
    assert_eq!(
        flows.read_with(cx, |v, _| v
            .library
            .active()
            .unwrap()
            .snapshot()
            .yaml()
            .unwrap()),
        saved
    );
    click(cx, "flow-run");
    settle(cx);
    console.read_with(cx, |v, _| {
        let s = v.current().unwrap();
        let run = s
            .run
            .as_ref()
            .unwrap_or_else(|| panic!("{}", s.copy_text()));
        assert_eq!(run.status, Status::Succeeded, "{}", s.copy_text());
        assert_eq!(run.steps.len(), 4);
        assert!(run.steps.iter().all(|s| s.status == Status::Succeeded));
        assert_eq!(run.output_count, 1);
        let original = run.results.nodes[2]
            .values
            .iter()
            .find(|v| v.name == "data")
            .unwrap()
            .value
            .original_json()
            .unwrap();
        assert!(original.contains("SYNTH"), "fixture original: {original}");
        assert!(!run.results.outputs_json().unwrap().contains("SYNTH"));
        assert!(!s.copy_text().contains("SYNTH"));
    });
    click(cx, "console-maximize");
    click(cx, "console-tab-steps");
    settle(cx);
    click(cx, "result-row-2");
    settle(cx);
    let data_row = console.read_with(cx, |v, _| {
        v.current().unwrap().run.as_ref().unwrap().results.nodes[2]
            .values
            .iter()
            .position(|v| v.name == "data")
            .unwrap()
    });
    cx.update(|w, cx| w.click(format!("result-row-{data_row}"), cx));
    settle(cx);
    click(cx, "result-copy-value");
    assert!(!cx
        .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
        .contains("SYNTH"));
    click(cx, "result-show-sensitive");
    settle(cx);
    cx.update(|w, _| assert_eq!(w.find("result-show-sensitive").checked(), Some(true)));
    click(cx, "result-copy-original");
    assert!(cx
        .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
        .contains("SYNTH"));
    click(cx, "console-tab-outputs");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-copy-value");
    assert!(!cx
        .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
        .contains("SYNTH"));
    click(cx, "flow-run");
    settle(cx);
    click(cx, "console-tab-outputs");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx);
    cx.update(|w, _| assert_eq!(w.find("result-show-sensitive").checked(), Some(false)));
    click(cx, "console-tab-logs");
    click(cx, "console-maximize");

    let unknown = saved.replace(
        "  outputs:",
        "    - {id: future, kind: grpc, payload: !future {opaque: yes}}\n  outputs:",
    );
    let path = dir.path().join("unknown.yaml");
    std::fs::write(&path, &unknown).unwrap();
    choose(cx, "flow-open", &path);
    click(cx, "flow-check");
    assert_eq!(
        console.read_with(cx, |v, _| v.check_label()),
        "Check failed"
    );
    click(cx, "flow-run");
    settle(cx);
    assert!(flows.read_with(cx, |v, _| !v
        .execution
        .runs
        .contains_key(&v.library.active().unwrap().id())));
    assert!(!console.read_with(cx, |v, _| v.diagnostics().is_empty()));
    click(cx, "flow-export");
    let exported = dir.path().join("unknown-copy.yaml");
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(exported.clone()));
    settle(cx);
    assert_eq!(std::fs::read_to_string(exported).unwrap(), unknown);
    request.assert();
}

#[gpui_kit::test]
fn locate_sql_result_selects_sql_step(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db.sqlite");
    rusqlite::Connection::open(&db).unwrap();
    let config = dir.path().join("datasources.yaml");
    std::fs::write(
        &config,
        "datasources: {db: {dialect: sqlite, path: db.sqlite}}\n",
    )
    .unwrap();
    let path = dir.path().join("locate.yaml");
    std::fs::write(&path, "schema_version: 2\ndatasources: {db: {dialect: sqlite}}\nflow:\n  name: Locate\n  steps:\n    - {id: first, kind: sql, datasource: db, dialect: sqlite, sql: 'SELECT 1'}\n    - {id: second, kind: sql, datasource: db, dialect: sqlite, sql: 'SELECT 2'}\n").unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    choose(cx, "flow-open", &path);
    choose(cx, "flow-datasources", &config);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    settle(cx);
    click(cx, "flow-run");
    settle(cx);
    let console = flows.read_with(cx, |v, _| v.console.clone());
    console.read_with(cx, |v, _| {
        let s = v.current().unwrap();
        assert_eq!(
            s.run.as_ref().map(|r| r.status),
            Some(Status::Succeeded),
            "{}",
            s.copy_text()
        );
    });
    click(cx, "console-maximize");
    click(cx, "console-tab-steps");
    click(cx, "result-row-1");
    click(cx, "result-locate");
    settle(cx);
    assert_eq!(
        console.read_with(cx, |v, _| v.mode()),
        super::ConsoleMode::Normal
    );
    assert!(cx.debug_bounds("flow-yaml-editor").is_some());
    assert_eq!(
        flows.read_with(cx, |v, _| v
            .library
            .active()
            .unwrap()
            .selected_id()
            .map(str::to_owned)),
        Some("second".into())
    );
}

#[gpui_kit::test]
fn sqlite_datasource_path_is_private_in_result_and_log_labels(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(dir.path().join("CANARY")).unwrap();
    let config = dir.path().join("datasources.yaml");
    std::fs::write(
        &config,
        "datasources: {db: {dialect: sqlite, path: CANARY}}\n",
    )
    .unwrap();
    let path = dir.path().join("labels.yaml");
    std::fs::write(
        &path,
        r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Labels
  steps:
    - id: read_CANARY
      name: Query_CANARY
      kind: sql
      dialect: sqlite
      datasource: db
      sql: SELECT 42 AS result
      exports: {ticket_CANARY: {projection: {kind: rows}}}
  outputs: [{name: alias_CANARY, value: {step: read_CANARY, output: ticket_CANARY}}]
"#,
    )
    .unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    let console = flows.read_with(cx, |v, _| v.console.clone());
    click(cx, "nav-flows");
    choose(cx, "flow-open", &path);
    choose(cx, "flow-datasources", &config);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    settle(cx);
    click(cx, "flow-run");
    settle(cx);
    console.read_with(cx, |v, _| {
        let s = v.current().unwrap();
        let run = s.run.as_ref().unwrap();
        assert_eq!(run.status, Status::Succeeded, "{}", s.copy_text());
        assert_eq!(run.steps[0].id, "read_CANARY");
        let row = &run.results.nodes[0];
        assert_eq!(row.owner, "read_CANARY");
        assert_eq!(row.step, "read_CANARY");
        assert_eq!(row.name, "[REDACTED]");
        assert!(row.values.iter().all(|v| !v.name.contains("CANARY")));
        assert!(row.values.iter().any(|v| v.name == "[REDACTED]"));
        assert!(s
            .logs
            .iter()
            .filter_map(|entry| entry.step.as_ref())
            .any(|step| step.id == "read_CANARY" && step.label() == "[REDACTED]"));
    });
    click(cx, "console-maximize");
    click(cx, "console-tab-logs");
    click(cx, "console-copy");
    let logs = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(
        logs.contains("[REDACTED]") && !logs.contains("CANARY"),
        "{logs}"
    );
    click(cx, "console-tab-outputs");
    settle(cx);
    click(cx, "console-copy");
    let copy = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    let outputs: serde_json::Value = serde_json::from_str(&copy).unwrap();
    assert!(!copy.contains("CANARY"));
    assert_eq!(outputs["[REDACTED]"][0]["result"], 42, "{outputs}");
}
