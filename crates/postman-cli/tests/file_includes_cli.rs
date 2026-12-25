use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn command(root: &Path, action: &str, path: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg(action)
        .arg(path)
        .arg("--root")
        .arg(root)
        .args(args)
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}
fn write(root: &Path, name: &str, doc: Value) {
    fs::write(root.join(name), doc.to_string()).unwrap();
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
        json!({"includes":"common.yml","flow":{"steps":[{"id":"state","kind":"iteration_outcome"}],"outputs":[{"name":"secret_result","value":{"input":"secret"}}]}}),
    );
    write(
        root,
        "entry.flow.yml",
        json!({"schema_version":2,"includes":"steps.yml","flow":{"name":"composed"}}),
    );
}
fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn check_run_and_print_merged_share_compilation_and_redaction() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let checked = command(dir.path(), "check", "entry.flow.yml", &["--json"]);
    success(&checked);
    assert!(!String::from_utf8_lossy(&checked.stdout).contains("SYNTHETIC_SECRET_286"));
    let run = command(dir.path(), "run", "entry.flow.yml", &["--json"]);
    success(&run);
    assert!(!String::from_utf8_lossy(&run.stdout).contains("SYNTHETIC_SECRET_286"));
    let report: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["success"], true);
    let merged = command(dir.path(), "check", "entry.flow.yml", &["--print-merged"]);
    success(&merged);
    let text = String::from_utf8(merged.stdout).unwrap();
    assert!(!text.contains("includes:"));
    assert!(
        text.contains("SYNTHETIC_SECRET_286"),
        "Explicit export keeps authored source literals"
    );
    postman_flow::multi::parse_document(&text)
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    fs::write(dir.path().join("merged.flow.yml"), &text).unwrap();
    let flattened = command(dir.path(), "run", "merged.flow.yml", &["--json"]);
    success(&flattened);
    let flat: Value = serde_json::from_slice(&flattened.stdout).unwrap();
    assert_eq!(
        flat["files"][0]["report"]["outputs"],
        report["files"][0]["report"]["outputs"]
    );
    // Without --root, references use the entry's parent, regardless of cwd.
    let implicit = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("check")
        .arg(dir.path().join("entry.flow.yml"))
        .output()
        .unwrap();
    success(&implicit);
    assert!(
        !command(dir.path(), "run", "entry.flow.yml", &["--print-merged"])
            .status
            .success()
    );
    assert!(!command(
        dir.path(),
        "check",
        "entry.flow.yml",
        &["--print-merged", "--json"]
    )
    .status
    .success());
}

#[test]
fn get_check_and_run_share_schema_errors_types_and_sensitive_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = json!({"schema_version":2,"flow":{"name":"get fields",
        "inputs":[{"name":"private","default":{"public":false,"value":"SYNTHETIC_SECRET_289"},"sensitive":true}],
        "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[
            {"name":"selected","value":{"get":{"value":{"literal":{"items":[null,true,42]}},"path":["items",2]}}},
            {"name":"private_field","value":{"get":{"value":{"input":"private"},"path":["public"]}}}
        ]
    }});
    write(dir.path(), "get.flow.yml", doc.clone());
    success(&command(dir.path(), "check", "get.flow.yml", &["--json"]));
    let result = command(dir.path(), "run", "get.flow.yml", &["--json"]);
    success(&result);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["files"][0]["report"]["outputs"]["selected"], 42);
    assert_eq!(
        report["files"][0]["report"]["outputs"]["private_field"],
        "[REDACTED]"
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("SYNTHETIC_SECRET_289"));
    doc["flow"]["outputs"][0]["value"]["get"]["path"] = json!(["INDEX"]);
    for number in ["-1", "0.99999999999999999", "-1e-400"] {
        fs::write(
            dir.path().join("get.flow.yml"),
            doc.to_string().replace("\"INDEX\"", number),
        )
        .unwrap();
        for action in ["check", "run"] {
            let result = command(dir.path(), action, "get.flow.yml", &["--json"]);
            assert!(!result.status.success());
            let text = String::from_utf8(result.stdout).unwrap();
            assert!(text.contains("InvalidGetPath"));
            assert!(text.contains("get.path[0]"));
            assert!(!text.contains("SYNTHETIC_SECRET_289"));
        }
    }
}

