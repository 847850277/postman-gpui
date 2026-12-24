//! Exercise the public MCP wire contract, including absent tool arguments.
#[path = "stdio/analysis.rs"]
mod analysis;
#[path = "stdio/discovery.rs"]
mod discovery;
#[path = "stdio/patch.rs"]
mod patch;
#[path = "stdio/run.rs"]
mod run;
#[path = "stdio/snippets.rs"]
mod snippets;
#[path = "stdio/workspace.rs"]
mod workspace;

use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    net::TcpListener,
    process::{Child, ChildStdout, Command, Stdio},
};

fn guide() -> String {
    fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/FLOW_PROTOCOL.md")).unwrap()
}

fn example_json(section: &str) -> Value {
    let block = section
        .split_once("```json")
        .expect("missing JSON example")
        .1;
    let (json, _) = block.split_once("```").expect("unclosed JSON example");
    serde_json::from_str(json).expect("invalid JSON in FLOW_PROTOCOL.md")
}

struct Host {
    child: Child,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl Host {
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut host = Self {
            child,
            output,
            id: 0,
        };
        let init = host.call(
            "initialize",
            json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"offline-test","version":"1"},"capabilities":{}}),
        );
        assert!(init["capabilities"]["tools"].is_object());
        assert!(init["capabilities"]["resources"].is_object());
        assert_eq!(init["instructions"], guide());
        host.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        host
    }

    fn send(&mut self, request: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
    }

    fn exchange(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let mut reply = self.exchange(method, params);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].take()
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let mut reply = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert_eq!(reply["isError"], false, "{name}: {reply}");
        reply["structuredContent"].take()
    }

    fn discover_protocol(&mut self) -> Value {
        let expected = guide();
        let list = self.call("resources/list", json!({}));
        assert_eq!(list["resources"].as_array().unwrap().len(), 1);
        let resource = &list["resources"][0];
        assert_eq!(resource["uri"], "flow://protocol");
        assert_eq!(resource["mimeType"], "text/markdown");
        assert_eq!(resource["size"], expected.len());
        let read = self.call("resources/read", json!({"uri":resource["uri"]}));
        assert_eq!(
            read["contents"],
            json!([{"uri":"flow://protocol","mimeType":"text/markdown","text":expected}])
        );
        list
    }

    fn finish(mut self) {
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn protocol_has_six_ordered_sections_and_fits_the_initialization_budget() {
    const MAX_BYTES: usize = 40_960;
    let text = guide();
    assert!(
        text.len() <= MAX_BYTES,
        "FLOW_PROTOCOL.md is {} UTF-8 bytes, budget is {MAX_BYTES}",
        text.len()
    );
    assert_eq!(text.lines().next(), Some("# FLOW_PROTOCOL v1"));
    assert_eq!(
        text.lines()
            .filter_map(|line| line.strip_prefix("## "))
            .collect::<Vec<_>>(),
        [
            "1. Core principles",
            "2. Tool selection decision table",
            "3. Recommended workflow",
            "4. Error handling and recovery",
            "5. Execution permissions and sensitive data",
            "6. Agent operating rules",
        ]
    );
}

// Only the Arguments column uses code spans for parameter names. Result
// fields in the last column must not be mistaken for tool inputs.
fn check_tool_index(text: &str, tools: &[Value]) -> Result<(), String> {
    let mut schemas: BTreeMap<_, _> = tools
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), &t["inputSchema"]))
        .collect();
    let table = text
        .split_once("## 2. Tool selection decision table")
        .unwrap()
        .1
        .split_once("## 3. Recommended workflow")
        .unwrap()
        .0;
    let mut stale = Vec::new();
    for row in table.lines().filter(|s| s.starts_with('|')).skip(2) {
        let cells: Vec<_> = row.trim_matches('|').split('|').map(str::trim).collect();
        let [scenario, tool, arguments, action] = cells.as_slice() else {
            return Err(format!("Invalid decision row: {row}"));
        };
        let name = tool.trim_matches('`');
        if scenario.is_empty() || arguments.is_empty() || action.is_empty() {
            return Err(format!("Incomplete decision row for {name}: {row}"));
        }
        let Some(schema) = schemas.remove(name) else {
            stale.push(name);
            continue;
        };
        let properties = schema["properties"].as_object().unwrap();
        let documented: BTreeSet<_> = arguments.split('`').skip(1).step_by(2).collect();
        let actual: BTreeSet<_> = properties.keys().map(String::as_str).collect();
        assert_eq!(documented, actual, "{name} argument names");
        for (key, property) in properties {
            if let Some(default) = property.get("default").filter(|d| !d.is_null()) {
                assert!(
                    arguments.contains(&format!("`{key}` (default {default})")),
                    "{name}.{key} defaults to {default}, found: {arguments}"
                );
            }
        }
    }
    if !schemas.is_empty() || !stale.is_empty() {
        let missing: Vec<_> = schemas.keys().collect();
        return Err(format!(
            "Missing tools: {missing:?}, stale or duplicate tools: {stale:?}"
        ));
    }
    Ok(())
}

