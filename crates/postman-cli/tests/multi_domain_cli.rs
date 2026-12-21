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
fn serve(stream: TcpStream, service: &Service) {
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
    let (code, body) = service.respond(method, path, &headers, &body);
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
                    serve(s, &service);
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
async fn legacy_report_preserves_session_secrets_after_filtering_inputs() {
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
    let document = postman_flow::parse_flow_yaml(
        r#"
schema_version: 1
flow:
  name: session-secret
  inputs: [{name: payload}]
  steps:
    - id: get
      request: {kind: http, method: GET, url: {literal: 'http://fixture.test'}}
  outputs: [{name: result, value: {input: payload}}]
"#,
    )
    .unwrap();
    let plan =
        postman_flow::compile_flow(&document.flow, &document.apis, &Default::default()).unwrap();
    let mut inputs = postman_flow::FlowInputs::new();
    inputs.insert_sensitive("payload", "session-private-canary");
    inputs.insert_sensitive("other_file", "ignored-private-canary");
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
