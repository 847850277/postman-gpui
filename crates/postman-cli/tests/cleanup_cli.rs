use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn cleanup_reports_preserve_failure_exit_and_group_paths() {
    for fails in [false, true] {
        let source = include_str!("../../postman-flow/tests/fixtures/cleanup.flow.yml");
        let source = if fails {
            source.replace("{literal: 1}, {literal: 1}", "{literal: 1}, {literal: 2}")
        } else {
            source.into()
        };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cleanup.flow.yml");
        fs::write(&file, source).unwrap();
        for json in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-g"));
            cmd.arg("run").arg(&file);
            if json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(
                output.status.code(),
                Some(i32::from(fails)),
                "{text} {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if json {
                let value: Value = serde_json::from_str(&text).unwrap();
                let report = &value["files"][0]["report"];
                assert_eq!(report["cleanup"].as_array().unwrap().len(), 3);
                assert_eq!(
                    report["cleanup"][0]["group_path"],
                    serde_json::json!(["scenario"])
                );
                assert_eq!(
                    report["outcome"],
                    if fails { "failed" } else { "succeeded" }
                );
            } else {
                assert!(text.contains("CLEANUP scenario PASS"));
            }
        }
    }
}