#[test]
fn explicit_root_deduplicates_entries_before_check_and_run() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    for action in ["check", "run"] {
        let result = command(
            dir.path(),
            action,
            "entry.flow.yml",
            &["entry.flow.yml", "--json"],
        );
        success(&result);
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["files"].as_array().unwrap().len(), 1);
    }
    success(&command(
        dir.path(),
        "check",
        "entry.flow.yml",
        &["entry.flow.yml", "--print-merged"],
    ));
}

#[test]
fn array_transforms_check_run_and_report_errors_without_leaking_values() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = json!({"schema_version":2,"flow":{"name":"transform rows",
        "inputs":[{"name":"rows","sensitive":true,"default":["SYNTHETIC_SECRET_291"]}],
        "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[
            {"name":"public","value":{"map":{"items":{"filter":{"items":{"literal":[2,1,2]},"as":"candidate","max_items":3,
                "where":{"gte":[{"input":"candidate"},{"literal":2}]}}},"as":"item","index_as":"ix","max_items":3,
                "value":{"array":[{"input":"item"},{"input":"ix"}]}}}},
            {"name":"private","value":{"map":{"items":{"input":"rows"},"as":"item","max_items":1,"value":{"literal":null}}}}
        ]
    }});
    write(dir.path(), "arrays.flow.yml", doc.clone());
    success(&command(
        dir.path(),
        "check",
        "arrays.flow.yml",
        &["--json"],
    ));
    let result = command(dir.path(), "run", "arrays.flow.yml", &["--json"]);
    success(&result);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["files"][0]["report"]["outputs"]["public"],
        json!([[2, 0], [2, 1]])
    );
    assert_eq!(
        report["files"][0]["report"]["outputs"]["private"],
        "[REDACTED]"
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("SYNTHETIC_SECRET_291"));
    doc["flow"]["outputs"][0]["value"]["map"]["value"] =
        json!({"get":{"value":{"input":"item"},"path":["quantity"]}});
    write(dir.path(), "arrays.flow.yml", doc.clone());
    success(&command(
        dir.path(),
        "check",
        "arrays.flow.yml",
        &["--json"],
    ));
    let failed = command(dir.path(), "run", "arrays.flow.yml", &["--json"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stdout).contains("map.value[0]: get.path[0]"));
    doc["flow"]["outputs"][0]["value"]["map"]["value"] = json!({"input":"unbound"});
    write(dir.path(), "arrays.flow.yml", doc);
    for action in ["check", "run"] {
        let failed = command(dir.path(), action, "arrays.flow.yml", &["--json"]);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stdout).contains("UnknownInput"));
    }
}

#[test]
fn object_transform_example_runs_offline_and_redacts_sensitive_results() {
    let dir = tempfile::tempdir().unwrap();
    let example =
        include_str!("../../postman-flow/examples/multi_domain/object_transform.flow.yaml");
    std::fs::write(dir.path().join("objects.flow.yaml"), example).unwrap();
    success(&command(
        dir.path(),
        "check",
        "objects.flow.yaml",
        &["--json"],
    ));
    let result = command(dir.path(), "run", "objects.flow.yaml", &["--json"]);
    success(&result);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    let report = &report["files"][0]["report"];
    assert_eq!(
        report["outputs"],
        json!({"keys":["sel-101","sel-202"],"selected":["r3"],"private":"[REDACTED]"})
    );
    assert_eq!(report["redacted_outputs"], json!(["private"]));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("SYNTHETIC_SECRET_366"));
}

