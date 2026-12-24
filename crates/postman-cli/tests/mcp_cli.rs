use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_postman-g");

#[test]
fn mcp_has_its_own_help() {
    let top = Command::new(CLI).arg("--help").output().unwrap();
    assert!(top.status.success());
    assert!(String::from_utf8_lossy(&top.stdout).contains("postman-g mcp"));
    for flag in ["-h", "--help"] {
        let output = Command::new(CLI).args(["mcp", flag]).output().unwrap();
        assert!(output.status.success());
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(help.starts_with("Usage: postman-g mcp "));
        for option in [
            "--root",
            "--max-steps",
            "--domains",
            "--datasources",
            "--policy",
            "--disable-run",
        ] {
            assert!(help.contains(option), "{help}");
        }
    }
}

#[test]
fn mcp_rejects_bad_options_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("db.yml"),
        "datasources: {db: {dialect: sqlite}}",
    )
    .unwrap();
    for (args, message) in [
        (&["--max-steps", "0"][..], "--max-steps"),
        (&["--enable-run", "--disable-run"], "conflict"),
        (
            &["--datasources", "db.yml", "--datasources", "db.yml"],
            "duplicate datasource",
        ),
        (&["--root"], "--root requires a value"),
        (&["--domains", "sql,none"], "none must be the only domain"),
    ] {
        let output = Command::new(CLI)
            .current_dir(dir.path())
            .arg("mcp")
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{error}");
    }
}

#[test]
fn mcp_stdio_checks_and_runs_the_same_typed_inputs_as_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let flow = dir.path().join("inputs.flow.yml");
    let policy = dir.path().join("host.yml");
    fs::write(&policy, "budgets: {run_timeout_ms: 4321}").unwrap();
    fs::write(
        &flow,
        json!({
            "schema_version": 2,
            "flow": {
                "name": "inputs",
                "inputs": [{"name":"code"}, {"name":"quantity"}],
                "steps": [{"kind":"iteration_outcome","id":"state"}],
                "outputs": [
                    {"name":"code","value":{"input":"code"}},
                    {"name":"quantity","value":{"input":"quantity"}}
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    // A CLI suite can share inputs across files. The MCP request binds only declared inputs.
    let cli = Command::new(CLI)
        .arg("run")
        .arg(&flow)
        .args([
            "--json",
            "--input",
            r#"code="123""#,
            "--input",
            "quantity=42",
            "--input",
            "other_flow=1",
        ])
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let suite: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let outputs = &suite["files"][0]["report"]["outputs"];
    assert_eq!(*outputs, json!({"code":"123","quantity":42}));

    for flag in ["--enable-run", "--disable-run"] {
        let mut child = Command::new(CLI)
            .args([
                "mcp",
                flag,
                "--domains",
                "none",
                "--max-steps",
                "7",
                "--policy",
            ])
            .arg(&policy)
            .arg("--root")
            .arg(dir.path())
            .env("RUST_LOG", "info")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut call = |id: u64, method: &str, params: Value| {
            let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            writeln!(input, "{frame}").unwrap();
            let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(reply["id"], id);
            assert!(reply.get("error").is_none(), "{reply}");
            if method == "initialize" {
                let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
                writeln!(input, "{ready}").unwrap();
            }
            reply["result"].clone()
        };
        let init = call(
            1,
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"offline-test","version":"1"}
            }),
        );
        let instructions = init["instructions"].as_str().unwrap();
        assert!(instructions.contains("7 step definitions"));
        let list = call(2, "tools/list", json!({}));
        let mut names: Vec<_> = list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["check", "run", "schema"]);
        let schema = call(3, "tools/call", json!({"name":"schema"}));
        assert_eq!(schema["structuredContent"]["domains"], json!([]));
        let check = call(
            4,
            "tools/call",
            json!({"name":"check","arguments":{"path":"inputs.flow.yml"}}),
        );
        assert_eq!(check["structuredContent"]["valid"], true);
        let run = call(
            5,
            "tools/call",
            json!({"name":"run","arguments":{
                "path":"inputs.flow.yml","inputs":{"code":"123","quantity":42}
            }}),
        );
        if flag == "--disable-run" {
            assert_eq!(run["isError"], true);
            assert!(run["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("execution disabled"));
        } else {
            assert!(instructions.contains("4321 ms"));
            assert_eq!(run["structuredContent"]["outcome"], "succeeded");
            assert_eq!(&run["structuredContent"]["outputs"], outputs);
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        assert!(lines.next().is_none());
    }
}
