use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn pure_assertion_reports_false_and_evaluation_errors_without_http_requests() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("assert.flow.yml");
    fs::write(
        &file,
        include_str!("../../postman-flow/tests/fixtures/assert.flow.yml"),
    )
    .unwrap();
    for (input, code) in [
        (json!({"items":[{"id":7}]}), None),
        (json!({"items":[]}), Some("AssertionFailed")),
        (Value::Null, Some("AssertionEvaluation")),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_postman-g"))
            .arg("run")
            .arg(&file)
            .args(["--json", "--input"])
            .arg(format!("payload={input}"))
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(i32::from(code.is_some())),
            "{text}"
        );
        let report: Value = serde_json::from_str(&text).unwrap();
        let report = &report["files"][0]["report"];
        assert!(report["requests"].as_array().unwrap().is_empty());
        if let Some(code) = code {
            assert_eq!(report["failures"][0]["code"], code);
        } else {
            assert_eq!(report["outputs"]["count"], 1);
        }
    }
}
