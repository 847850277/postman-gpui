//! Exercise the public MCP wire contract, including absent tool arguments.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

// Walk the schemas as clients see them, including nested local definitions.
fn assert_described(root: &Value, schema: &Value) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let pointer = reference
            .strip_prefix('#')
            .expect("expected a local reference");
        let target = root.pointer(pointer).expect("missing schema reference");
        assert_described(root, target);
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            assert!(
                property
                    .get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "missing description for {name}: {property}"
            );
            assert_described(root, property);
        }
    }
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(options) = schema.get(keyword).and_then(Value::as_array) {
            for option in options {
                assert_described(root, option);
            }
        }
    }
    if let Some(items) = schema.get("items") {
        assert_described(root, items);
    }
    if let Some(additional) = schema.get("additionalProperties").filter(|v| v.is_object()) {
        assert_described(root, additional);
    }
}

#[test]
fn stdio_exposes_only_schema_check_and_run_and_executes_a_checked_sql_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("host.yaml");
    fs::write(
        &policy,
        "domains: [sql]\nbudgets: {max_steps: 7, run_timeout_ms: 4321}\ndatasources: {db: {dialect: sqlite, path: data.sqlite}}",
    )
    .unwrap();
    let log = temp.path().join("server.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
        .args(["--domains", "http,sql", "--enable-run", "--policy"])
        .arg(policy)
        .arg("--root")
        .arg(&root)
        .env("RUST_LOG", "rmcp=debug,sqlparser=debug")
        .stderr(fs::File::create(&log).unwrap())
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
    assert!(guide.contains("run is enabled"));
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
    let mut names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["check", "run", "schema"]);
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert!(guide.contains(name));
        let expected = if name == "run" {
            json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true})
        } else {
            json!({"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false})
        };
        assert_eq!(tool["annotations"], expected, "{name}");
        let output = tool.get("outputSchema").expect("missing output schema");
        assert!(output["properties"].is_object(), "{name}");
        assert_described(output, output);
        if name == "run" {
            let properties = &output["$defs"]["ExecutionDiagnostic"]["properties"];
            for name in [
                "category",
                "origin",
                "step_index",
                "check_index",
                "assertion_index",
                "iteration",
                "context",
            ] {
                assert!(properties.get(name).is_some(), "missing {name} in {output}");
            }
            assert!(output["properties"].get("omitted_diagnostics").is_some());
            assert_eq!(
                output["properties"]["omitted_diagnostics_redacted"]["type"],
                "boolean"
            );
            let categories = &output["$defs"]["FailureCategory"]["enum"];
            for name in ["sql_result_limit", "sql_parameters"] {
                assert!(categories.as_array().unwrap().contains(&json!(name)));
            }
        }
        if name == "schema" {
            let input_schema = &tool["inputSchema"];
            if let Some(required) = input_schema["required"].as_array() {
                assert!(!required.contains(&json!("schema_version")));
                assert!(!required.contains(&json!("domains")));
            }
            let input = &input_schema["properties"];
            let version = &input["schema_version"]["anyOf"];
            assert_eq!(version[0]["type"], "integer");
            assert_eq!(version[0]["enum"], json!([2]));
            assert_eq!(version[1]["type"], "null");
            let domains = &input["domains"]["anyOf"];
            assert_eq!(domains[0]["type"], "array");
            assert_eq!(domains[0]["items"]["enum"], json!(["http", "sql"]));
            assert!(
                domains[0].get("minItems").is_none(),
                "empty domains are valid"
            );
            assert_eq!(domains[1]["type"], "null");
        }
    }
    let example = guide
        .lines()
        .find_map(|line| line.strip_prefix("A minimal v2 draft to check is "))
        .unwrap();
    let arguments: Value = serde_json::from_str(example.trim_end_matches('.')).unwrap();
    let checked = call(
        &mut input,
        10,
        "tools/call",
        json!({"name":"check","arguments":arguments}),
    );
    assert_eq!(checked["structuredContent"]["valid"], true);

    let schema = call(&mut input, 5, "tools/call", json!({"name":"schema"}));
    assert_eq!(schema["structuredContent"]["schema_version"], 2);
    assert!(schema["structuredContent"]["schema"]
        .to_string()
        .contains("postgres"));
    assert_eq!(schema["structuredContent"]["domains"], json!(["sql"]));
    let mut doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},"flow":{"name":"stdio","steps":[{"id":"q","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :missing"}],"outputs":[{"name":"answer","value":{"step":"q","output":"scalar"}}]}});
    let invalid = call(
        &mut input,
        6,
        "tools/call",
        json!({"name":"check","arguments":{"document":doc}}),
    );
    assert_eq!(invalid["isError"], false);
    assert_eq!(invalid["structuredContent"]["valid"], false);
    assert_eq!(
        invalid["structuredContent"]["diagnostics"][0]["code"],
        "SqlParameters"
    );
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 'sql-literal-canary'");
    let check = call(
        &mut input,
        11,
        "tools/call",
        json!({"name":"check","arguments":{"document":doc}}),
    );
    assert_eq!(check["structuredContent"]["valid"], true);
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 42");
    fs::write(root.join("answer.flow.yml"), doc.to_string()).unwrap();
    let checked = call(
        &mut input,
        7,
        "tools/call",
        json!({"name":"check","arguments":{"path":"answer.flow.yml"}}),
    );
    assert_eq!(
        checked["structuredContent"],
        json!({
            "valid":true, "summary":{"schema_version":2,"name":"stdio","step_count":1},
            "diagnostics":[]
        })
    );
    assert!(!temp.path().join("data.sqlite").exists());
    let run = call(
        &mut input,
        8,
        "tools/call",
        json!({"name":"run","arguments":{"path":"answer.flow.yml"}}),
    );
    assert_eq!(
        run["structuredContent"],
        json!({
            "schema_version":2,"flow_name":"stdio","outcome":"succeeded",
            "steps":[{"id":"q","outcome":"succeeded"}],"diagnostics":[],
            "outputs":{"answer":42},"redacted_outputs":[]
        })
    );
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 'sql-literal-canary' FROM missing_table_canary");
    fs::write(root.join("answer.flow.yml"), doc.to_string()).unwrap();
    let failed = call(
        &mut input,
        12,
        "tools/call",
        json!({"name":"run","arguments":{"path":"answer.flow.yml"}}),
    );
    assert_eq!(failed["isError"], false);
    assert_eq!(failed["structuredContent"]["outcome"], "failed");
    let d = &failed["structuredContent"]["diagnostics"][0];
    assert_eq!(d["code"], "SqlDriver");
    assert_eq!(
        d["location"],
        json!({"file":"answer.flow.yml","field":"flow.steps[0]","step_id":"q"})
    );
    assert_eq!(
        d["execution"],
        json!({"category":"sql_driver","origin":"step","step_index":0})
    );
    for private in ["canary", "no such table", "SELECT", "data.sqlite"] {
        assert!(!failed.to_string().contains(private));
    }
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
    assert!(!fs::read_to_string(log)
        .unwrap()
        .contains("sql-literal-canary"));
}
