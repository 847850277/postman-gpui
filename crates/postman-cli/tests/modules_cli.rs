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
