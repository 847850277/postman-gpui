#[path = "../../postman-flow/tests/multi_domain_support/mod.rs"]
mod support;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use support::*;

fn command(action: &str, file: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_postman-g"));
    c.arg(action)
        .arg(file)
        .arg("--json")
        .env_remove("RUST_LOG")
        .env("NO_PROXY", "127.0.0.1");
    c
}
fn report(output: &Output, exit: i32) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(exit), "{stdout}\n{stderr}");
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));
    let suite: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(suite["schema_version"], 1);
    assert_eq!(suite["success"], exit == 0);
    suite["files"][0]["report"].clone()
}
#[test]
fn unsupported_versions_fail_preflight_for_check_and_run() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("unsupported.flow.yml");
    for version in [1, 3] {
        fs::write(&file,format!("flow: {{name: demo, steps: [{{id: fetch, kind: http, method: GET, url: 'https://example.invalid'}}]}}\nschema_version: {version}")).unwrap();
        for action in ["check", "run"] {
            let result = report(&command(action, &file).output().unwrap(), 2);
            let error = result["error"].as_str().unwrap();
            for expected in [
                "UnsupportedVersion",
                "schema_version (2:1)",
                "schema_version: 2",
                "Flow v2 reference",
                "MCP schema {}",
            ] {
                assert!(error.contains(expected), "{error}");
            }
        }
    }
}

fn serve(
    stream: TcpStream,
    respond: impl FnOnce(&str, &str, &[(String, String)], &[u8]) -> (u16, Value),
) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut line = first.split_whitespace();
    let method = line.next().unwrap();
    let path = line.next().unwrap();
    let mut headers = Vec::new();
    let mut length = 0;
    loop {
        let mut s = String::new();
        assert!(reader.read_line(&mut s).unwrap() > 0);
        if s == "\r\n" {
            break;
        }
        let (k, v) = s.trim_end().split_once(':').unwrap();
        if k.eq_ignore_ascii_case("content-length") {
            length = v.trim().parse().unwrap();
        }
        headers.push((k.to_owned(), v.trim().to_owned()));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (code, body) = respond(method, path, &headers, &body);
    let body = body.to_string();
    write!(reader.into_inner(),"HTTP/1.1 {code} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}

fn run(lab: &Lab, file: &str) -> Value {
    let input = fixture(file);
    let check = command("check", &input)
        .arg("--datasources")
        .arg(&lab.config)
        .output()
        .unwrap();
    report(&check, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let service = lab.service.clone();
    let server = thread::spawn(move || {
        while !flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    serve(s, |m, p, h, b| service.respond(m, p, h, b));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => panic!("accept: {e}"),
            }
        }
    });
    let result = command("run", &input)
        .arg("--datasources")
        .arg(&lab.config)
        .arg("--var")
        .arg(format!("host={host}"))
        .arg("--input")
        .arg(format!("spot_host={host}"))
        .arg("--input")
        .arg(format!("bark_url={host}/bark"))
        .arg("--input")
        .arg(format!("run_at_ms={NOW}"))
        .args(["--timeout-ms", "3000", "--no-follow-redirects", "--verbose"])
        .output();
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    let result = result.unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let exit = if stdout.contains("\"completed_with_errors\"") {
        1
    } else {
        0
    };
    for bytes in [&result.stdout, &result.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains(lab.directory.path().to_str().unwrap()));
    }
    report(&result, exit)
}
#[test]
fn binary_api_and_database_verification() {
    api_db(run);
}
#[test]
fn binary_decimal_monitor_boundary_and_alert() {
    monitor(run);
}
#[test]
fn binary_mixed_batch_retry_and_idempotency() {
    mixed_batch(run);
}
#[test]
fn binary_reconciles_a_committed_grant() {
    reconcile(run);
}

#[test]
fn checks_validate_profiles_without_opening_database_files() {
    let lab = Lab::new();
    let source = fixture(API);
    let absent = lab.directory.path().join("accounts.db");
    for args in [vec!["check"], vec!["run", "--check"]] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_postman-g"));
        let result = c
            .args(args)
            .arg(&source)
            .arg("--datasources")
            .arg(&lab.config)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(report(&result, 0)["step_count"], 3);
        assert!(!absent.exists());
    }
    let mysql = "accounts={dialect: mysql, url: 'mysql://operator:dsnCanary@127.0.0.1/db'}";
    let bad = command("check", &source)
        .arg("--datasource")
        .arg(mysql)
        .output()
        .unwrap();
    let f = report(&bad, 2);
    assert!(f["error"].as_str().unwrap().contains("dialect"));
    let observed = format!(
        "{}{}",
        String::from_utf8_lossy(&bad.stdout),
        String::from_utf8_lossy(&bad.stderr)
    );
    assert!(!observed.contains("dsnCanary"));
    assert!(!absent.exists());
    for bad in [
        "accounts={dialect: sqlite, path: hiddenCanary, password: dsnCanary}",
        "accounts={dialect: mysql, url: dsnCanary}",
    ] {
        let result = command("check", &source)
            .arg("--datasource")
            .arg(bad)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&result.stderr).contains("Canary"));
    }
}

