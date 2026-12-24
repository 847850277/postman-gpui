//! Exercise the public MCP wire contract, including absent tool arguments.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn stdio_host_exposes_structured_corrections_and_executes_a_saved_sql_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("host.yaml");
    fs::write(
        &policy,
        "domains: [sql]\nbudgets: {max_steps: 7, run_timeout_ms: 4321}\ndatasources: {db: {dialect: sqlite, path: data.sqlite}}",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
        .args(["--domains", "http,sql", "--enable-run", "--policy"])
        .arg(policy)
        .arg("--root")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let send = |input: &mut std::process::ChildStdin, request: Value| {
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
    };
    let mut call = |input: &mut std::process::ChildStdin, id: u64, method: &str, params: Value| {
        send(
            input,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        );
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    };
    let init = call(
        &mut input,
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"offline-test","version":"1"},"capabilities":{}}),
    );
    send(
        &mut input,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    assert!(init["capabilities"]["resources"].is_object());
    let guide = init["instructions"].as_str().unwrap();
    assert!(guide.contains("Active domains: sql."));
    assert!(guide.contains("7 step definitions"));
    assert!(guide.contains("run_flow is enabled"));
    assert!(guide.contains("4321 ms"));
    assert!(!guide.contains("data.sqlite"));

    let list = call(&mut input, 2, "resources/list", json!({}));
    let resources = list["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["uri"], "flow://protocol");
    let read = call(
        &mut input,
        3,
        "resources/read",
        json!({"uri":resources[0]["uri"]}),
    );
    assert_eq!(read["contents"][0]["text"], guide);
    let list = call(&mut input, 4, "tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    for tool in tools {
        assert!(guide.contains(tool["name"].as_str().unwrap()));
    }

    let schema = call(
        &mut input,
        5,
        "tools/call",
        json!({"name":"get_dsl_schema"}),
    );
    assert_eq!(schema["structuredContent"]["schema_version"], 2);
    assert_eq!(schema["structuredContent"]["domains"], json!(["sql"]));
    let mut doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},"flow":{"name":"stdio","steps":[{"id":"q","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :missing"}],"outputs":[{"name":"answer","value":{"step":"q","output":"scalar"}}]}});
    let invalid = call(
        &mut input,
        6,
        "tools/call",
        json!({"name":"validate_flow","arguments":{"document":doc}}),
    );
    assert_eq!(invalid["isError"], false);
    assert_eq!(invalid["structuredContent"]["valid"], false);
    assert_eq!(
        invalid["structuredContent"]["diagnostics"][0]["code"],
        "SqlParameters"
    );
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 42");
    let saved = call(
        &mut input,
        7,
        "tools/call",
        json!({"name":"create_flow","arguments":{"document":doc,"path":"answer.flow.yml"}}),
    );
    assert_eq!(saved["structuredContent"]["created"], true);
    let run = call(
        &mut input,
        8,
        "tools/call",
        json!({"name":"run_flow","arguments":{"path":"answer.flow.yml"}}),
    );
    assert_eq!(run["structuredContent"]["outcome"], "succeeded");
    assert_eq!(run["structuredContent"]["outputs"]["answer"], 42);
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri":"flow://unknown"}}),
    );
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["code"], -32002);
    drop(input);
    assert!(child.wait().unwrap().success());
}
