//! Exercise the published files and compare the tool results with the README.
use postman_flow::{
    files::{classify_file, FileKind},
    DomainSet,
};
use postman_flow_mcp::{
    FlowMcpConfig, FlowMcpServer, FlowSource, HostSecurityPolicy, RunFlowArguments, RunFlowOutput,
};
use postman_http::{
    request::{HttpMethod, Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use rmcp::handler::server::wrapper::Parameters;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

fn examples() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/examples"))
}

fn readme_json() -> impl Iterator<Item = Value> {
    include_str!("../README.md")
        .split("```json")
        .skip(1)
        .map(|block| serde_json::from_str(block.split_once("```").unwrap().0).unwrap())
}

fn readme_call(name: &str, path: Option<&str>) -> Value {
    readme_json()
        .find(|v| v["name"] == name && v["arguments"]["path"].as_str() == path)
        .unwrap_or_else(|| panic!("missing README request for {name} {path:?}"))
}

fn run_args(path: &str) -> RunFlowArguments {
    serde_json::from_value(readme_call("run", Some(path))["arguments"].take()).unwrap()
}

fn assert_documented(output: impl Serialize) {
    let actual = serde_json::to_value(output).unwrap();
    assert!(
        readme_json().any(|v| v == actual),
        "missing README result: {actual:#}"
    );
}

fn policy_server(host: &Path) -> FlowMcpServer {
    let policy = host.join("policy.yaml");
    fs::copy(examples().join("policy.yaml"), &policy).unwrap();
    FlowMcpServer::with_config(FlowMcpConfig {
        root: examples().join("workspace"),
        policy: Some(policy),
        ..Default::default()
    })
    .unwrap()
}

fn check_entries(server: &FlowMcpServer, root: &Path, directory: &Path) -> usize {
    let mut count = 0;
    for entry in directory.read_dir().unwrap() {
        let entry = entry.unwrap();
        let file = entry.path();
        if entry.file_type().unwrap().is_dir() {
            count += check_entries(server, root, &file);
        } else if classify_file(&file) == Some(FileKind::Flow) {
            let path = file
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            let result = server
                .check(Parameters(FlowSource {
                    path: Some(path.clone()),
                    ..Default::default()
                }))
                .unwrap()
                .0;
            assert!(result.valid, "{path}: {:?}", result.diagnostics);
            count += 1;
        }
    }
    count
}

#[test]
fn every_workspace_entry_checks_offline_and_under_the_example_policy() {
    let root = examples().join("workspace");
    let host = tempfile::tempdir().unwrap();
    let default = FlowMcpServer::new(&root, None).unwrap();
    for server in [default, policy_server(host.path())] {
        assert_eq!(check_entries(&server, &root, &root), 5);
    }
    HostSecurityPolicy::load(&host.path().join("policy.yaml")).unwrap();
    assert!(!host.path().join("demo.sqlite").exists());
}

#[test]
fn httpbingo_workspace_checks_with_the_documented_http_only_server() {
    let root = examples()
        .join("../../postman-flow/examples/flows")
        .canonicalize()
        .unwrap();
    let server = FlowMcpServer::with_config(FlowMcpConfig {
        root: root.clone(),
        domains: DomainSet::HTTP,
        enable_run: false,
        ..Default::default()
    })
    .unwrap();
    let args = readme_call("schema", None)["arguments"].take();
    let schema = server
        .schema(Parameters(serde_json::from_value(args).unwrap()))
        .unwrap()
        .0;
    assert_eq!(schema.schema_version, 2);
    assert_eq!(schema.domains, ["http"]);
    let args = readme_call("check", Some("httpbingo_minimal.http.yml"))["arguments"].take();
    let result = server
        .check(Parameters(serde_json::from_value(args).unwrap()))
        .unwrap()
        .0;
    assert_documented(result);
    assert_eq!(check_entries(&server, &root, &root), 8);
}

#[test]
fn schema_and_include_diagnostics_match_the_readme() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("common")).unwrap();
    for name in ["composed_includes.flow.yml", "common/apis.yml"] {
        fs::copy(examples().join("workspace").join(name), root.join(name)).unwrap();
    }
    let server = FlowMcpServer::new(root, None).unwrap();
    let args = readme_call("schema", None)["arguments"].take();
    let mut schema = server
        .schema(Parameters(serde_json::from_value(args).unwrap()))
        .unwrap()
        .0;
    // The README excerpts just these two fields of the nested JSON Schema.
    schema
        .schema
        .as_object_mut()
        .unwrap()
        .retain(|k, _| matches!(k.as_str(), "title" | "required"));
    assert_documented(schema);

    let fragment = root.join("common/verify_step.yml");
    let original = include_str!("../examples/workspace/common/verify_step.yml");
    let check = || {
        let args = readme_call("check", Some("composed_includes.flow.yml"))["arguments"].take();
        server
            .check(Parameters(serde_json::from_value(args).unwrap()))
            .unwrap()
            .0
    };
    fs::write(&fragment, original.replace("api: account", "api: acount")).unwrap();
    let invalid = check();
    assert!(!invalid.valid);
    assert_eq!(
        invalid.diagnostics[0].location.file.as_deref(),
        Some("common/verify_step.yml")
    );
    assert_documented(invalid);
    fs::write(fragment, original).unwrap();
    let fixed = check();
    assert!(fixed.valid);
    assert_documented(fixed);
}