#[test]
fn decision_table_matches_live_tools_and_detects_missing_and_stale_names() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root.path()),
    );
    let list = host.call("tools/list", json!({}));
    let tools = list["tools"].as_array().unwrap();
    let text = guide();
    check_tool_index(&text, tools).unwrap();
    let missing = text
        .lines()
        .filter(|line| !line.contains("| `inspect_flow` |"))
        .collect::<Vec<_>>()
        .join("\n");
    let error = check_tool_index(&missing, tools).unwrap_err();
    assert!(error.contains("inspect_flow"), "{error}");
    let stale = text.replace("`inspect_flow`", "`old_inspect`");
    let error = check_tool_index(&stale, tools).unwrap_err();
    assert!(
        error.contains("old_inspect") && error.contains("inspect_flow"),
        "{error}"
    );

    let caps = host.tool("get_capabilities", json!({}));
    let default = host.tool("get_dsl_schema", json!({}));
    assert_eq!(default["domains"], caps["domains"]);
    assert_eq!(default["schema_version"], 2);
    assert!(text.contains("Defaults to v2 and active domains"));
    let v1 = host.tool("get_dsl_schema", json!({"schema_version":1}));
    assert_eq!(v1["domains"], json!(["http"]));
    host.finish();
}

#[test]
fn unknown_resources_cannot_read_files_and_do_not_break_the_session() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("private.flow.yml");
    fs::write(&file, "private-canary").unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root.path()),
    );
    let file_uri = url::Url::from_file_path(&file).unwrap();
    for uri in [
        "flow://unknown",
        "flow://protocol/private.flow.yml",
        file_uri.as_str(),
    ] {
        let reply = host.exchange("resources/read", json!({"uri":uri}));
        assert_eq!(reply["error"]["code"], -32002, "{reply}");
        assert!(reply.get("result").is_none());
        assert!(!reply.to_string().contains("private"));
    }
    host.discover_protocol();
    host.finish();
}

#[test]
fn default_host_advertises_read_only_discovery_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root.path()),
    );
    host.discover_protocol();
    let tools = host.call("tools/list", json!({}));
    let tool = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "get_capabilities")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["openWorldHint"], false);
    assert!(tool["outputSchema"]["properties"]["domains"].is_object());
    let caps = host.call("tools/call", json!({"name":"get_capabilities"}));
    assert_eq!(
        caps["structuredContent"],
        json!({
            "schema_versions": [1, 2],
            "domains": ["http", "sql"],
            "execution_enabled": false,
            "source_read_enabled": false,
            "budgets": {"max_steps":256, "run_timeout_ms":null, "max_request_timeout_ms":null},
            "file_suffixes": [".http.yml", ".http.yaml", ".flow.yml", ".flow.yaml"],
            "http_execution": "disabled",
            "datasources": {"mode":"flow_declared"}
        })
    );
    host.finish();
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn discovery_reports_only_effective_metadata_without_opening_connections() {
    let database = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    database.set_nonblocking(true).unwrap();
    let address = database.local_addr().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("policy.yml");
    let catalog = temp.path().join("catalog.yml");
    fs::write(
        &policy,
        r#"
http_allowlist:
  - {schemes: [https], host: hidden.invalid, ports: [8443], allow_redirects: true}
budgets: {max_steps: 7, max_request_timeout_ms: 300, run_timeout_ms: 900}
datasources:
  audit:
    dialect: mysql
    url_env: TEST_MCP_DATABASE_URL
    sensitive: true
    write_policy: {insert: true, update: true, upsert: true, table_allowlist: [private_table]}
  other: {dialect: sqlite, path: hidden.sqlite}
  local: {dialect: sqlite, path: untouched.sqlite}
"#,
    )
    .unwrap();
    fs::write(
        &catalog,
        r#"
datasources:
  audit:
    dialect: mysql
    sensitive: true
    write_policy: {insert: true, table_allowlist: [private_table]}
  local: {dialect: sqlite}
"#,
    )
    .unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(&root)
            .args(["--max-steps", "100", "--enable-run", "--policy"])
            .arg(&policy)
            .arg("--datasources")
            .arg(&catalog)
            .env(
                "TEST_MCP_DATABASE_URL",
                format!("mysql://private-user:test-password@{address}/db"),
            ),
    );
    let resources = host.discover_protocol();
    let reply = host.call(
        "tools/call",
        json!({"name":"get_capabilities","arguments":{}}),
    );
    let caps = &reply["structuredContent"];
    assert_eq!(caps["execution_enabled"], true);
    assert_eq!(
        caps["budgets"],
        json!({"max_steps":7,"run_timeout_ms":900,"max_request_timeout_ms":300})
    );
    assert_eq!(
        caps["http_execution"],
        if cfg!(feature = "http-client") {
            "allowlist_only"
        } else {
            "client_unavailable"
        }
    );
    assert_eq!(
        caps["datasources"],
        json!({"mode":"restricted","profiles":{
            "audit":{"dialect":"mysql","sensitive":true,"allowed_operations":["select","insert"]},
            "local":{"dialect":"sqlite","sensitive":false,"allowed_operations":["select"]}
        }})
    );
    // Check both copies of the result (MCP content and structuredContent).
    let wire = json!([resources, reply]).to_string();
    for private in [
        "private-user",
        "test-password",
        "mysql://",
        "127.0.0.1",
        "hidden.invalid",
        "8443",
        "private_table",
        "TEST_MCP_DATABASE_URL",
        "untouched.sqlite",
        "hidden.sqlite",
        "other",
        temp.path().to_str().unwrap(),
    ] {
        assert!(!wire.contains(private), "disclosed {private}");
    }
    host.finish();
    assert_eq!(database.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert!(!temp.path().join("untouched.sqlite").exists());
    assert!(!temp.path().join("hidden.sqlite").exists());
}