#[test]
fn explicit_root_constrains_entry_and_imports_before_check_or_run() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    for action in ["check", "run"] {
        for path in [
            "../entry.flow.yml",
            "sub/../entry.flow.yml",
            "/tmp/entry.flow.yml",
            "C:/entry.flow.yml",
        ] {
            let out = command(dir.path(), action, path, &[]);
            assert!(!out.status.success());
        }
    }
    for path in ["../common.yml", "/tmp/common.yml", "a/../common.yml"] {
        write(
            dir.path(),
            "entry.flow.yml",
            json!({"schema_version":2,"includes":path,"flow":{"name":"bad"}}),
        );
        for action in ["check", "run"] {
            let out = command(dir.path(), action, "entry.flow.yml", &["--json"]);
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stdout).contains("IncludeRead"));
        }
    }
}

#[test]
fn merge_check_and_run_share_types_redaction_and_operand_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = json!({"schema_version":2,"flow":{"name":"merge fields",
        "inputs":[{"name":"private","default":{"value":"SYNTHETIC_SECRET_290"},"sensitive":true}],
        "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[
            {"name":"public","value":{"merge":[{"literal":{"n":1,"items":[1,2]}},{"literal":{"n":null,"items":[]}}]}},
            {"name":"private","value":{"merge":[{"input":"private"},{"literal":{"value":null}}]}}
        ]
    }});
    write(dir.path(), "merge.flow.yml", doc.clone());
    success(&command(dir.path(), "check", "merge.flow.yml", &["--json"]));
    let result = command(dir.path(), "run", "merge.flow.yml", &["--json"]);
    success(&result);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["files"][0]["report"]["outputs"]["public"],
        json!({"n":null,"items":[]})
    );
    assert_eq!(
        report["files"][0]["report"]["outputs"]["private"],
        "[REDACTED]"
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("SYNTHETIC_SECRET_290"));
    doc["flow"]["outputs"][0]["value"] = json!({"merge":[{"literal":{}},{"literal":null}]});
    write(dir.path(), "merge.flow.yml", doc.clone());
    success(&command(dir.path(), "check", "merge.flow.yml", &["--json"]));
    let failed = command(dir.path(), "run", "merge.flow.yml", &["--json"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stdout).contains("merge[1]: expected Object, got Null"));
    doc["flow"]["outputs"][0]["value"] = json!({"merge":false});
    write(dir.path(), "merge.flow.yml", doc);
    for action in ["check", "run"] {
        let failed = command(dir.path(), action, "merge.flow.yml", &["--json"]);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stdout).contains("InvalidExpression"));
    }
}

#[cfg(unix)]
#[test]
fn root_reader_rejects_entry_and_import_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    setup(outside.path());
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("entry.flow.yml"),
        dir.path().join("link.flow.yml"),
    )
    .unwrap();
    for action in ["check", "run"] {
        for path in ["link/entry.flow.yml", "link.flow.yml"] {
            assert!(!command(dir.path(), action, path, &[]).status.success());
        }
    }
    write(
        dir.path(),
        "entry.flow.yml",
        json!({"schema_version":2,"includes":"link/common.yml","flow":{"name":"bad"}}),
    );
    let out = command(dir.path(), "check", "entry.flow.yml", &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("symlink"));
}

#[test]
fn invalid_import_diagnostics_identify_original_field_without_source_values() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    write(
        dir.path(),
        "steps.yml",
        json!({"flow":{"steps":[{"id":"bad","kind":"iteration_outcome","when":{"calc":"SYNTHETIC_SECRET_286"}}]}}),
    );
    let out = command(dir.path(), "check", "entry.flow.yml", &["--json"]);
    assert!(!out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("steps.yml") && text.contains("flow.steps[0].when"),
        "{text}"
    );
    assert!(!text.contains("SYNTHETIC_SECRET_286"));
}