fn seed(host: &Path) -> Connection {
    let db = Connection::open(host.join("demo.sqlite")).unwrap();
    db.execute_batch(include_str!("../examples/seed.sql"))
        .unwrap();
    db
}

// Follow the SQLite-only setup in the README. The stdio test loads the full file.
fn sqlite_server(host: &Path, domains: DomainSet) -> FlowMcpServer {
    let mut config: Value =
        yaml_serde::from_str(include_str!("../examples/datasources.yml")).unwrap();
    let orders = config["datasources"]
        .as_object_mut()
        .unwrap()
        .remove("orders")
        .unwrap();
    assert_eq!(
        orders,
        json!({"dialect":"mysql","url_env":"EXAMPLE_MYSQL_URL"})
    );
    let file = host.join("datasources.yml");
    fs::write(&file, yaml_serde::to_string(&config).unwrap()).unwrap();
    FlowMcpServer::with_config(FlowMcpConfig {
        root: examples().join("workspace"),
        datasources: vec![file],
        domains,
        ..Default::default()
    })
    .unwrap()
}

async fn run_sql(server: &FlowMcpServer, path: &str) -> RunFlowOutput {
    let result = server.run(Parameters(run_args(path))).await.unwrap().0;
    assert_eq!(
        result.outcome, "succeeded",
        "{path}: {:?}",
        result.diagnostics
    );
    result
}

#[tokio::test]
async fn sqlite_runs_return_the_documented_values_and_leave_no_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let db = seed(dir.path());
    let server = sqlite_server(dir.path(), DomainSet::SQL);
    let query = run_sql(&server, "sqlite_query.flow.yml").await;
    assert_eq!(query.outputs["customer"], "Ada");
    assert_documented(query);

    let tx = run_sql(&server, "sqlite_tx_write.flow.yml").await;
    assert_eq!(tx.outputs["quantity_in_tx"], 3);
    assert_eq!(tx.outputs["rows_after_rollback"], 0);
    assert_documented(tx);

    // Both profiles point at the same database. Restrict results through either one.
    let restricted = policy_server(dir.path());
    for path in ["sqlite_query.flow.yml", "sqlite_tx_write.flow.yml"] {
        let result = run_sql(&restricted, path).await;
        assert!(!result.outputs.is_empty());
        assert!(result.outputs.values().all(|v| v == "[REDACTED]"));
    }
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM inventory", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

struct Fixtures {
    expect_auth: bool,
}

impl HttpTransport for Fixtures {
    async fn execute(
        &self,
        request: Request,
        _: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        assert_eq!(request.method, HttpMethod::GET);
        if self.expect_auth {
            assert!(request
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer demo-only"));
        }
        let body = match request.url.as_str() {
            "http://127.0.0.1:8080/account.json" => include_str!("../examples/http/account.json"),
            "http://127.0.0.1:8080/orders/7.json" => include_str!("../examples/http/orders/7.json"),
            other => panic!("unexpected URL {other}"),
        };
        Ok(HttpResponse::success(body.into()))
    }
}

#[tokio::test]
async fn http_inputs_and_policy_produce_the_documented_reports() {
    let root = examples().join("workspace");
    let server = FlowMcpServer::new(&root, None).unwrap();
    let call = || run_args("minimal_http.flow.yml");
    let result = server
        .run_with_transport(call(), Fixtures { expect_auth: true })
        .await
        .unwrap();
    assert_eq!(result.outputs["account_id"], "[REDACTED]");
    assert_eq!(result.redacted_outputs, ["account_id"]);
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("demo-only"));
    assert_documented(result);

    let dir = tempfile::tempdir().unwrap();
    let blocked = policy_server(dir.path())
        .run_with_transport(call(), Fixtures { expect_auth: true })
        .await
        .unwrap();
    assert_eq!(blocked.outcome, "failed");
    assert_documented(blocked);
}

