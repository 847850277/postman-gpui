use postman_flow_mcp::{FlowMcpConfig, FlowMcpServer, FlowSource, RunFlowArguments};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{json, Value};
use std::{fs, path::Path};

fn write(root: &Path, name: &str, doc: Value) {
    fs::write(root.join(name), doc.to_string()).unwrap();
}
fn source(path: &str) -> Parameters<FlowSource> {
    Parameters(FlowSource {
        path: Some(path.into()),
        ..Default::default()
    })
}
fn draft() -> Value {
    json!({"schema_version":2,"includes":"common.yml","flow":{"name":"entry","steps":[{"include":"steps.yml","prefix":"p"}]}})
}
fn setup(root: &Path) {
    write(
        root,
        "common.yml",
        json!({"flow":{"inputs":[{"name":"secret","sensitive":true,"default":"SYNTHETIC_SECRET_286"}]}}),
    );
    write(
        root,
        "steps.yml",
        json!({"flow":{"steps":[{"id":"state","kind":"iteration_outcome"}],"outputs":[{"name":"result","value":{"input":"secret"}}]}}),
    );
    write(root, "entry.flow.yml", draft());
}

#[test]
fn check_merges_paths_and_drafts_without_rewriting_files_or_echoing_literals() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    for input in [
        source("entry.flow.yml"),
        Parameters(FlowSource {
            yaml: Some(draft().to_string()),
            ..Default::default()
        }),
        Parameters(FlowSource {
            document: Some(serde_json::from_value(draft()).unwrap()),
            ..Default::default()
        }),
    ] {
        let result = server.check(input).unwrap().0;
        assert!(result.valid, "{:?}", result.diagnostics);
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains("SYNTHETIC_SECRET_286"));
        let summary = result.summary.unwrap();
        assert_eq!(summary.name, "entry");
        assert_eq!(summary.step_count, 1);
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("entry.flow.yml")).unwrap(),
        draft().to_string()
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn unsafe_imports_and_entries_never_escape_the_mcp_root() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    for path in [
        "../common.yml",
        "/tmp/common.yml",
        "a/../common.yml",
        "a\\common.yml",
    ] {
        let mut doc = draft();
        doc["includes"] = json!(path);
        let result = server
            .check(Parameters(FlowSource {
                yaml: Some(doc.to_string()),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert!(!result.valid && result.diagnostics[0].code == "IncludeRead");
    }
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        setup(outside.path());
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("entry.flow.yml"),
            dir.path().join("link.flow.yml"),
        )
        .unwrap();
        assert!(server.check(source("link.flow.yml")).is_err());
        assert!(server.check(source("link/entry.flow.yml")).is_err());
        let mut doc = draft();
        doc["includes"] = json!("link/common.yml");
        write(dir.path(), "entry.flow.yml", doc);
        let result = server.check(source("entry.flow.yml")).unwrap().0;
        assert!(!result.valid && result.diagnostics[0].message.contains("symlink"));
    }
}

#[test]
fn imported_compiler_and_syntax_diagnostics_keep_source_and_redaction() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    write(
        dir.path(),
        "steps.yml",
        json!({"flow":{"steps":[{"id":"state","kind":"iteration_outcome","when":{"eq":[{"step":"absent","output":"n"},{"literal":"SYNTHETIC_SECRET_286"}]}}]}}),
    );
    let result = server.check(source("entry.flow.yml")).unwrap().0;
    assert!(!result.valid);
    assert_eq!(
        result.diagnostics[0].location.file.as_deref(),
        Some("steps.yml")
    );
    assert!(result.diagnostics[0]
        .location
        .field
        .starts_with("flow.steps[0]"));
    assert!(!serde_json::to_string(&result.diagnostics)
        .unwrap()
        .contains("SYNTHETIC_SECRET_286"));
    fs::write(
        dir.path().join("steps.yml"),
        "flow: [SYNTHETIC_SECRET_286\n",
    )
    .unwrap();
    let result = server.check(source("entry.flow.yml")).unwrap().0;
    assert!(!result.valid);
    assert_eq!(
        result.diagnostics[0].location.file.as_deref(),
        Some("steps.yml")
    );
    assert!(result.diagnostics[0].location.line.is_some());
    assert!(!serde_json::to_string(&result.diagnostics)
        .unwrap()
        .contains("SYNTHETIC_SECRET_286"));
}

#[tokio::test]
async fn run_uses_flattened_plan_and_existing_sensitive_output_policy() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    write(dir.path(), "policy.yml", json!({"domains":[]}));
    let server = FlowMcpServer::with_config(FlowMcpConfig {
        root: dir.path().into(),
        enable_run: true,
        policy: Some(dir.path().join("policy.yml")),
        ..Default::default()
    })
    .unwrap();
    let args: RunFlowArguments = serde_json::from_value(json!({"path":"entry.flow.yml"})).unwrap();
    let result = server.run(Parameters(args)).await.unwrap().0;
    let text = serde_json::to_string(&result).unwrap();
    assert!(!text.contains("SYNTHETIC_SECRET_286"));
    assert!(text.contains("p_state"));
}