fn author_sql_example(host: &mut Host) -> Value {
    let schema = host.tool("get_dsl_schema", json!({"domains":["sql"]}));
    assert_eq!(schema["schema_version"], 2);
    assert_eq!(schema["domains"], json!(["sql"]));
    let help = host.tool(
        "get_dsl_help",
        json!({"topic":"sql_parameters","domains":["sql"]}),
    );
    assert!(help["topic"]["example"]["params"].is_object());
    let examples = host.tool(
        "list_flow_examples",
        json!({"query":"SQLite","domains":["sql"]}),
    );
    let example = examples["examples"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "sql_scalar")
        .unwrap();
    let mut document =
        host.tool("get_flow_example", json!({"id": example["id"]}))["document"].take();

    let text = guide();
    let (_, workflow) = text.split_once("## 3. Recommended workflow").unwrap();
    let (draft, repair) = workflow
        .split_once("## 4. Error handling and recovery")
        .unwrap();
    document["flow"]["steps"][0] = example_json(draft);
    let invalid = host.tool("validate_flow", json!({"document":document}));
    assert_eq!(invalid["valid"], false);
    let diagnostic = &invalid["diagnostics"][0];
    assert_eq!(diagnostic["code"], "SqlParameters");
    assert_eq!(diagnostic["location"]["field"], "flow.steps[0].params");
    assert!(diagnostic["hint"]
        .as_str()
        .unwrap()
        .contains("every binding exactly once"));
    document["flow"]["steps"][0]["params"] = example_json(repair);

    let valid = host.tool("validate_flow", json!({"document":document}));
    assert_eq!(valid["valid"], true, "{}", valid["diagnostics"]);
    let summary = host.tool("inspect_flow", json!({"document":document}));
    assert_eq!(summary, valid["summary"]);
    assert_eq!(summary["step_count"], 1);
    assert_eq!(summary["steps"][0]["request_kind"], "sql");
    assert_eq!(summary["outputs"], json!(["value"]));
    let saved = host.tool(
        "create_flow",
        json!({"document":document,"path":"answer.flow.yml"}),
    );
    assert_eq!(saved["created"], true);
    assert_eq!(saved["path"], "answer.flow.yml");
    assert_eq!(saved["canonical_yaml"], valid["canonical_yaml"]);
    saved
}

#[test]
fn documented_workflow_stops_after_saving_or_runs_with_permission() {
    for enable_run in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("flows");
        fs::create_dir(&root).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"));
        command
            .arg("--root")
            .arg(&root)
            .args(["--domains", "http,sql", "--max-steps", "5"]);
        if enable_run {
            let policy = temp.path().join("host.yaml");
            fs::write(
                &policy,
                "domains: [sql]\ndatasources: {db: {dialect: sqlite, path: data.sqlite}}",
            )
            .unwrap();
            command.args(["--enable-run", "--policy"]).arg(policy);
        }

        let mut host = Host::start(&mut command);
        let caps = host.tool("get_capabilities", json!({}));
        assert_eq!(caps["execution_enabled"], enable_run);
        assert_eq!(caps["http_execution"], "disabled");
        if enable_run {
            assert_eq!(caps["schema_versions"], json!([2]));
            assert_eq!(caps["domains"], json!(["sql"]));
            assert_eq!(
                caps["budgets"],
                json!({"max_steps":5,"run_timeout_ms":30000,"max_request_timeout_ms":null})
            );
            let db = &caps["datasources"]["profiles"]["db"];
            assert_eq!(db["dialect"], "sqlite");
            assert_eq!(db["allowed_operations"], json!(["select"]));
        } else {
            assert_eq!(caps["datasources"]["mode"], "flow_declared");
        }

        let saved = author_sql_example(&mut host);
        let yaml = fs::read_to_string(root.join("answer.flow.yml")).unwrap();
        assert_eq!(saved["canonical_yaml"], yaml);
        assert!(!temp.path().join("data.sqlite").exists());
        if caps["execution_enabled"] == true {
            let run = host.tool("run_flow", json!({"path":saved["path"]}));
            assert_eq!(run["outcome"], "succeeded", "{run}");
            assert_eq!(run["outputs"]["value"], 42);
        }
        host.finish();
    }
}