async fn run_fixture(server: &FlowMcpServer, path: &str) -> RunFlowOutput {
    let args = serde_json::from_value(json!({"path":path})).unwrap();
    let result = server
        .run_with_transport(args, Fixtures { expect_auth: false })
        .await
        .unwrap();
    assert_eq!(
        result.outcome, "succeeded",
        "{path}: {:?}",
        result.diagnostics
    );
    result
}

#[tokio::test]
async fn repeated_includes_read_the_same_account() {
    let server = FlowMcpServer::new(examples().join("workspace"), None).unwrap();
    let composed = run_fixture(&server, "composed_includes.flow.yml").await;
    assert_eq!(composed.steps[1].id, "again_verify");
    assert_eq!(composed.outputs["first_id"], 7);
    assert_eq!(composed.outputs["second_id"], 7);
}

#[tokio::test]
async fn repeated_include_status_failure_points_back_to_the_documented_fragment() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct ChangedStatus(AtomicBool);
    impl HttpTransport for ChangedStatus {
        async fn execute(
            &self,
            request: Request,
            options: RequestOptions,
        ) -> Result<HttpResponse, HttpError> {
            let mut response = Fixtures { expect_auth: false }
                .execute(request, options)
                .await?;
            if self.0.swap(true, Ordering::Relaxed) {
                response.status = 503;
            }
            Ok(response)
        }
    }

    let server = FlowMcpServer::new(examples().join("workspace"), None).unwrap();
    let result = server
        .run_with_transport(
            run_args("composed_includes.flow.yml"),
            ChangedStatus(AtomicBool::new(false)),
        )
        .await
        .unwrap();
    assert_eq!(result.outcome, "failed");
    assert_documented(result);
}

#[tokio::test]
async fn mixed_http_and_sql_follow_the_database_state() {
    let dir = tempfile::tempdir().unwrap();
    let db = seed(dir.path());
    let server = sqlite_server(dir.path(), DomainSet::ALL);
    let active = run_fixture(&server, "http_sql_e2e.flow.yml").await;
    assert_eq!(
        active.outputs["account"],
        json!({"id":7,"name":"Ada","state":"active","orders":[{"id":42,"quantity":2}]})
    );
    db.execute("UPDATE accounts SET state = 'inactive' WHERE id = 7", [])
        .unwrap();
    let inactive = run_fixture(&server, "http_sql_e2e.flow.yml").await;
    assert_eq!(inactive.steps[2].outcome, "skipped");
    assert_eq!(inactive.outputs["account"]["orders"], json!([]));
}

#[test]
fn full_datasource_template_loads_and_disabled_run_is_a_tool_error() {
    // Scope the example MySQL URL to this child, even when tests run in parallel.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("datasources.yml");
    fs::copy(examples().join("datasources.yml"), &file).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
        .env("EXAMPLE_MYSQL_URL", "mysql://127.0.0.1/example")
        .arg("--root")
        .arg(examples().join("workspace"))
        .arg("--datasources")
        .arg(file)
        .arg("--disable-run")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut receive = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"examples","version":"1"}
    }});
    writeln!(input, "{init}").unwrap();
    assert!(receive()["result"]["capabilities"]["tools"].is_object());
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    writeln!(input, "{ready}").unwrap();
    let list = json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}});
    writeln!(input, "{list}").unwrap();
    let response = receive();
    let mut names = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["check", "run", "schema"]);
    let params = readme_call("run", Some("minimal_http.flow.yml"));
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params});
    writeln!(input, "{call}").unwrap();
    let result = receive()["result"].take();
    drop(input);
    assert!(child.wait().unwrap().success());
    assert_eq!(result["isError"], true);
    assert_documented(result);
}

#[test]
fn postgres_template_matches_the_offline_accounts_example() {
    let profile: Value = yaml_serde::from_str(include_str!("../examples/postgres.yml")).unwrap();
    assert_eq!(
        profile,
        json!({"datasources":{"accounts":{"dialect":"postgres","url_env":"ACCOUNTS_DATABASE_URL"}}})
    );
    let yaml = include_str!("../../postman-flow/examples/multi_domain/accounts.flow.yaml");
    let host = tempfile::tempdir().unwrap();
    let server = FlowMcpServer::new(host.path(), None).unwrap();
    let check = server
        .check(Parameters(
            serde_json::from_value(json!({"yaml":yaml})).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(check.valid);
    assert!(include_str!("../README.md").contains("examples/postgres.yml"));
}
