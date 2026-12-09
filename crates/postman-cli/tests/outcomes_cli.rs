use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn default_strict_blocked_and_legacy_cli_exit_policies_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("outcomes.flow.yml");
    fs::write(
        &file,
        include_str!("../../postman-flow/tests/fixtures/outcomes.flow.yml"),
    )
    .unwrap();
    for (ready, actual, strict, code, status) in [
        (true, 1, false, 0, "xfail"),
        (true, 2, false, 0, "xpass"),
        (true, 2, true, 1, "xpass"),
        (true, 1, true, 0, "xfail"),
        (false, 1, false, 1, "blocked"),
        (false, 1, true, 1, "blocked"),
    ] {
        for json_mode in [true, false] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_postman-g"));
            command.arg("run").arg(&file).args([
                "--input",
                &format!("ready={ready}"),
                "--input",
                &format!("actual={actual}"),
            ]);
            if strict {
                command.arg("--strict");
            }
            if json_mode {
                command.arg("--json");
            }
            let result = command.output().unwrap();
            let text = String::from_utf8(result.stdout).unwrap();
            assert_eq!(
                result.status.code(),
                Some(code),
                "{text} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            if json_mode {
                let suite: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(suite["success"], code == 0);
                let report = &suite["files"][0]["report"];
                assert_eq!(report["outcomes"]["counts"][status], 1);
                assert!(report["failures"].is_null());
                if ready {
                    assert_eq!(report["steps"][0]["status"], status);
                    assert_eq!(
                        report["steps"][0]["classification"]["known_issue"]["reference"],
                        "#123"
                    );
                    assert_eq!(report["cleanup"][0]["success"], true);
                } else {
                    assert_eq!(report["outcome"], "blocked");
                    assert_eq!(report["steps"][0]["status"], "blocked");
                    assert_eq!(report["steps"].as_array().unwrap().len(), 1);
                    assert!(report["outputs"].as_object().unwrap().is_empty());
                }
            } else {
                assert!(text.contains(&status.to_uppercase()), "{text}");
                assert!(text.contains("COUNTS"));
                if ready {
                    assert!(text.contains("#123: Tracked contract mismatch"));
                }
            }
        }
    }
    fs::write(&file, json!({"schema_version":2,"flow":{"name":"Unannotated","steps":[{"id":"check","kind":"assert","condition":{"eq":[{"literal":1},{"literal":1}]}}]}}).to_string()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("run")
        .arg(&file)
        .args(["--strict", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let v: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(v["files"][0]["report"].get("outcomes").is_none());
    assert!(v["files"][0]["report"]["steps"][0]
        .get("classification")
        .is_none());
}

#[test]
fn sensitive_classification_metadata_is_redacted_in_json_and_text() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("safe.flow.yml");
    let secret = "synthetic-classification-canary";
    let source = json!({"schema_version":2,"flow":{"name":"Redacted classification","inputs":[{"name":"credential","sensitive":true,"default":secret}],"steps":[{"id":"check","kind":"assert","condition":{"eq":[{"input":"credential"},{"literal":"different"}]},"known_issue":{"reference":secret,"reason":secret,"expected":{"code":"AssertionFailed","assertions":["condition"]}}}]}});
    fs::write(&file, source.to_string()).unwrap();
    for json in [true, false] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_postman-g"));
        command.arg("run").arg(&file);
        if json {
            command.arg("--json");
        }
        let result = command.output().unwrap();
        assert!(result.status.success());
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(!text.contains(secret));
        assert!(text.contains("[REDACTED]"));
    }
}

#[tokio::test]
async fn late_discovered_credentials_are_removed_from_every_classification_copy() {
    use postman_http::{
        request::{Request, RequestOptions},
        HttpError, HttpResponse, HttpTransport,
    };
    struct CredentialReply;
    impl HttpTransport for CredentialReply {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            Ok(HttpResponse::new(
                200,
                vec![],
                json!({"token":"sample-late-credential"}).to_string(),
            ))
        }
    }
    let secret = "sample-late-credential";
    let source = json!({"schema_version":2,"flow":{"name":"Late discovery","steps":[
        {"id":"blocked","kind":"http","method":"GET","url":"https://example.test/unavailable",
         "precondition":{"condition":{"eq":[{"literal":0},{"literal":1}]},"reason":secret}},
        {"id":"discover","kind":"http","method":"GET","url":"https://example.test/credential"}
    ]}});
    let plan = postman_cli::prepare_flow(
        &source.to_string(),
        std::path::Path::new("entry.flow.yml"),
        &Default::default(),
    )
    .unwrap();
    let report = postman_cli::run_compiled_flow(
        CredentialReply,
        plan,
        &Default::default(),
        Default::default(),
        |_| {},
    )
    .await
    .unwrap();
    let value = serde_json::to_value(&report).unwrap();
    assert_eq!(value["requests"][0]["error"], "[REDACTED]");
    assert_eq!(value["outcomes"]["steps"][0]["reason"], "[REDACTED]");
    assert_eq!(value["steps"][0]["classification"]["reason"], "[REDACTED]");
    assert!(!value.to_string().contains(secret));
    assert!(!format!("{report:?}").contains(secret));
}
