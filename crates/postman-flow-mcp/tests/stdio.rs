//! Exercise the public MCP wire contract, including absent tool arguments.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    net::TcpListener,
    process::{Child, ChildStdout, Command, Stdio},
};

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
        assert!(init["instructions"]
            .as_str()
            .unwrap()
            .contains("get_capabilities"));
        host.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        host
    }

    fn send(&mut self, request: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    fn finish(mut self) {
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn default_host_advertises_read_only_discovery_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root.path()),
    );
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
    let wire = reply.to_string();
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

#[test]
fn stdio_host_exposes_structured_corrections_and_executes_a_saved_sql_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("host.yaml");
    fs::write(
        &policy,
        "domains: [sql]\ndatasources: {db: {dialect: sqlite, path: data.sqlite}}",
    )
    .unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .args([
                "--domains",
                "http,sql",
                "--max-steps",
                "5",
                "--enable-run",
                "--policy",
            ])
            .arg(policy)
            .arg("--root")
            .arg(&root),
    );
    let caps = host.call("tools/call", json!({"name":"get_capabilities"}));
    let caps = &caps["structuredContent"];
    assert_eq!(caps["schema_versions"], json!([2]));
    assert_eq!(caps["domains"], json!(["sql"]));
    assert_eq!(caps["execution_enabled"], true);
    assert_eq!(
        caps["budgets"],
        json!({"max_steps":5,"run_timeout_ms":30000,"max_request_timeout_ms":null})
    );
    assert_eq!(caps["http_execution"], "disabled");
    assert_eq!(caps["datasources"]["profiles"]["db"]["dialect"], "sqlite");
    assert!(!temp.path().join("data.sqlite").exists());
    let schema = host.call("tools/call", json!({"name":"get_dsl_schema"}));
    assert_eq!(schema["structuredContent"]["schema_version"], 2);
    assert_eq!(schema["structuredContent"]["domains"], json!(["sql"]));
    let mut doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},"flow":{"name":"stdio","steps":[{"id":"q","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :missing"}],"outputs":[{"name":"answer","value":{"step":"q","output":"scalar"}}]}});
    let invalid = host.call(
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
    let saved = host.call(
        "tools/call",
        json!({"name":"create_flow","arguments":{"document":doc,"path":"answer.flow.yml"}}),
    );
    assert_eq!(saved["structuredContent"]["created"], true);
    let run = host.call(
        "tools/call",
        json!({"name":"run_flow","arguments":{"path":"answer.flow.yml"}}),
    );
    assert_eq!(run["structuredContent"]["outcome"], "succeeded");
    assert_eq!(run["structuredContent"]["outputs"]["answer"], 42);
    host.finish();
}