#[test]
fn human_step_summaries_use_status_markers_and_dsl_kinds() {
    let lab = Lab::new();
    let file = lab.directory.path().join("summaries.flow.yaml");
    fs::write(
        &file,
        r#"
schema_version: 2
datasources: {accounts: {dialect: sqlite}}
flow:
  name: Step summaries
  steps:
    - {id: notify, kind: http, when: {eq: [draft, ready]}, method: GET, url: 'http://unused.test'}
    - {id: begin, kind: sql_transaction, datasource: accounts, dialect: sqlite, action: begin, transaction: tx}
    - {id: commit, kind: sql_transaction, datasource: accounts, dialect: sqlite, action: commit, transaction: tx}
    - id: batch
      kind: for_each
      items: {literal: [1]}
      as: item
      max_iterations: 1
      steps:
        - id: poll
          kind: repeat_until
          max_iterations: 1
          interval_ms: 1
          timeout_ms: 1000
          until: {eq: [{step: result, output: has_failure}, {literal: false}]}
          steps: [{id: result, kind: iteration_outcome}]
    - id: check_row
      kind: sql
      datasource: accounts
      dialect: sqlite
      sql: SELECT 1
      assertions: [{actual: {kind: scalar}, predicate: eq, expected: {literal: 2}}]
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("run")
        .arg(&file)
        .arg("--datasources")
        .arg(&lab.config)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for line in [
        "  SKIPPED notify (http)",
        "  PASS begin (sql_transaction)",
        "  PASS commit (sql_transaction)",
        "  PASS result (iteration_outcome)",
        "  PASS poll (repeat_until)",
        "  PASS batch (for_each)",
        "  FAIL check_row (sql)",
    ] {
        assert!(stdout.lines().any(|actual| actual == line), "{stdout}");
    }
}

#[test]
fn binary_preflights_whole_suite_and_reports_partial_outputs() {
    let lab = Lab::new();
    let file = lab.directory.path().join("a.flow.yml");
    fs::write(
        &file,
        r#"
schema_version: 2
datasources: {accounts: {dialect: sqlite}}
flow:
  name: partial
  inputs: [{name: private, default: reportCanary, sensitive: true}]
  steps:
    - kind: for_each
      id: batch
      as: n
      max_iterations: 2
      on_error: continue
      items: {literal: [1, 2]}
      steps:
        - kind: sql
          id: assert_two
          datasource: accounts
          dialect: sqlite
          sql: SELECT :n
          params: {n: {input: n}}
          assertions: [{actual: {kind: scalar}, predicate: eq, expected: {literal: 2}}]
        - {kind: iteration_outcome, id: outcome}
      exports: [{name: failed, collect: {step: outcome, name: has_failure}}]
  outputs:
    - {name: failures_by_item, value: {step: batch, output: failed}}
    - {name: private, value: {input: private}}
"#,
    )
    .unwrap();
    let invalid = lab.directory.path().join("z.flow.yaml");
    fs::write(
        &invalid,
        "schema_version: 2\nflow: {name: invalid, steps: [{id: x, kind: unknown}]}",
    )
    .unwrap();
    let bad = command("run", lab.directory.path())
        .arg("--datasources")
        .arg(&lab.config)
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(!lab.directory.path().join("accounts.db").exists());
    let ok = command("check", &file).output().unwrap();
    report(&ok, 0);
    let partial = command("run", &file)
        .arg("--datasources")
        .arg(&lab.config)
        .arg("-v")
        .output()
        .unwrap();
    let f = report(&partial, 1);
    assert_eq!(f["outcome"], "completed_with_errors");
    assert_eq!(f["failures"][0]["code"], "SqlAssertion");
    assert_eq!(f["steps"].as_array().unwrap().len(), 5);
    assert_eq!(
        f["outputs"],
        json!({"failures_by_item":[true,false],"private":"[REDACTED]"})
    );
    assert_eq!(f["redacted_outputs"], json!(["private"]));
    for bytes in [partial.stdout, partial.stderr] {
        assert!(!String::from_utf8_lossy(&bytes).contains("reportCanary"));
    }
}

#[test]
fn invalid_constant_json_stops_the_suite_before_sql_writes() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("audit.sqlite");
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute("CREATE TABLE audit (id INTEGER)", [])
        .unwrap();
    let config = directory.path().join("profiles.yaml");
    let policy = json!({"insert": true, "table_allowlist": ["audit"]});
    fs::write(
        &config,
        json!({"datasources": {"db": {
            "dialect": "sqlite", "path": db, "write_policy": policy
        }}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        directory.path().join("a.flow.yaml"),
        json!({
            "schema_version": 2,
            "datasources": {"db": {"dialect": "sqlite", "write_policy": policy}},
            "flow": {"name": "write", "steps": [{
                "kind": "sql", "id": "insert", "dialect": "sqlite", "datasource": "db",
                "mode": "write", "sql": "INSERT INTO audit VALUES (1)"
            }]}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        directory.path().join("z.flow.yaml"),
        json!({
            "schema_version": 2, "flow": {"name": "invalid", "steps": [{
                "kind": "http", "id": "send", "method": "POST", "url": "http://fixture.test",
                "body": {"kind": "json_template", "value": {"literal": "{private-body-canary"}}
            }]}
        })
        .to_string(),
    )
    .unwrap();

    for action in ["check", "run"] {
        let output = command(action, directory.path())
            .arg("--datasources")
            .arg(&config)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let suite: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(suite["success"], false);
        assert_eq!(suite["files"][1]["report"]["success"], false);
        assert!(suite["files"][1]["report"]["error"]
            .as_str()
            .unwrap()
            .contains("literal JSON template"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-body-canary"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-body-canary"));
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM audit", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn flow_report_preserves_session_secrets_after_filtering_inputs() {
    use postman_http::{
        request::{Request, RequestOptions},
        HttpError, HttpResponse, HttpTransport,
    };
    struct Reply;
    impl HttpTransport for Reply {
        async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
            Ok(HttpResponse::new(200, vec![], "{}".into()))
        }
    }
    let plan = postman_cli::compile_flow(
        r#"
schema_version: 2
flow:
  name: session-secret
  inputs: [{name: payload}]
  steps: [{id: get, kind: http, method: GET, url: 'http://fixture.test'}]
  outputs: [{name: result, value: {input: payload}}]
"#,
        &Default::default(),
    )
    .unwrap();
    let mut inputs = postman_flow::kernel::FlowInputs::new();
    inputs.insert(
        "payload".into(),
        postman_flow::kernel::FlowValue::from("session-private-canary").sensitive(),
    );
    inputs.insert(
        "other_file".into(),
        postman_flow::kernel::FlowValue::from("ignored-private-canary").sensitive(),
    );
    let report = postman_cli::run_flow_plan(Reply, plan, inputs, RequestOptions::default())
        .await
        .unwrap();
    assert!(report.success);
    assert_eq!(report.outputs["result"], "[REDACTED]");
    assert_eq!(report.redacted_outputs, ["result"]);
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("private-canary"));
}

#[test]
fn cli_report_projection_preserves_all_reference_outcomes_without_sockets() {
    use postman_flow::multi::{CompileOptions, DatasourceConfig, MultiSession};
    fn run(lab: &Lab, file: &str) -> Value {
        let source = fixture(file);
        let runtime = DatasourceConfig::load(std::slice::from_ref(&lab.config), &[])
            .unwrap()
            .runtime();
        let plan = postman_cli::prepare_flow(
            &fs::read_to_string(&source).unwrap(),
            &source,
            &CompileOptions {
                catalog: Some(runtime.catalog()),
                ..Default::default()
            },
        )
        .unwrap();
        let variables = [
            ("host", "http://local.test".into()),
            ("spot_host", "http://local.test".into()),
            ("bark_url", "http://local.test/bark".into()),
            ("run_at_ms", NOW.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let report = rt
            .block_on(postman_cli::run_compiled_flow(
                InProcess(&lab.service),
                plan,
                &variables,
                MultiSession {
                    sql: Some(runtime),
                    ..Default::default()
                },
                |_| {},
            ))
            .unwrap();
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["success"], value["outcome"] == "succeeded");
        assert!(!value.to_string().contains(TOKEN));
        value
    }
    api_db(run);
    monitor(run);
    mixed_batch(run);
    reconcile(run);
}

#[test]
fn binary_checks_mysql_offline_and_commits_explicit_sqlite_transactions() {
    let lab = Lab::new();
    let file = lab.directory.path().join("db.flow.yaml");
    fs::write(
        &file,
        r#"
schema_version: 2
datasources: {main: {dialect: mysql, sensitive: true}}
flow:
  name: static mysql
  steps: [{id: read, kind: sql, datasource: main, dialect: mysql, sql: SELECT 1}]
"#,
    )
    .unwrap();
    let check = command("check", &file)
        .arg("--datasource")
        .arg("main={dialect: mysql, sensitive: true, url_env: DB_TEST_URL}")
        .env("DB_TEST_URL", "mysql://user:dsnCanary@127.0.0.1:1/main")
        .output()
        .unwrap();
    report(&check, 0);
    for bytes in [check.stdout, check.stderr] {
        assert!(!String::from_utf8_lossy(&bytes).contains("dsnCanary"));
    }
    let db = lab.db("business");
    db.execute_batch("CREATE TABLE numbers(n TEXT)").unwrap();
    fs::write(&file,r#"
schema_version: 2
datasources:
  main: {dialect: sqlite, write_policy: {insert: true, table_allowlist: [numbers]}}
flow:
  name: commit
  inputs: [{name: n}]
  steps:
    - {id: begin, kind: sql_transaction, datasource: main, dialect: sqlite, transaction: tx, mode: write, action: begin}
    - id: write
      kind: sql
      datasource: main
      dialect: sqlite
      mode: write
      transaction: tx
      sql: INSERT INTO numbers(n) VALUES (:n)
      params: {n: {input: n}}
    - {id: commit, kind: sql_transaction, datasource: main, dialect: sqlite, transaction: tx, action: commit}
    - id: empty
      kind: sql
      datasource: main
      dialect: sqlite
      sql: SELECT n FROM numbers WHERE 1=0
      assertions: [{actual: {kind: rows}, predicate: eq, expected: {iteration_failures: true}}]
  outputs: [{name: n, value: {input: n}}]
"#).unwrap();
    let database = lab.directory.path().join("business.db");
    let profile = json!({"dialect":"sqlite","path":database,"write_policy":{"insert":true,"table_allowlist":["numbers"]}});
    let input = json!({"typed":{"sensitive":false,"value":{"type":"decimal","value":{"coefficient":"123450000000000000001","scale":18}}}});
    let output = command("run", &file)
        .arg("--datasource")
        .arg(format!("main={profile}"))
        .arg("--input")
        .arg(format!("n={input}"))
        .output()
        .unwrap();
    let result = report(&output, 0);
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(result["steps"][2]["kind"], "sql_transaction");
    let value = db
        .query_row("SELECT n FROM numbers", [], |r| r.get::<_, String>(0))
        .unwrap();
    assert_eq!(value, "123.450000000000000001");
    assert_eq!(
        result["outputs"]["n"],
        json!({"$flow":"decimal","value":value})
    );
}

#[test]
fn sqlite_code_example_preserves_leading_zeros() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("demo.sqlite");
    let source = fixture("sqlite_code");
    let profile = format!("demo={{dialect: sqlite, path: '{}'}}", database.display());

    let check = command("check", &source).output().unwrap();
    assert_eq!(report(&check, 0)["step_count"], 1);

    let default = command("run", &source)
        .arg("--datasource")
        .arg(&profile)
        .output()
        .unwrap();
    let first = report(&default, 0);
    assert_eq!(first["outcome"], "succeeded");
    assert_eq!(first["requests"], json!([]));
    assert_eq!(first["outputs"]["code"], "A17");

    let override_run = command("run", &source)
        .arg("--datasource")
        .arg(&profile)
        .arg("--input")
        .arg("code=00123")
        .output()
        .unwrap();
    let second = report(&override_run, 0);
    assert_eq!(second["outcome"], "succeeded");
    assert_eq!(second["requests"], json!([]));
    assert_eq!(second["outputs"]["code"], "00123");
}

#[test]
fn postgres_overrides_are_ordered_offline_and_preflight_before_http() {
    let lab = Lab::new();
    let pg = lab.directory.path().join("postgres.yml");
    let dsn = "postgresql://operator:pg%40canary@127.0.0.1:1/main?sslmode=require";
    let override_pg = "accounts={dialect: postgres, url_env: ACCOUNTS_DATABASE_URL}";
    let override_sqlite = "accounts={dialect: sqlite, path: unused.sqlite}";
    fs::write(
        &pg,
        format!("datasources: {{accounts: {{dialect: postgres, url: '{dsn}'}}}}"),
    )
    .unwrap();
    let flow = fixture("accounts");
    for (action, flags) in [("check", vec![]), ("run", vec!["--check"])] {
        let check = || {
            let mut cmd = command(action, &flow);
            cmd.args(&flags).env("ACCOUNTS_DATABASE_URL", dsn);
            cmd
        };
        report(&check().output().unwrap(), 0);
        report(
            &check()
                .arg("--datasources")
                .arg(&lab.config)
                .arg("--datasources")
                .arg(&pg)
                .output()
                .unwrap(),
            0,
        );
        let out = check()
            .args(["--datasource", override_sqlite, "--datasource", override_pg])
            .arg("--datasources")
            .arg(&pg)
            .arg("--datasources")
            .arg(&lab.config)
            .output()
            .unwrap();
        assert_eq!(report(&out, 0)["step_count"], 3);
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("canary"));
        }
        report(
            &check()
                .args(["--datasource", override_pg, "--datasource", override_sqlite])
                .output()
                .unwrap(),
            2,
        );
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    for flags in [
        vec![],vec!["--datasource",override_sqlite],vec!["--datasource",override_pg],
        vec!["--datasource","accounts={dialect: postgres, url: 'postgres://operator:private-canary@host/db?sslmode=bad'}"],
    ] {
        let out = command("run",&flow).args(flags).env_remove("ACCOUNTS_DATABASE_URL")
            .args(["--input",&format!("host=http://{}",listener.local_addr().unwrap()),"--timeout-ms","250"])
            .output().unwrap();
        assert_eq!(out.status.code(),Some(2));
        for bytes in [&out.stdout,&out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("canary"));
        }
        assert_eq!(listener.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
    }
}

#[path = "../../sql-flow/tests/support/postgres.rs"]
mod postgres;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_loopback_accounts_match_cli_and_mcp() {
    use postman_flow_mcp::{FlowMcpConfig, FlowMcpServer};
    let Some(admin) = postgres::fixture_connection().await else {
        return;
    };
    let admin = Arc::new(admin);
    let table = format!("sql_flow_accounts_{}", std::process::id());
    admin
        .batch_execute(&format!(
            "CREATE TABLE {table}(id BIGINT PRIMARY KEY, name TEXT, state TEXT)"
        ))
        .await
        .unwrap();
    let lab = Lab::new();
    let root = lab.directory.path().join("workspace");
    fs::create_dir(&root).unwrap();
    let file = root.join("accounts.flow.yaml");
    let source = fs::read_to_string(fixture("accounts"))
        .unwrap()
        .replace("FROM accounts WHERE", &format!("FROM {table} WHERE"));
    fs::write(&file, source).unwrap();
    fs::write(
        &lab.config,
        "datasources: {accounts: {dialect: postgres, url_env: SQL_FLOW_TEST_POSTGRES_URL}}",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let service = lab.service.clone();
    let db = admin.clone();
    let insert = format!("INSERT INTO {table} VALUES (1, $1, 'active')");
    let handle = tokio::runtime::Handle::current();
    let server = thread::spawn(move || {
        for expected in ["/accounts", "/verify", "/accounts", "/verify"] {
            serve(
                listener.accept().unwrap().0,
                |method, path, headers, body| {
                    assert_eq!((method, path), ("POST", expected));
                    if path == "/accounts" {
                        let request: Value = serde_json::from_slice(body).unwrap();
                        let name = request["name"].as_str().unwrap();
                        handle.block_on(db.execute(&insert, &[&name])).unwrap();
                        (201, json!({"id":1,"token":TOKEN}))
                    } else {
                        service.respond(method, path, headers, body)
                    }
                },
            );
        }
    });
    let out = command("run", &file)
        .arg("--datasources")
        .arg(&lab.config)
        .args(["--input", &format!("host={host}")])
        .env("RUST_LOG", "tokio_postgres=debug,sqlparser::parser=debug")
        .output()
        .unwrap();
    let cli = report(&out, 0);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("SELECT name"));
    assert_eq!(
        cli["outputs"],
        json!({"id":1,"customer":"Ada","state":"active","token":"[REDACTED]"})
    );
    admin
        .batch_execute(&format!("DELETE FROM {table}"))
        .await
        .unwrap();
    let mcp = FlowMcpServer::with_config(FlowMcpConfig {
        root,
        datasources: vec![lab.config.clone()],
        ..Default::default()
    })
    .unwrap();
    let transport = postman_request::RequestClient::try_new_stateless("postgres-test").unwrap();
    let args = serde_json::from_value(json!({"path":"accounts.flow.yaml","inputs":{"host":host}}))
        .unwrap();
    let result = mcp.run_with_transport(args, transport).await.unwrap();
    assert_eq!(result.outcome, "succeeded", "{:?}", result.diagnostics);
    assert!(!serde_json::to_string(&result).unwrap().contains(TOKEN));
    assert_eq!(json!(result.outputs), cli["outputs"]);
    assert_eq!(json!(result.redacted_outputs), cli["redacted_outputs"]);
    server.join().unwrap();
    admin
        .batch_execute(&format!("DROP TABLE {table}"))
        .await
        .unwrap();
}

#[test]
fn postgres_credentials_are_hidden_in_flow_outputs_and_verbose_http_logs() {
    let lab = Lab::new();
    let file = lab.directory.path().join("fetch.flow.yaml");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let plain = lab.directory.path().join("plain.http");
    fs::write(&plain, format!("GET {url}plain\n")).unwrap();
    fs::write(
        &file,
        json!({
            "schema_version":2,
            "flow":{"name":"fetch","steps":[{
                "id":"fetch","kind":"http","method":"GET","url":{"literal":url},
                "exports":[{"name":"id","path":"$.id"},{"name":"state","path":"$.state"}]
            }],"outputs":[
                {"name":"id","value":{"output":{"step":"fetch","name":"id"}}},
                {"name":"state","value":{"output":{"step":"fetch","name":"state"}}}
            ]}
        })
        .to_string(),
    )
    .unwrap();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            serve(listener.accept().unwrap().0, |_, path, _, _| {
                let id = if path == "/plain" {
                    "test\"passCanary"
                } else {
                    "test@passCanary"
                };
                (200, json!({"id":id, "state":"active"}))
            });
        }
    });
    let out = command("run", &file)
        .arg(plain)
        .args([
            "--verbose",
            "--datasource",
            "db={dialect: postgres, url_env: CLI_TEST_URL}",
            "--datasource",
            "quoted={dialect: postgres, url: 'postgres://reader:test%22passCanary@host.invalid/db'}",
        ])
        .env(
            "CLI_TEST_URL",
            "postgres://reader:test%40passCanary@host.invalid/db",
        )
        .output()
        .unwrap();
    let result = report(&out, 0);
    server.join().unwrap();
    assert_eq!(
        result["outputs"],
        json!({"id":"[REDACTED]", "state":"active"})
    );
    assert_eq!(result["redacted_outputs"], json!(["id"]));
    let log = String::from_utf8_lossy(&out.stderr);
    assert_eq!(log.matches("HTTP response received").count(), 2);
    assert!(!log.contains("passCanary"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("passCanary"));
}

#[test]
fn postgres_credentials_in_report_labels_are_masked_without_losing_outputs() {
    let lab = Lab::new();
    let run = |path: &Path| {
        let output = command("run", path)
            .args([
                "--datasource",
                "db={dialect: postgres, url_env: CLI_TEST_URL}",
            ])
            .env("CLI_TEST_URL", "postgres://reader:canary@host.invalid/db")
            .output()
            .unwrap();
        let report = report(&output, 0);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("canary"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
        report
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let plain = lab.directory.path().join("labels.http");
    fs::write(
        &plain,
        format!(
            "# @name fetch_canary\n# @assert jsonpath \"$.canary\" == 7\n\
             # @capture canary = jsonpath \"$.canary\"\nGET {url}\n"
        ),
    )
    .unwrap();
    let server = thread::spawn(move || {
        serve(listener.accept().unwrap().0, |_, _, _, _| {
            (200, json!({"canary":7}))
        });
    });
    let result = run(&plain);
    server.join().unwrap();
    assert_eq!(result["requests"][0]["name"], "[REDACTED]");
    assert_eq!(
        result["requests"][0]["assertions"][0]["expression"],
        "[REDACTED]"
    );
    assert_eq!(result["requests"][0]["captures"], json!(["[REDACTED]"]));
    assert_eq!(result["outputs"], json!({"[REDACTED]":7}));

    let file = lab.directory.path().join("labels.flow.yaml");
    fs::write(
        &file,
        json!({"schema_version":2, "flow":{"name":"labels",
            "steps":[{"id":"loop_canary","kind":"for_each","as":"item",
                "items":{"literal":[1]},"max_iterations":1,
                "steps":[{"id":"step_canary","kind":"iteration_outcome"}],
                "exports":[{"name":"count_canary","collect":{"step":"step_canary","output":"failure_count"}}]
            }],
            "outputs":[
                {"name":"canary","value":{"literal":"public"}},
                {"name":"other_canary","value":{"literal":"canary"}},
                {"name":"[REDACTED]","value":{"literal":"reserved"}},
                {"name":"ordinary","value":{"literal":"visible"}}
            ]
        }})
        .to_string(),
    )
    .unwrap();
    let result = run(&file);
    assert_eq!(result["steps"][0]["step_id"], "[REDACTED]");
    assert_eq!(result["steps"][0]["loop_path"][0]["step_id"], "[REDACTED]");
    assert_eq!(result["loops"][0]["captures"], json!(["[REDACTED]"]));
    assert_eq!(result["loops"][0]["total_executed"], 1);
    assert_eq!(
        result["outputs"],
        json!({
            "[REDACTED]":"reserved", "[REDACTED 2]":"public",
            "[REDACTED 3]":"[REDACTED]", "ordinary":"visible"
        })
    );
    assert_eq!(result["redacted_outputs"], json!(["[REDACTED 3]"]));
}

#[test]
fn postgres_credentials_in_public_flow_outputs_are_masked_without_connecting() {
    let lab = Lab::new();
    let file = lab.directory.path().join("echo.flow.yaml");
    let url = "postgres://reader:p%40ssCanary:tail@host.invalid/db";
    fs::write(
        &file,
        json!({
            "schema_version":2,
            "flow":{"name":"echo","steps":[{"id":"state","kind":"iteration_outcome"}],
            "outputs":[
                {"name":"plain","value":{"literal":"p@ssCanary:tail"}},
                {"name":"encoded","value":{"literal":"p%40ssCanary:tail"}},
                {"name":"normalized","value":{"literal":"p%40ssCanary%3Atail"}},
                {"name":"endpoint","value":{"literal":url}},
                {"name":"number","value":{"literal":314159}},
                {"name":"safe","value":{"literal":"public"}}
            ]}
        })
        .to_string(),
    )
    .unwrap();
    let out = command("run", &file)
        .args([
            "--datasource",
            "db={dialect: postgres, url_env: CLI_TEST_URL}",
            "--datasource",
            "other={dialect: postgres, url: 'postgresql://operator:314159@host.invalid/db'}",
        ])
        .env("CLI_TEST_URL", url)
        .env("RUST_LOG", "debug")
        .output()
        .unwrap();
    for bytes in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            !text.contains("Canary") && !text.contains("314159") && !text.contains("host.invalid")
        );
    }
    let r = report(&out, 0);
    assert_eq!(
        r["outputs"],
        json!({"plain":"[REDACTED]","encoded":"[REDACTED]","normalized":"[REDACTED]","number":"[REDACTED]","endpoint":"[REDACTED]","safe":"public"})
    );
}

#[test]
fn postgres_check_suppresses_debug_logs_of_sql_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("secret.flow.yaml");
    fs::write(
        &file,
        r#"
schema_version: 2
datasources: {db: {dialect: postgres}}
flow:
  name: read
  steps:
    - id: q
      kind: sql
      datasource: db
      dialect: postgres
      sql: SELECT 'sql-literal-canary'::text AS echo
"#,
    )
    .unwrap();
    let out = command("check", &file)
        .env("RUST_LOG", "debug,sqlparser::parser=trace")
        .output()
        .unwrap();
    report(&out, 0);
    for bytes in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("sql-literal-canary"));
    }
}

