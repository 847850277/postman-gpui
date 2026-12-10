use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn cli_checks_entire_graph_and_reports_call_identity_with_redacted_outputs() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("modules")).unwrap();
    fs::create_dir_all(dir.path().join("flows")).unwrap();
    let entry = dir.path().join("flows/entry.flow.yml");
    fs::write(
        &entry,
        include_str!("../../postman-flow/tests/fixtures/modules/entry.flow.yml"),
    )
    .unwrap();
    let child = dir.path().join("modules/encode.flow.yml");
    fs::write(
        &child,
        include_str!("../../postman-flow/tests/fixtures/modules/encode.flow.yml"),
    )
    .unwrap();
    for command in ["check", "run"] {
        let out = Command::new(env!("CARGO_BIN_EXE_postman-g"))
            .arg(command)
            .arg(&entry)
            .arg("--root")
            .arg(dir.path())
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("synthetic module") && !text.contains("synthetic%20module"));
        let value: Value = serde_json::from_str(&text).unwrap();
        let report = &value["files"][0]["report"];
        if command == "run" {
            assert_eq!(report["outputs"]["result"], "[REDACTED]");
            let step = report["steps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["step_id"] == "encode::validate")
                .unwrap();
            assert_eq!(step["source"]["file"], "modules/encode.flow.yml");
            assert_eq!(step["source"]["chain"][0]["file"], "flows/entry.flow.yml");
        }
    }
    fs::remove_file(child).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("check")
        .arg(&entry)
        .arg("--root")
        .arg(dir.path())
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("ModuleRead"));
}

#[cfg(unix)]
#[test]
fn explicit_root_rejects_entry_and_ancestor_symlinks_for_all_entry_formats() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let pure = serde_json::json!({"schema_version":2,"flow":{"name":"Entry","steps":[{"id":"ok","kind":"assert","condition":{"eq":[{"literal":1},{"literal":1}]}}]}});
    fs::write(root.path().join("module.flow.yml"), pure.to_string()).unwrap();
    let modules = serde_json::json!({"schema_version":2,"imports":{"shared":{"kind":"subflow","path":"module.flow.yml"}},"flow":{"name":"Entry","steps":[{"id":"call","kind":"subflow","module":"shared"}]}});
    let legacy = serde_json::json!({"schema_version":1,"flow":{"name":"Legacy entry","steps":[{"id":"get","method":"GET","url":"https://example.test/"}]}});
    for (name, source) in [
        ("pure.flow.yml", pure.to_string()),
        ("modules.flow.yml", modules.to_string()),
        ("legacy.flow.yml", legacy.to_string()),
        ("request.http", "GET https://example.test/\n".into()),
    ] {
        fs::write(outside.path().join(name), &source).unwrap();
        fs::write(root.path().join(name), &source).unwrap();
        symlink(
            outside.path().join(name),
            root.path().join(format!("link-{name}")),
        )
        .unwrap();
        for path in [
            root.path().join(format!("link-{name}")),
            outside.path().join(name),
        ] {
            let out = Command::new(env!("CARGO_BIN_EXE_postman-g"))
                .arg("check")
                .arg(&path)
                .arg("--root")
                .arg(root.path())
                .arg("--json")
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(2),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert!(postman_cli::read_source_in_workspace(&path, root.path()).is_err());
        }
        // A valid local entry is accepted through the same bounded reader.
        assert_eq!(
            postman_cli::read_source_in_workspace(&root.path().join(name), root.path()).unwrap(),
            source
        );
    }
    symlink(outside.path(), root.path().join("linked-directory")).unwrap();
    let ancestor = root.path().join("linked-directory/pure.flow.yml");
    assert!(postman_cli::prepare_flow_in_workspace(
        &pure.to_string(),
        &ancestor,
        Some(root.path()),
        &Default::default()
    )
    .is_err());
    let traversal = root.path().join("../pure.flow.yml");
    assert!(postman_cli::read_source_in_workspace(&traversal, root.path()).is_err());
}