#[test]
fn invalid_trace_destinations_refuse_execution_before_sql_writes() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("audit.sqlite");
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute("CREATE TABLE audit (id INTEGER)", [])
        .unwrap();
    let source = directory.path().join("write.flow.yml");
    let policy = json!({"insert": true, "table_allowlist": ["audit"]});
    fs::write(
        &source,
        json!({
            "schema_version": 2,
            "datasources": {"db": {"dialect": "sqlite", "write_policy": policy}},
            "flow": {"name": "write", "steps": [{
                "kind": "sql", "id": "insert", "dialect": "sqlite", "datasource": "db",
                "mode": "write", "sql": "INSERT INTO audit VALUES (1)"
            }]}
        })
        .to_string(),
    )
    .unwrap();
    let dest = directory.path().join("trace.json");
    let run = |path: &Path| {
        command("run", &source)
            .arg("--datasource")
            .arg(format!(
                "db={}",
                json!({"dialect":"sqlite","path":db,"write_policy":policy})
            ))
            .arg("--trace-out")
            .arg(path)
            .output()
            .unwrap()
    };
    let count = || {
        connection
            .query_row("SELECT COUNT(*) FROM audit", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let reject = |path: &Path| {
        let output = run(path);
        assert_eq!(output.status.code(), Some(2), "{path:?}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("trace"));
        assert_eq!(count(), 0, "executed SQL for {path:?}");
    };
    reject(Path::new(""));
    reject(directory.path());
    reject(&dest.join(""));
    reject(&dest.join("."));
    #[cfg(unix)]
    {
        let missing = directory.path().join("missing");
        std::os::unix::fs::symlink(&missing, &dest).unwrap();
        reject(&dest);
        reject(&dest.join(""));
        assert_eq!(fs::read_link(&dest).unwrap(), missing);
        assert!(!missing.exists());
        fs::rename(&dest, directory.path().join("saved-link")).unwrap();
    }
    // The same command really writes when the path is available.
    report(&run(&dest), 0);
    assert_eq!(count(), 1);
}

#[test]
fn trace_publication_race_preserves_the_completed_suite_report() {
    let dir = tempfile::tempdir().unwrap();
    for id in ["first", "second"] {
        fs::write(
            dir.path().join(format!("{id}.flow.yml")),
            json!({
                "schema_version": 2,
                "datasources": {"db": {"dialect": "sqlite"}},
                "flow": {"name": id, "steps": [{
                    "kind": "sql", "id": id, "dialect": "sqlite", "datasource": "db",
                    "sql": "SELECT 1 AS result"
                }]}
            })
            .to_string(),
        )
        .unwrap();
    }
    for json in [true, false] {
        // SQLite creates the destination on first use, after trace preflight
        // but before publication. No scheduling or filesystem polling needed.
        let dest = dir.path().join(format!("race-{json}.sqlite"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-g"));
        cmd.arg("run")
            .arg(dir.path())
            .arg("--datasource")
            .arg(format!("db={}", json!({"dialect":"sqlite","path":dest})))
            .arg("--trace-out")
            .arg(&dest);
        if json {
            cmd.arg("--json");
        }
        let output = cmd.output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("cannot write trace"),
            "{output:?}"
        );
        assert!(dest.is_file());
        let stdout = String::from_utf8(output.stdout).unwrap();
        if json {
            let suite: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(suite["schema_version"], 1);
            assert_eq!(suite["success"], true);
            let files = suite["files"].as_array().unwrap();
            assert_eq!(files.len(), 2);
            assert!(files.iter().all(|f| f["report"]["outcome"] == "succeeded"));
        } else {
            assert!(stdout.contains("PASS first (sql)"), "{stdout}");
            assert!(stdout.contains("PASS second (sql)"), "{stdout}");
            assert!(stdout.contains("across 2 file(s)"), "{stdout}");
        }
    }
}

#[test]
fn sqlite_trace_file_contains_real_statement_assertion_and_transaction_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.db");
    rusqlite::Connection::open(&db).unwrap();
    let source = dir.path().join("sqlite.flow.yml");
    fs::write(
        &source,
        include_str!("../../postman-flow/tests/fixtures/inspection-sql.flow.yml"),
    )
    .unwrap();
    let trace = dir.path().join("trace.json");
    let output = command("run", &source)
        .arg("--datasource")
        .arg(format!("db={}", json!({"dialect":"sqlite", "path":db})))
        .arg("--trace-out")
        .arg(&trace)
        .output()
        .unwrap();
    let result = report(&output, 1);
    assert_eq!(result["failures"][0]["code"], "SqlAssertion");
    let trace: Value = serde_json::from_slice(&fs::read(trace).unwrap()).unwrap();
    let spans = &trace["spans"];
    for (index, action, outcome) in [(1, "begin", "began"), (3, "commit", "committed")] {
        let event = &spans[index]["events"][0];
        assert_eq!(event["name"], format!("flow.sql.transaction.{action}"));
        let attrs = event["attributes"].as_array().unwrap();
        assert!(attrs.contains(&json!({"flow.sql.transaction.requested":action})));
        assert!(attrs.contains(&json!({"flow.sql.transaction.outcome":outcome})));
    }
    let statement = &spans[4];
    let attrs = statement["attributes"].as_array().unwrap();
    for expected in [
        json!({"db.system.name":"sqlite"}),
        json!({"db.operation.name":"SELECT"}),
        json!({"flow.sql.row_count":1}),
    ] {
        assert!(attrs.contains(&expected), "{attrs:?}");
    }
    let assertions: Vec<_> = statement["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] == "flow.sql.assertion")
        .collect();
    assert_eq!(assertions.len(), 2);
    for (index, outcome) in ["passed", "failed"].iter().enumerate() {
        let attrs = assertions[index]["attributes"].as_array().unwrap();
        assert!(attrs.contains(&json!({"flow.assertion.index":index})));
        assert!(attrs.contains(&json!({"flow.assertion.outcome":outcome})));
    }
}
