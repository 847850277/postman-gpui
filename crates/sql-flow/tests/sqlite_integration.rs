mod support;
use common_flow::*;
use sql_flow::*;
use std::collections::BTreeMap;
use support::*;

struct Fixture {
    directory: tempfile::TempDir,
    runtime: SqlRuntime,
    profile: DatasourceProfile,
}
impl Fixture {
    fn new() -> Self {
        Self::with_policy(full_policy("items"))
    }
    fn with_policy(policy: WritePolicy) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("main.db");
        rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, amount INTEGER NOT NULL DEFAULT 0);").unwrap();
        let profile = DatasourceProfile::sqlite(path, policy);
        let runtime = SqlRuntime::new(BTreeMap::from([("main".into(), profile.clone())]));
        Self {
            directory,
            runtime,
            profile,
        }
    }
    fn connection(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.directory.path().join("main.db")).unwrap()
    }
    fn count(&self) -> i64 {
        self.connection()
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap()
    }
    fn insert(&self, id: i64) -> SqlStepDefinition {
        let mut d = write(
            "INSERT INTO items(id, name, amount) VALUES (:id, :name, :amount)",
            SqlDialect::Sqlite,
        );
        d.params = SqlParams::Named(BTreeMap::from([
            ("id".into(), SqlValueRef::literal(id)),
            (
                "name".into(),
                SqlValueRef::literal("bound ' ; DROP TABLE items; --"),
            ),
            ("amount".into(), SqlValueRef::literal(12_i64)),
        ]));
        d
    }
}

#[tokio::test]
async fn multi_datasource_parameterized_flow_and_structured_exports() {
    let fixture = Fixture::new();
    let second = fixture.directory.path().join("second.db");
    rusqlite::Connection::open(&second)
        .unwrap()
        .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, amount INTEGER);")
        .unwrap();
    let runtime = SqlRuntime::new(BTreeMap::from([
        ("main".into(), fixture.profile.clone()),
        (
            "analytics".into(),
            DatasourceProfile::sqlite(&second, full_policy("items")),
        ),
    ]));
    let mut other = fixture.insert(9);
    other.datasource = "analytics".into();
    let mut select = query("SELECT COUNT(*) AS n, MAX(amount) AS maximum, SUM(amount) AS total FROM items WHERE id >= :min OR id = @min", SqlDialect::Sqlite);
    select.params = SqlParams::Named(BTreeMap::from([(
        "min".into(),
        ValueReference::input("minimum").into(),
    )]));
    select.exports.insert(
        "counts".into(),
        SqlExport {
            projection: Projection::Column { column: "n".into() },
            sensitive: false,
        },
    );
    select.exports.insert(
        "sum".into(),
        SqlExport {
            projection: Projection::Cell {
                row: 0,
                column: "total".into(),
            },
            sensitive: false,
        },
    );
    select.assertions = vec![
        assert_eq_projection(Projection::RowCount, 1_i64),
        assert_eq_projection(Projection::Scalar, 2_i64),
        assert_eq_projection(
            Projection::Cell {
                row: 0,
                column: "total".into(),
            },
            24_i64,
        ),
    ];
    let mut read_other = query("SELECT name FROM items WHERE id = ?", SqlDialect::Sqlite);
    read_other.datasource = "analytics".into();
    read_other.params = SqlParams::Positional(vec![SqlValueRef::literal(9_i64)]);
    let mut f = flow(vec![
        sql("one", fixture.insert(1), &runtime),
        sql("two", fixture.insert(2), &runtime),
        sql("other", other, &runtime),
        sql("aggregate", select, &runtime),
        sql("read_other", read_other, &runtime),
    ]);
    f.inputs.push(FlowInputSpec::with_default("minimum", 1_i64));
    let (events, report) = run(&f, &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(exported(&events, "aggregate", "scalar"), 2_i64.into());
    assert_eq!(exported(&events, "aggregate", "sum"), 24_i64.into());
    assert_eq!(
        exported(&events, "aggregate", "counts").to_json(),
        serde_json::json!([2])
    );
    assert_eq!(
        exported(&events, "aggregate", "first_row").to_json(),
        serde_json::json!({"n":2,"maximum":12,"total":24})
    );
    assert_eq!(
        exported(&events, "aggregate", "rows").to_json(),
        serde_json::json!([{"n":2,"maximum":12,"total":24}])
    );
    assert_eq!(
        exported(&events, "read_other", "scalar"),
        FlowValue::from("bound ' ; DROP TABLE items; --")
    );
    assert_eq!(fixture.count(), 2);
}

#[tokio::test]
async fn idempotent_conflicts_affected_rows_and_scoped_update_delete() {
    let fixture = Fixture::new();
    let mut ignored = fixture.insert(1);
    ignored.sql = ignored.sql.replace("INSERT INTO", "INSERT OR IGNORE INTO");
    if let SqlParams::Named(params) = &mut ignored.params {
        params.insert("name".into(), SqlValueRef::literal("must not overwrite"));
    }
    ignored
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 0_i64));
    let mut conflict = fixture.insert(1);
    conflict.sql.push_str(" ON CONFLICT(id) DO NOTHING");
    if let SqlParams::Named(params) = &mut conflict.params {
        params.insert("name".into(), SqlValueRef::literal("must not overwrite"));
    }
    conflict
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 0_i64));
    let update = write(
        "UPDATE items SET amount = 99 WHERE id = 1",
        SqlDialect::Sqlite,
    );
    let delete = write("DELETE FROM items WHERE id = 999", SqlDialect::Sqlite);
    let (events, report) = run(
        &flow(vec![
            sql("insert", fixture.insert(1), &fixture.runtime),
            sql("ignore", ignored, &fixture.runtime),
            sql("conflict", conflict, &fixture.runtime),
            sql("update", update, &fixture.runtime),
            sql("delete", delete, &fixture.runtime),
        ]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    for (name, expected) in [
        ("insert", 1_i64),
        ("ignore", 0),
        ("conflict", 0),
        ("update", 1),
        ("delete", 0),
    ] {
        assert_eq!(
            exported(&events, name, "affected_rows"),
            FlowValue::from(expected)
        );
    }
    assert_eq!(fixture.count(), 1);
    assert_eq!(
        fixture
            .connection()
            .query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "bound ' ; DROP TABLE items; --"
    );
}

#[test]
fn compile_guardrails_return_structured_safe_diagnostics() {
    let fixture = Fixture::new();
    let check = |definition: SqlStepDefinition, expected: &str| {
        let sql_text = definition.sql.clone();
        let errors = SqlStep::new(definition, fixture.runtime.catalog())
            .compile(&DiagnosticLocation::root("step"))
            .err()
            .expect("must reject");
        assert_eq!(
            errors[0].code,
            DiagnosticCode::Domain(expected.into()),
            "{sql_text}"
        );
        assert!(errors[0].location.field.starts_with("step."));
        assert!(!errors[0].message.is_empty());
        assert!(errors[0].hint.is_some());
        assert!(!format!("{errors:?}").contains("top-secret"));
    };
    for text in [
        "INSERT INTO items VALUES (1, 'top-secret', 0)",
        "UPDATE items SET name = 'x'",
        "DELETE FROM items",
        "DROP TABLE items",
        "CREATE TABLE x (id INTEGER)",
        "ALTER TABLE items ADD COLUMN x TEXT",
    ] {
        check(query(text, SqlDialect::Sqlite), "SqlReadOnly");
    }
    for text in ["UPDATE items SET name = 'x'", "DELETE FROM items"] {
        check(write(text, SqlDialect::Sqlite), "SqlWhereRequired");
    }
    for text in [
        "DROP TABLE items",
        "CREATE TABLE x(id INTEGER)",
        "ALTER TABLE items ADD COLUMN x TEXT",
        "PRAGMA query_only = OFF",
        "ATTACH DATABASE 'top-secret' AS extra",
        "DETACH DATABASE extra",
        "BEGIN",
        "COMMIT",
    ] {
        check(write(text, SqlDialect::Sqlite), "SqlUnsafeSyntax");
    }
    check(
        write("INSERT INTO forbidden VALUES (1)", SqlDialect::Sqlite),
        "SqlTableDenied",
    );
    check(
        query("SELECT '{{top-secret}}'", SqlDialect::Sqlite),
        "SqlInterpolation",
    );
    check(
        query("SELECT 1; DROP TABLE items", SqlDialect::Sqlite),
        "SqlStatementCount",
    );
    check(
        query("SELECT :missing", SqlDialect::Sqlite),
        "SqlParameters",
    );
    let mut unknown = query("SELECT 1", SqlDialect::Sqlite);
    unknown.params = SqlParams::Named(BTreeMap::from([(
        "unknown".into(),
        SqlValueRef::literal("top-secret"),
    )]));
    check(unknown, "SqlParameters");
    let mut mismatch = query("SELECT ?, ?", SqlDialect::Sqlite);
    mismatch.params = SqlParams::Positional(vec![SqlValueRef::literal(1_i64)]);
    check(mismatch, "SqlParameters");
    let mut unknown = query("SELECT 1", SqlDialect::Sqlite);
    unknown.datasource = "unknown".into();
    check(unknown, "SqlDatasource");
    let mut mismatch = query("SELECT 1", SqlDialect::MySql);
    mismatch.datasource = "main".into();
    check(mismatch, "SqlDatasource");
    for text in [
        "SELECT load_extension('top-secret')",
        "SELECT * FROM pragma_table_info('items')",
        "SELECT custom_side_effect()",
    ] {
        check(query(text, SqlDialect::Sqlite), "SqlUnsafeSyntax");
    }
    let mut denied = fixture.insert(1);
    denied.write_policy = Some(WritePolicy::default());
    check(denied, "SqlWriteDenied");
    let mut upsert = fixture.insert(1);
    upsert
        .sql
        .push_str(" ON CONFLICT(id) DO UPDATE SET name = 'overwrite'");
    upsert.write_policy = Some(WritePolicy::insert_only(["items"]));
    check(upsert, "SqlWriteDenied");
}

#[tokio::test]
async fn runtime_policy_cannot_expand_compiled_permissions() {
    let fixture = Fixture::new();
    let f = flow(vec![sql("insert", fixture.insert(1), &fixture.runtime)]);
    let runtime = SqlRuntime::new(BTreeMap::from([(
        "main".into(),
        DatasourceProfile::sqlite(
            fixture.directory.path().join("main.db"),
            WritePolicy::default(),
        ),
    )]));
    let (_, report) = run(&f, &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "SqlWriteDenied");
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn mysql_runtime_allowlist_checks_the_case_of_the_compiled_target() {
    let compile_runtime = SqlRuntime::new(
        [(
            "main".into(),
            DatasourceProfile::mysql(
                SensitiveString::new("unused"),
                WritePolicy::insert_only(["App.Items"]),
            ),
        )]
        .into(),
    );
    let insert = sql(
        "insert",
        write("INSERT INTO App.Items VALUES (1)", SqlDialect::MySql),
        &compile_runtime,
    );
    for allowed in ["app.Items", "App.items"] {
        let profile = DatasourceProfile::mysql(
            SensitiveString::new("unused"),
            WritePolicy::insert_only([allowed]),
        );
        let runtime = SqlRuntime::new([("main".into(), profile.clone())].into());
        let (_, report) = run(&flow(vec![insert.clone()]), &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures[0].code, "SqlTableDenied");
        assert_eq!(profile.pool_snapshot().acquired, 0);
    }
}

#[tokio::test]
async fn dry_run_rolls_back_only_its_target_and_on_assertion_failure() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut dry = fixture.insert(1);
    dry.dry_run = true;
    dry.assertions
        .push(assert_eq_projection(Projection::AffectedRows, 1_i64));
    let (events, report) = run(
        &flow(vec![
            sql("dry", dry.clone(), &runtime),
            sql("ordinary", fixture.insert(2), &runtime),
        ]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(exported(&events, "dry", "affected_rows"), 1_i64.into());
    assert_eq!(fixture.count(), 1);
    dry.assertions
        .push(assert_eq_projection(Projection::AffectedRows, 99_i64));
    let (_, report) = run(&flow(vec![sql("bad_assertion", dry, &runtime)]), &runtime).await;
    assert_eq!(report.failures[0].code, "SqlAssertion");
    assert_eq!(fixture.count(), 1);
    assert_eq!(fixture.profile.pool_snapshot().active, 0);
    let rollbacks: Vec<_> = recording
        .take()
        .into_iter()
        .filter_map(|record| match record {
            SqlObservation::Transaction {
                scope: TransactionScope::Statement,
                outcome: TransactionOutcome::RolledBack,
                dry_run: true,
                prior_failure,
                ..
            } => Some(prior_failure),
            _ => None,
        })
        .collect();
    assert_eq!(rollbacks, [false, true]);
}

fn transaction_flow(
    fixture: &Fixture,
    end: Option<TransactionAction>,
    dry_run: bool,
) -> FlowDefinition {
    let mut steps = vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            dry_run,
            SqlDialect::Sqlite,
            &fixture.runtime,
        ),
        sql("one", enlisted(fixture.insert(1)), &fixture.runtime),
        sql("two", enlisted(fixture.insert(2)), &fixture.runtime),
    ];
    if let Some(action) = end {
        steps.push(tx(
            "end",
            action,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            &fixture.runtime,
        ));
    }
    flow(steps)
}
#[tokio::test]
async fn explicit_commit_rollback_dry_run_and_unclosed_transaction() {
    for (end, dry, expected, outcome) in [
        (
            Some(TransactionAction::Commit),
            false,
            2,
            RunOutcome::Succeeded,
        ),
        (
            Some(TransactionAction::Rollback),
            false,
            0,
            RunOutcome::Succeeded,
        ),
        (
            Some(TransactionAction::Commit),
            true,
            0,
            RunOutcome::Succeeded,
        ),
        (None, false, 0, RunOutcome::Failed),
    ] {
        let fixture = Fixture::new();
        let (_, report) = run(&transaction_flow(&fixture, end, dry), &fixture.runtime).await;
        assert_eq!(report.outcome, outcome);
        assert_eq!(fixture.count(), expected);
        let stats = fixture.profile.pool_snapshot();
        assert_eq!(stats.clean_returns, 1);
        assert_eq!(stats.discarded, 0);
        assert_eq!(stats.active, 0);
    }
}
#[tokio::test]
async fn step_failure_and_cancel_roll_back_and_return_clean_leases() {
    let fixture = Fixture::new();
    let mut f = transaction_flow(&fixture, None, false);
    f.steps.push(sql(
        "duplicate",
        enlisted(fixture.insert(1)),
        &fixture.runtime,
    ));
    let (_, report) = run(&f, &fixture.runtime).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(fixture.count(), 0);
    assert_eq!(fixture.profile.pool_snapshot().clean_returns, 1);
    let fixture = Fixture::new();
    let mut f = transaction_flow(&fixture, None, false);
    f.steps.push(pending());
    let mut stream = stream(&f, &fixture.runtime);
    reach_pending(&mut stream).await;
    let report = stream.cancel().await;
    assert_eq!(report.outcome, RunOutcome::Cancelled);
    assert_eq!(fixture.count(), 0);
    assert_eq!(fixture.profile.pool_snapshot().clean_returns, 1);
    assert_eq!(fixture.profile.pool_snapshot().discarded, 0);
}
#[tokio::test]
async fn direct_stream_drop_synchronously_discards_and_rolls_back() {
    let fixture = Fixture::new();
    let mut f = transaction_flow(&fixture, None, false);
    f.steps.push(pending());
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut stream = stream(&f, &runtime);
    reach_pending(&mut stream).await;
    assert_eq!(fixture.profile.pool_snapshot().active, 1);
    // Drop outside Tokio to prove cleanup does not rely on an executor.
    std::thread::spawn(move || drop(stream)).join().unwrap();
    assert!(!recording.take().iter().any(|record| matches!(
        record,
        SqlObservation::Transaction {
            outcome: TransactionOutcome::RolledBack | TransactionOutcome::Committed,
            ..
        }
    )));
    assert_eq!(fixture.count(), 0);
    let stats = fixture.profile.pool_snapshot();
    assert_eq!(stats.discarded, 1);
    assert_eq!(stats.clean_returns, 0);
    assert_eq!(stats.active, 0);
    assert_eq!(stats.idle, 0);
    let (_, report) = run(
        &flow(vec![sql("fresh", fixture.insert(3), &fixture.runtime)]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(fixture.count(), 1);
}
#[tokio::test]
async fn nested_transactions_implicit_enlistment_and_mode_mismatch_are_rejected() {
    for bad in [0, 1, 2] {
        let fixture = Fixture::new();
        let mut f = flow(vec![tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::Sqlite,
            &fixture.runtime,
        )]);
        f.steps.push(match bad {
            0 => tx(
                "nested",
                TransactionAction::Begin,
                ExecutionMode::Write,
                false,
                SqlDialect::Sqlite,
                &fixture.runtime,
            ),
            1 => sql("implicit", fixture.insert(1), &fixture.runtime),
            _ => sql(
                "mode",
                enlisted(query("SELECT 1", SqlDialect::Sqlite)),
                &fixture.runtime,
            ),
        });
        let (_, report) = run(&f, &fixture.runtime).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(fixture.count(), 0);
    }
}

#[tokio::test]
async fn lossless_sqlite_values_and_explicit_type_hints() {
    let fixture = Fixture::new();
    fixture.connection().execute_batch("CREATE TABLE typed (n, b BOOLEAN, i INTEGER, huge TEXT, d TEXT, ts TEXT, s TEXT, bytes BLOB, real REAL);").unwrap();
    let runtime = SqlRuntime::new(BTreeMap::from([(
        "main".into(),
        DatasourceProfile::sqlite(
            fixture.directory.path().join("main.db"),
            full_policy("typed"),
        ),
    )]));
    let instant =
        chrono::DateTime::parse_from_rfc3339("2025-06-10T12:13:14.123456789+08:00").unwrap();
    let values = vec![
        FlowValue::null(),
        true.into(),
        (i64::MAX - 1).into(),
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "12345678901234567890.12340000"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::new(FlowValueKind::Timestamp {
            value: instant,
            timezone: None,
        }),
        "hello 中文".into(),
        FlowValue::new(FlowValueKind::Bytes(vec![0, 255, 128])),
    ];
    let mut insert = write(
        "INSERT INTO typed(n,b,i,huge,d,ts,s,bytes,real) VALUES (?,?,?,?,?,?,?,?,1.25)",
        SqlDialect::Sqlite,
    );
    insert.params =
        SqlParams::Positional(values.iter().cloned().map(SqlValueRef::literal).collect());
    let mut read = query(
        "SELECT n,b,i,huge,d,ts,s,bytes,real FROM typed",
        SqlDialect::Sqlite,
    );
    read.column_types = BTreeMap::from([
        ("huge".into(), ColumnType::Int),
        ("d".into(), ColumnType::Decimal),
        ("ts".into(), ColumnType::Timestamp),
    ]);
    let (events, report) = run(
        &flow(vec![
            sql("insert", insert, &runtime),
            sql("read", read, &runtime),
        ]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    let output = exported(&events, "read", "first_row");
    let FlowValueKind::Object(row) = output.value() else {
        panic!("object expected")
    };
    for (name, expected) in ["n", "b", "i", "huge", "d", "ts", "s", "bytes"]
        .into_iter()
        .zip(values)
    {
        assert_eq!(row[name], expected);
    }
    assert_eq!(row["d"].to_json()["value"], "12345678901234567890.12340000");
    assert!(matches!(row["real"].value(), FlowValueKind::Decimal(_)));
}

#[tokio::test]
async fn sensitivity_and_credential_redaction_in_contracts_errors_and_events() {
    let fixture = Fixture::new();
    let secret = "mysql://user:top-secret@host/db?token=private";
    let profile = DatasourceProfile::mysql(SensitiveString::new(secret), WritePolicy::default());
    assert!(!format!("{profile:?} {profile}").contains("top-secret"));
    let mut query = query("SELECT :value AS value", SqlDialect::Sqlite);
    query.params = SqlParams::Named(BTreeMap::from([(
        "value".into(),
        ValueReference::input("credential").into(),
    )]));
    let mut f = flow(vec![sql("secret", query, &fixture.runtime), log_secret()]);
    f.inputs
        .push(FlowInputSpec::with_default("credential", secret).sensitive());
    f.outputs.push(FlowOutputSpec {
        name: "result".into(),
        value: ValueReference::step_output("secret", "scalar"),
    });
    let (events, report) = run(&f, &fixture.runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(report.outputs["result"].is_sensitive());
    assert!(events
        .iter()
        .any(|event| matches!(event, FlowEvent::Log { value, .. } if value.is_sensitive())));
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("top-secret"));
    assert!(!format!("{events:?} {report:?}").contains("top-secret"));
    assert_eq!(
        report.outputs["result"].to_json(),
        serde_json::json!(secret)
    );
    let runtime = SqlRuntime::new(BTreeMap::from([(
        "main".into(),
        DatasourceProfile::mysql(
            SensitiveString::new("mysql://user:top-secret@host/db?invalid=private"),
            WritePolicy::default(),
        ),
    )]));
    let (_, report) = run(
        &flow(vec![sql(
            "bad",
            support::query("SELECT 1", SqlDialect::MySql),
            &runtime,
        )]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert!(!format!("{report:?}").contains("top-secret"));
}

#[tokio::test]
async fn a_typed_mysql_credential_redacts_a_later_binding_error_before_io() {
    let profile = DatasourceProfile::mysql(
        SensitiveString::new("mysql://user:314159@host/db"),
        WritePolicy::default(),
    );
    let runtime = SqlRuntime::new([("main".into(), profile.clone())].into());
    let mut d = query("SELECT ?, ?", SqlDialect::MySql);
    d.params = SqlParams::Positional(vec![
        SqlValueRef::literal(314159_i64),
        SqlValueRef::Calc(CalcRef {
            calc: "1 / 0".into(),
        }),
    ]);
    let (_, report) = run(&flow(vec![sql("read", d, &runtime)]), &runtime).await;
    assert_eq!(report.failures[0].code, "UnavailableInput");
    assert_eq!(report.failures[0].message, "[REDACTED]");
    assert_eq!(profile.pool_snapshot().acquired, 0);
}

#[test]
fn yaml_model_schema_and_common_flow_expression_contract() {
    let fixture = Fixture::new();
    let d: SqlStepDefinition = yaml_serde::from_str(
        r#"
datasource: main
dialect: sqlite
sql: SELECT :n AS amount
params:
  n: {calc: "balance * 2"}
exports:
  amount: {projection: {kind: scalar}, sensitive: true}
assertions:
  - actual: {kind: row_count}
    predicate: eq
    expected: {input: expected_count}
"#,
    )
    .unwrap();
    let contract = SqlStep::new(d, fixture.runtime.catalog())
        .compile(&DiagnosticLocation::root("sql"))
        .unwrap();
    assert_eq!(contract.reads.len(), 2);
    assert!(contract.writes["amount"].sensitive);
    assert_eq!(contract.writes.len(), 6);
    let schema = sql_step_schema_json();
    assert_eq!(schema["properties"]["mode"]["default"], "read_only");
    assert!(yaml_serde::from_str::<SqlStepDefinition>(
        "datasource: main\ndialect: sqlite\nsql: SELECT 1\npassword: secret"
    )
    .is_err());
    // The common compiler sees every SQL read, including assertion expectations.
    let d = SqlStepDefinition::new("main", SqlDialect::Sqlite, "SELECT :x");
    let mut step = d;
    step.params = SqlParams::Named(BTreeMap::from([(
        "x".into(),
        ValueReference::input("missing").into(),
    )]));
    let errors = compile_flow(
        &flow(vec![sql("bad", step, &fixture.runtime)]),
        &CompileEnvironment::default(),
    )
    .err()
    .unwrap();
    assert!(errors
        .iter()
        .any(|e| e.code == DiagnosticCode::UnknownInput));
}

#[tokio::test]
async fn empty_rows_and_scalar_follow_sql_column_order() {
    let fixture = Fixture::new();
    let (events, report) = run(
        &flow(vec![
            sql(
                "empty",
                query("SELECT name FROM items", SqlDialect::Sqlite),
                &fixture.runtime,
            ),
            sql(
                "order",
                query("SELECT 7 AS z, 9 AS a", SqlDialect::Sqlite),
                &fixture.runtime,
            ),
        ]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(
        exported(&events, "empty", "rows").to_json(),
        serde_json::json!([])
    );
    assert_eq!(exported(&events, "empty", "first_row"), FlowValue::null());
    assert_eq!(exported(&events, "empty", "scalar"), FlowValue::null());
    assert_eq!(exported(&events, "order", "scalar"), 7_i64.into());
}

#[tokio::test]
async fn captured_failure_cannot_commit_a_partial_transaction() {
    let fixture = Fixture::new();
    let body = vec![
        sql("one", enlisted(fixture.insert(1)), &fixture.runtime),
        sql("duplicate", enlisted(fixture.insert(1)), &fixture.runtime),
        tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            &fixture.runtime,
        ),
    ];
    let f = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::Sqlite,
            &fixture.runtime,
        ),
        StepDefinition::new(
            "loop",
            StepAction::ForEach(ForEachDefinition {
                items: ValueReference::array([ValueReference::literal(1_i64)]),
                item_name: "item".into(),
                index_name: None,
                max_iterations: 1,
                on_error: LoopErrorPolicy::Continue,
                steps: body,
                collect: vec![],
            }),
        ),
    ]);
    let (_, report) = run(&f, &fixture.runtime).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert!(report
        .failures
        .iter()
        .any(|f| f.code == "SqlTransactionFailed"));
    assert_eq!(fixture.count(), 0);
    assert_eq!(fixture.profile.pool_snapshot().clean_returns, 1);
}

async fn assert_loop_failure_rolls_back(fixture: &Fixture, failing: StepDefinition, code: &str) {
    let runtime = &fixture.runtime;
    let iteration =
        |n: i64| ConditionExpr::Eq(ValueReference::input("item"), ValueReference::literal(n));
    let f = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::Sqlite,
            runtime,
        ),
        sql("one", enlisted(fixture.insert(1)), runtime),
        StepDefinition::new(
            "loop",
            StepAction::ForEach(ForEachDefinition {
                items: ValueReference::array([
                    ValueReference::literal(0_i64),
                    ValueReference::literal(1_i64),
                ]),
                item_name: "item".into(),
                index_name: None,
                max_iterations: 2,
                on_error: LoopErrorPolicy::Continue,
                steps: vec![
                    failing.when(iteration(0)),
                    sql("two", enlisted(fixture.insert(2)), runtime).when(iteration(1)),
                ],
                collect: vec![],
            }),
        ),
        tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            runtime,
        ),
    ]);
    let (events, report) = run(&f, runtime).await;
    assert_eq!(exported(&events, "one", "affected_rows"), 1_i64.into());
    let failures = report
        .failures
        .iter()
        .map(|failure| {
            (
                failure.failed_step.as_str(),
                failure.iteration.first().map(|i| i.index),
                failure.code.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        failures,
        [
            ("fault", Some(0), code),
            ("two", Some(1), "SqlTransaction"),
            ("commit", None, "SqlTransactionFailed"),
        ]
    );
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(fixture.count(), 0);
    assert_eq!(
        fixture.profile.pool_snapshot(),
        PoolSnapshot {
            acquired: 1,
            clean_returns: 1,
            idle: 1,
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn constraint_assertion_and_projection_failures_survive_loop_iterations() {
    let fixture = Fixture::new();
    let duplicate = sql("fault", enlisted(fixture.insert(1)), &fixture.runtime);
    assert_loop_failure_rolls_back(&fixture, duplicate, "SqlDriver").await;

    let fixture = Fixture::new();
    let mut d = enlisted(fixture.insert(3));
    d.assertions
        .push(assert_eq_projection(Projection::AffectedRows, 0_i64));
    let assertion = sql("fault", d, &fixture.runtime);
    assert_loop_failure_rolls_back(&fixture, assertion, "SqlAssertion").await;

    let fixture = Fixture::new();
    let mut d = enlisted(write("SELECT 1 AS id", SqlDialect::Sqlite));
    d.exports.insert(
        "value".into(),
        SqlExport {
            projection: Projection::Column {
                column: "absent".into(),
            },
            sensitive: false,
        },
    );
    let projection = sql("fault", d, &fixture.runtime);
    assert_loop_failure_rolls_back(&fixture, projection, "SqlProjection").await;
}

#[tokio::test]
async fn parameter_and_assertion_read_failures_survive_loop_iterations() {
    let unavailable = SqlValueRef::Calc(CalcRef {
        calc: "1 / 0".into(),
    });
    for assertion in [false, true] {
        let fixture = Fixture::new();
        let mut d = enlisted(write("SELECT ?", SqlDialect::Sqlite));
        if assertion {
            d.params = SqlParams::Positional(vec![SqlValueRef::literal(1_i64)]);
            d.assertions.push(SqlAssertion {
                actual: Projection::Scalar,
                predicate: Predicate::Eq,
                expected: unavailable.clone(),
            });
        } else {
            d.params = SqlParams::Positional(vec![unavailable.clone()]);
        }
        let failing = sql("fault", d, &fixture.runtime);
        assert_loop_failure_rolls_back(&fixture, failing, "UnavailableInput").await;
    }
}

#[tokio::test]
async fn enlistment_and_runtime_policy_failures_survive_loop_iterations() {
    let fixture = Fixture::new();
    let implicit = sql("fault", fixture.insert(3), &fixture.runtime);
    assert_loop_failure_rolls_back(&fixture, implicit, "SqlTransaction").await;

    let fixture = Fixture::new();
    let mode = sql(
        "fault",
        enlisted(query("SELECT 1", SqlDialect::Sqlite)),
        &fixture.runtime,
    );
    assert_loop_failure_rolls_back(&fixture, mode, "SqlTransaction").await;

    for (statement, code) in [
        ("UPDATE items SET amount = 0 WHERE id = 1", "SqlWriteDenied"),
        ("INSERT INTO other_items VALUES (3)", "SqlTableDenied"),
    ] {
        let fixture = Fixture::with_policy(WritePolicy::insert_only(["items"]));
        let mut catalog = (*fixture.runtime.catalog()).clone();
        let policy = &mut catalog.profiles.get_mut("main").unwrap().write_policy;
        policy.update = true;
        policy.table_allowlist.insert("other_items".into());
        let step = SqlStep::new(
            enlisted(write(statement, SqlDialect::Sqlite)),
            std::sync::Arc::new(catalog),
        );
        let denied = StepDefinition::new("fault", StepAction::Domain(std::sync::Arc::new(step)));
        assert_loop_failure_rolls_back(&fixture, denied, code).await;
    }
}

#[tokio::test]
async fn sql_steps_and_boundaries_remember_prior_kernel_failures_for_other_open_scopes() {
    for boundary in [false, true] {
        let fixture = Fixture::new();
        let runtime = SqlRuntime::new(
            [
                ("main".into(), fixture.profile.clone()),
                (
                    "other".into(),
                    DatasourceProfile::sqlite(
                        fixture.directory.path().join("other.db"),
                        WritePolicy::default(),
                    ),
                ),
            ]
            .into(),
        );
        let mut other_read = query("SELECT 1", SqlDialect::Sqlite);
        other_read.datasource = "other".into();
        let other_boundary = |id, action| {
            let d = TransactionStepDefinition {
                datasource: "other".into(),
                dialect: SqlDialect::Sqlite,
                transaction: "other_scope".into(),
                action,
                mode: ExecutionMode::ReadOnly,
                isolation: IsolationLevel::Serializable,
                dry_run: false,
            };
            StepDefinition::new(
                id,
                StepAction::Domain(std::sync::Arc::new(TransactionStep::new(
                    d,
                    runtime.catalog(),
                ))),
            )
        };
        let observer = if boundary {
            other_boundary("observer", TransactionAction::Begin)
        } else {
            sql("observer", other_read.clone(), &runtime)
        };
        // This error happens in the kernel, before the executor for this step is called.
        let invalid = ValueReference::Calc(
            common_flow::calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap(),
        );
        let failing = sql("condition", other_read, &runtime)
            .when(ConditionExpr::Eq(invalid, ValueReference::literal(0_i64)));
        let mut f = flow(vec![
            tx(
                "begin",
                TransactionAction::Begin,
                ExecutionMode::Write,
                false,
                SqlDialect::Sqlite,
                &runtime,
            ),
            sql("one", enlisted(fixture.insert(1)), &runtime),
            StepDefinition::new(
                "loop",
                StepAction::ForEach(ForEachDefinition {
                    items: ValueReference::array([ValueReference::literal(0_i64)]),
                    item_name: "item".into(),
                    index_name: None,
                    max_iterations: 1,
                    on_error: LoopErrorPolicy::Continue,
                    steps: vec![failing, observer],
                    collect: vec![],
                }),
            ),
        ]);
        if boundary {
            f.steps
                .push(other_boundary("close_other", TransactionAction::Rollback));
        }
        f.steps.push(tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            &runtime,
        ));
        let (_, report) = run(&f, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(
            report
                .failures
                .iter()
                .map(|f| f.code.as_str())
                .collect::<Vec<_>>(),
            ["ConditionFailed", "SqlTransactionFailed"]
        );
        assert_eq!(fixture.count(), 0);
    }
}

#[test]
fn mysql_dialect_guardrails_are_checked_without_a_server() {
    let catalog = std::sync::Arc::new(SqlCompileCatalog {
        profiles: BTreeMap::from([(
            "main".into(),
            DatasourceProfileSpec {
                dialect: SqlDialect::MySql,
                write_policy: full_policy("items"),
                sensitive: false,
            },
        )]),
    });
    for text in [
        "INSERT IGNORE INTO items(id) VALUES (1)",
        "INSERT INTO items(id) VALUES (1) ON DUPLICATE KEY UPDATE id = id",
        "SELECT COUNT(*) FROM items",
    ] {
        assert!(
            SqlStep::new(write(text, SqlDialect::MySql), catalog.clone())
                .compile(&DiagnosticLocation::root("test"))
                .is_ok(),
            "{text}"
        );
    }
    for text in [
        "SET autocommit=0",
        "DROP TABLE items",
        "TRUNCATE TABLE items",
        "GRANT ALL ON items TO somebody",
        "REVOKE ALL ON items FROM somebody",
        "LOAD DATA INFILE '/tmp/private' INTO TABLE items",
        "SELECT * FROM items FOR UPDATE",
        "SELECT 1 INTO OUTFILE '/tmp/private'",
        "SELECT GET_LOCK('x', 1)",
        "SELECT LOAD_FILE('/tmp/private')",
        "SELECT 1 /*!50000 INTO OUTFILE '/tmp/private' */",
    ] {
        assert!(
            SqlStep::new(write(text, SqlDialect::MySql), catalog.clone())
                .compile(&DiagnosticLocation::root("test"))
                .is_err(),
            "{text}"
        );
    }
}

#[tokio::test]
async fn transaction_dry_run_does_not_undo_a_second_datasource() {
    let fixture = Fixture::new();
    let other_path = fixture.directory.path().join("other.db");
    rusqlite::Connection::open(&other_path)
        .unwrap()
        .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, amount INTEGER)")
        .unwrap();
    let runtime = SqlRuntime::new(BTreeMap::from([
        ("main".into(), fixture.profile.clone()),
        (
            "other".into(),
            DatasourceProfile::sqlite(&other_path, full_policy("items")),
        ),
    ]));
    let mut other = fixture.insert(2);
    other.datasource = "other".into();
    let f = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            true,
            SqlDialect::Sqlite,
            &runtime,
        ),
        sql("local", enlisted(fixture.insert(1)), &runtime),
        sql("other", other, &runtime),
        tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            &runtime,
        ),
    ]);
    assert_eq!(run(&f, &runtime).await.1.outcome, RunOutcome::Succeeded);
    assert_eq!(fixture.count(), 0);
    assert_eq!(
        rusqlite::Connection::open(&other_path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM items", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn explicit_assertion_failure_rolls_back_all_steps_and_sensitive_profiles_taint_outputs() {
    let fixture = Fixture::new();
    let mut failing = enlisted(fixture.insert(3));
    failing
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 99_i64));
    let mut f = transaction_flow(&fixture, None, false);
    f.steps
        .push(sql("assertion_failure", failing, &fixture.runtime));
    let (_, report) = run(&f, &fixture.runtime).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "SqlAssertion");
    assert_eq!(fixture.count(), 0);
    let runtime = SqlRuntime::new(BTreeMap::from([(
        "main".into(),
        fixture.profile.clone().sensitive(),
    )]));
    let d = query("SELECT 'database-private' AS value", SqlDialect::Sqlite);
    let contract = SqlStep::new(d.clone(), runtime.catalog())
        .compile(&DiagnosticLocation::root("step"))
        .unwrap();
    assert!(contract.writes.values().all(|output| output.sensitive));
    let (events, report) = run(&flow(vec![sql("private", d, &runtime)]), &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(exported(&events, "private", "scalar").is_sensitive());
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("database-private"));
}

#[test]
fn table_allowlist_is_exact_case_normalized_and_schema_qualified() {
    let fixture = Fixture::new();
    let check = |table: &str, allow: &str| {
        let mut catalog = (*fixture.runtime.catalog()).clone();
        catalog.profiles.get_mut("main").unwrap().write_policy = WritePolicy::insert_only([allow]);
        SqlStep::new(
            write(
                &format!("INSERT INTO {table}(id) VALUES (1)"),
                SqlDialect::Sqlite,
            ),
            std::sync::Arc::new(catalog),
        )
        .compile(&DiagnosticLocation::root("test"))
        .is_ok()
    };
    assert!(check("items", "ITEMS"));
    assert!(check("\"items\"", "items"));
    assert!(check("main.items", "main.items"));
    assert!(!check("main.items", "items"));
    assert!(!check("items_backup", "items"));
    assert!(!check("items", "*"));
    assert!(!check("\"main.items\"", "main.items"));
}

#[tokio::test]
async fn named_markers_execute_in_occurrence_order_and_decimal_affinity_loss_is_rejected() {
    let fixture = Fixture::new();
    let mut d = query(
        "SELECT :b AS z, @a AS a, $b AS repeated, ':ignored' AS literal",
        SqlDialect::Sqlite,
    );
    d.params = SqlParams::Named(BTreeMap::from([
        ("a".into(), SqlValueRef::literal(3_i64)),
        ("b".into(), SqlValueRef::literal(8_i64)),
    ]));
    let (events, report) = run(
        &flow(vec![sql("order", d, &fixture.runtime)]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(
        exported(&events, "order", "first_row").to_json(),
        serde_json::json!({"z":8,"a":3,"repeated":8,"literal":":ignored"})
    );
    fixture.connection().execute_batch("CREATE TABLE lossy(amount NUMERIC); INSERT INTO lossy VALUES ('12345678901234567890.12345678');").unwrap();
    let (_, report) = run(
        &flow(vec![sql(
            "lossy",
            query("SELECT amount FROM lossy", SqlDialect::Sqlite),
            &fixture.runtime,
        )]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "SqlType");
}

fn continue_once(steps: Vec<StepDefinition>) -> StepDefinition {
    StepDefinition::new(
        "batch",
        StepAction::ForEach(ForEachDefinition {
            items: ValueReference::array([ValueReference::literal(1_i64)]),
            item_name: "item".into(),
            index_name: None,
            max_iterations: 1,
            on_error: LoopErrorPolicy::Continue,
            steps,
            collect: vec![],
        }),
    )
}

#[tokio::test]
async fn a_kernel_failure_at_the_end_of_a_loop_prevents_an_outer_commit() {
    let fixture = Fixture::new();
    let mut plan = transaction_flow(&fixture, None, false);
    let invalid = ValueReference::Calc(
        common_flow::calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap(),
    );
    let guarded = sql("guarded", enlisted(fixture.insert(3)), &fixture.runtime)
        .when(ConditionExpr::Eq(invalid, ValueReference::literal(0_i64)));
    plan.steps.push(continue_once(vec![guarded]));
    plan.steps.push(tx(
        "commit",
        TransactionAction::Commit,
        ExecutionMode::ReadOnly,
        false,
        SqlDialect::Sqlite,
        &fixture.runtime,
    ));

    let (_, report) = run(&plan, &fixture.runtime).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(
        report
            .failures
            .iter()
            .map(|f| f.code.as_str())
            .collect::<Vec<_>>(),
        ["ConditionFailed", "SqlTransactionFailed"]
    );
    assert_eq!(fixture.count(), 0);
}

#[tokio::test]
async fn a_handled_failure_before_begin_does_not_poison_a_new_transaction() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let mut earlier = query("SELECT 1", SqlDialect::Sqlite);
    earlier
        .assertions
        .push(assert_eq_projection(Projection::Scalar, 2_i64));
    let plan = flow(vec![continue_once(vec![
        sql("earlier", earlier, runtime),
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::Sqlite,
            runtime,
        ),
        sql("insert", enlisted(fixture.insert(1)), runtime),
        tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::Sqlite,
            runtime,
        ),
    ])]);
    let (_, report) = run(&plan, runtime).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].code, "SqlAssertion");
    assert_eq!(fixture.count(), 1);
}

#[tokio::test]
async fn timestamp_assertions_compare_instants_with_different_offsets_and_zone_labels() {
    let fixture = Fixture::new();
    let mut read = query(
        "SELECT '2025-06-10 12:00:00.123456' AS stamp",
        SqlDialect::Sqlite,
    );
    read.column_types
        .insert("stamp".into(), ColumnType::Timestamp);
    for (predicate, expected) in [
        (Predicate::Eq, "2025-06-10T20:00:00.123456+08:00"),
        (Predicate::Gt, "2025-06-10T12:00:00.123455999Z"),
        (Predicate::Lt, "2025-06-10T12:00:00.123456001Z"),
    ] {
        read.assertions.push(SqlAssertion {
            actual: Projection::Scalar,
            predicate,
            expected: SqlValueRef::literal(FlowValue::new(FlowValueKind::Timestamp {
                value: chrono::DateTime::parse_from_rfc3339(expected).unwrap(),
                timezone: None,
            })),
        });
    }
    let (_, report) = run(
        &flow(vec![sql("read", read, &fixture.runtime)]),
        &fixture.runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
}

#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<SqlObservation>>);

impl SqlObserver for Recording {
    fn observe(&self, record: SqlObservation) {
        self.0.lock().unwrap().push(record);
    }
}

impl Recording {
    fn take(&self) -> Vec<SqlObservation> {
        let records = std::mem::take(&mut *self.0.lock().unwrap());
        assert!(!format!("{records:?}").contains("CANARY"));
        records
    }
}

#[tokio::test]
async fn observer_preserves_indices_on_mismatch_projection_and_early_binding_errors() {
    use AssertionFailure::*;
    use SqlObservation::*;
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut d = query("/* DELETE CANARY */ WITH dataCANARY AS (SELECT :p AS colCANARY) SELECT colCANARY, :p AS extra FROM dataCANARY", SqlDialect::Sqlite);
    d.params = SqlParams::Named([("p".into(), SqlValueRef::literal("boundCANARY"))].into());
    d.assertions = vec![
        assert_eq_projection(Projection::RowCount, 1_i64),
        assert_eq_projection(
            Projection::Cell {
                row: 0,
                column: "colCANARY".into(),
            },
            "wrongCANARY",
        ),
        assert_eq_projection(Projection::Scalar, "boundCANARY"),
    ];
    for (failure, code) in [
        (SqlAssertion, "SqlAssertion"),
        (SqlProjection, "SqlProjection"),
        (UnavailableInput, "UnavailableInput"),
    ] {
        match failure {
            SqlProjection => {
                d.assertions[1].actual = Projection::Column {
                    column: "missingCANARY".into(),
                }
            }
            UnavailableInput => {
                d.assertions[1].expected = SqlValueRef::Calc(CalcRef {
                    calc: "1 / 0".into(),
                })
            }
            _ => {}
        }
        let (events, report) = run(
            &flow(vec![sql("stepCANARY", d.clone(), &runtime)]),
            &runtime,
        )
        .await;
        assert_eq!(report.failures[0].code, code);
        assert!(!events
            .iter()
            .any(|e| matches!(e, FlowEvent::OutputExported { .. })));
        let records = recording.take();
        assert!(matches!(
            records[0],
            Statement {
                operation: SqlOperation::Select,
                parameter_count: 2,
                ..
            }
        ));
        let assertions: Vec<_> = records
            .iter()
            .filter_map(|e| match e {
                Assertion { index, failure, .. } => Some((*index, *failure)),
                _ => None,
            })
            .collect();
        if failure == UnavailableInput {
            assert_eq!(assertions, [(1, Some(failure))]);
            assert_eq!(records.len(), 2);
            assert_eq!(fixture.profile.pool_snapshot().acquired, 2);
        } else {
            assert_eq!(assertions, [(0, None), (1, Some(failure))]);
            assert!(records.contains(&Result {
                row_count: 1,
                affected_rows: 0,
                column_count: 2
            }));
            assert!(records.iter().any(|e| matches!(
                e,
                Assertion {
                    index: 0,
                    projection: "row_count",
                    expected_type: Some("integer"),
                    actual_type: Some("integer"),
                    ..
                }
            )));
        }
    }
}

#[tokio::test]
async fn observer_withholds_result_and_both_types_even_before_a_private_failure() {
    let directory = tempfile::tempdir().unwrap();
    for private in [
        "input",
        "expectation",
        "export",
        "inferred",
        "column",
        "profile",
        "credential",
        "alias",
    ] {
        let recording = std::sync::Arc::new(Recording::default());
        let profile = DatasourceProfile::sqlite(
            directory.path().join("pathCANARY.db"),
            WritePolicy::default(),
        );
        let runtime = SqlRuntime::new(
            [
                (
                    "sourceCANARY".into(),
                    if private == "profile" {
                        profile.sensitive()
                    } else {
                        profile
                    },
                ),
                (
                    "other".into(),
                    DatasourceProfile::mysql(
                        SensitiveString::new(
                            "mysql://userCANARY:opaqueCANARY@host.invalid/dbCANARY",
                        ),
                        WritePolicy::default(),
                    ),
                ),
            ]
            .into(),
        )
        .with_observer(recording.clone());
        let mut d = SqlStepDefinition::new(
            "sourceCANARY",
            SqlDialect::Sqlite,
            "SELECT ? AS colCANARY, 'rowCANARY' AS extra",
        );
        let mut value = FlowValue::from("boundCANARY");
        match private {
            "input" => value = value.sensitive(),
            "export" | "inferred" => {
                let name = if private == "export" {
                    "alias"
                } else {
                    "access_token"
                };
                d.exports.insert(
                    name.into(),
                    SqlExport {
                        projection: Projection::Scalar,
                        sensitive: private == "export",
                    },
                );
            }
            "column" => d.sql = "SELECT ? AS password".into(),
            "credential" => d.sql = "SELECT ? AS item, 'opaqueCANARY' AS echo".into(),
            "alias" => d.sql = "SELECT ? AS item, 1 AS opaqueCANARY".into(),
            _ => {}
        }
        d.params = SqlParams::Positional(vec![SqlValueRef::literal(value)]);
        let mut expected = FlowValue::from("expectedCANARY");
        if private == "expectation" {
            expected = expected.sensitive();
        }
        d.assertions = vec![
            assert_eq_projection(Projection::RowCount, 1_i64),
            assert_eq_projection(Projection::Scalar, expected),
        ];
        let (_, report) = run(&flow(vec![sql("stepCANARY", d, &runtime)]), &runtime).await;
        assert_eq!(report.failures[0].code, "SqlAssertion");
        let records = recording.take();
        let mut evaluated = 0;
        for record in records {
            match record {
                SqlObservation::Result { .. } => panic!("result leaked for {private}"),
                SqlObservation::Assertion {
                    expected_type,
                    actual_type,
                    ..
                } => {
                    assert_eq!((expected_type, actual_type), (None, None), "{private}");
                    evaluated += 1;
                }
                _ => {}
            }
        }
        assert_eq!(evaluated, 2);
    }
}

#[tokio::test]
async fn failed_commit_is_never_reported_as_completed() {
    let fixture = Fixture::new();
    fixture.connection().execute_batch("
        CREATE TABLE parent (id INTEGER PRIMARY KEY);
        CREATE TABLE child (id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER missing_parent AFTER INSERT ON items BEGIN INSERT INTO child VALUES (NEW.id); END;
    ").unwrap();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let (_, report) = run(
        &transaction_flow(&fixture, Some(TransactionAction::Commit), false),
        &runtime,
    )
    .await;
    assert_eq!(report.failures[0].code, "SqlDriver");
    assert!(matches!(
        recording.take().last(),
        Some(SqlObservation::Transaction {
            requested: TransactionAction::Commit,
            outcome: TransactionOutcome::Failed,
            ..
        })
    ));
    assert_eq!(fixture.count(), 0);
    assert_eq!(fixture.profile.pool_snapshot().discarded, 1);
}

fn assert_private_assertion(records: &[SqlObservation]) {
    assert!(!records
        .iter()
        .any(|r| matches!(r, SqlObservation::Result { .. })));
    let types: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            SqlObservation::Assertion {
                expected_type,
                actual_type,
                ..
            } => Some((*expected_type, *actual_type)),
            _ => None,
        })
        .collect();
    assert_eq!(types, [(None, None)]);
}

#[tokio::test]
async fn standalone_observer_respects_guard_loop_and_missing_sensitive_export() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    for dependency in ["guard", "literal", "loop", "fallback"] {
        for expected in [1_i64, 2] {
            let mut d = query("SELECT 1 AS value", SqlDialect::Sqlite);
            d.assertions
                .push(assert_eq_projection(Projection::RowCount, expected));
            let mut plan = flow(vec![]);
            match dependency {
                "guard" => {
                    plan.inputs
                        .push(FlowInputSpec::with_default("guard", true).sensitive());
                    plan.steps
                        .push(sql("read", d, &runtime).when(ConditionExpr::Eq(
                            ValueReference::input("guard"),
                            ValueReference::literal(true),
                        )));
                }
                "literal" => {
                    plan.steps
                        .push(sql("read", d, &runtime).when(ConditionExpr::Eq(
                            ValueReference::literal(FlowValue::from(true).sensitive()),
                            ValueReference::literal(true),
                        )));
                }
                "loop" => {
                    let mut outer = continue_once(vec![sql("read", d, &runtime)]);
                    let StepAction::ForEach(body) = &mut outer.action else {
                        unreachable!()
                    };
                    body.items = ValueReference::literal(
                        FlowValue::new(FlowValueKind::Array(vec!["itemCANARY".into()])).sensitive(),
                    );
                    plan.steps.push(outer);
                }
                _ => {
                    let mut source = query("SELECT 'secretCANARY'", SqlDialect::Sqlite);
                    source.exports.insert(
                        "protected".into(),
                        SqlExport {
                            projection: Projection::Scalar,
                            sensitive: true,
                        },
                    );
                    plan.steps
                        .push(sql("source", source, &runtime).when(ConditionExpr::Eq(
                            ValueReference::literal(false),
                            ValueReference::literal(true),
                        )));
                    d.sql = "SELECT ? AS value".into();
                    d.params = SqlParams::Positional(vec![ValueReference::coalesce([
                        ValueReference::step_output("source", "protected"),
                        ValueReference::literal(1_i64),
                    ])
                    .into()]);
                    plan.steps.push(sql("read", d, &runtime));
                }
            }
            let (events, report) = run(&plan, &runtime).await;
            if expected == 1 {
                assert_eq!(report.outcome, RunOutcome::Succeeded);
                assert!(exported(&events, "read", "row_count").is_sensitive());
            } else {
                assert_eq!(report.failures[0].code, "SqlAssertion");
            }
            assert_private_assertion(&recording.take());
        }
    }
}

#[tokio::test]
async fn blob_credential_echo_suppresses_counts_and_assertion_types() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let bytes = FlowValue::new(FlowValueKind::Bytes(vec![0x41, 0x42]));
    let mut d = query("SELECT X'4142' AS item", SqlDialect::Sqlite);
    d.assertions
        .push(assert_eq_projection(Projection::Scalar, bytes.clone()));
    let mut plan = flow(vec![sql("read", d, &runtime)]);
    plan.inputs
        .push(FlowInputSpec::with_default("opaque", bytes).sensitive());
    let (events, report) = run(&plan, &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(exported(&events, "read", "scalar").is_sensitive());
    assert_private_assertion(&recording.take());
}

#[tokio::test]
async fn large_public_query_still_projects_and_asserts_after_inspection_budget_expires() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut d = query("WITH RECURSIVE nums(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n<10000) SELECT n FROM nums", SqlDialect::Sqlite);
    d.assertions
        .push(assert_eq_projection(Projection::RowCount, 10_000_i64));
    let (events, report) = run(&flow(vec![sql("read", d, &runtime)]), &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(exported(&events, "read", "row_count"), 10_000_i64.into());
    assert_private_assertion(&recording.take());
}

#[tokio::test]
async fn cleanup_only_attributes_failures_since_begin() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let fail = |id| {
        sql(
            id,
            query("SELECT value FROM missing", SqlDialect::Sqlite),
            &runtime,
        )
    };
    for later in [false, true] {
        let mut plan = flow(vec![
            continue_once(vec![fail("earlier")]),
            tx(
                "begin",
                TransactionAction::Begin,
                ExecutionMode::Write,
                false,
                SqlDialect::Sqlite,
                &runtime,
            ),
        ]);
        if later {
            let mut after = continue_once(vec![fail("later")]);
            after.id = "after".into();
            plan.steps.push(after);
        }
        let (_, report) = run(&plan, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
        assert_eq!(report.failures.len(), 1 + usize::from(later));
        assert!(
            matches!(recording.take().last(), Some(SqlObservation::Transaction {
            scope: TransactionScope::Cleanup, outcome: TransactionOutcome::RolledBack,
            prior_failure, ..
        }) if *prior_failure == later)
        );
    }
}

#[tokio::test]
async fn missing_kernel_evidence_fails_closed_without_losing_assertion_identity() {
    use futures::StreamExt;
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut step = query("SELECT 1 AS item", SqlDialect::Sqlite);
    step.assertions
        .push(assert_eq_projection(Projection::Scalar, 1_i64));
    let plan = flow(vec![sql("read", step, &runtime)]);
    let mut stream = execute_flow(
        compile_flow(&plan, &Default::default()).unwrap(),
        FlowSessionEnvironment {
            hooks: std::sync::Arc::new(runtime),
            ..Default::default()
        },
    )
    .unwrap();
    while stream.next().await.is_some() {}
    assert_eq!(stream.report().unwrap().outcome, RunOutcome::Succeeded);
    let records = recording.take();
    assert_private_assertion(&records);
    assert!(records.iter().any(|record| matches!(
        record,
        SqlObservation::Assertion {
            index: 0,
            failure: None,
            ..
        }
    )));
}

fn checked_read(statement: &str) -> SqlStepDefinition {
    let mut read = query(statement, SqlDialect::Sqlite);
    read.assertions
        .push(assert_eq_projection(Projection::RowCount, 1_i64));
    read
}

fn polling(steps: Vec<StepDefinition>, until: ConditionExpr) -> RepeatUntilDefinition {
    RepeatUntilDefinition {
        max_iterations: 2,
        interval_ms: 1,
        timeout_ms: 5_000,
        until,
        fail_when: None,
        carry: vec![],
        steps,
    }
}

#[tokio::test]
async fn private_repeat_predicates_mask_subsequent_observations() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    for fail_when in [false, true] {
        let stop = ConditionExpr::Eq(ValueReference::input("stop"), ValueReference::literal(true));
        let mut poll = polling(
            vec![sql("read", checked_read("SELECT 1 AS n"), &runtime)],
            stop.clone(),
        );
        if fail_when {
            poll.fail_when = Some(stop);
            poll.until = ConditionExpr::Eq(
                ValueReference::literal(false),
                ValueReference::literal(true),
            );
        }
        let mut plan = flow(vec![StepDefinition::new(
            "poll",
            StepAction::RepeatUntil(poll),
        )]);
        plan.inputs
            .push(FlowInputSpec::with_default("stop", false).sensitive());
        let (events, report) = run(&plan, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert!(events.iter().any(|e| matches!(
            e,
            FlowEvent::LoopFinished {
                total_executed: 2,
                reason: LoopFinishReason::MaxIterations,
                ..
            }
        )));
        let records = recording.take();
        let next = records
            .iter()
            .rposition(|r| matches!(r, SqlObservation::Statement { .. }))
            .unwrap();
        assert!(records[..next]
            .iter()
            .any(|r| matches!(r, SqlObservation::Result { row_count: 1, .. })));
        assert_private_assertion(&records[next..]);
    }
}

#[tokio::test]
async fn public_override_does_not_declassify_a_sensitive_default() {
    use futures::StreamExt;
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut read = checked_read("SELECT ? AS n");
    read.params = SqlParams::Positional(vec![ValueReference::input("v").into()]);
    let mut plan = flow(vec![sql("read", read, &runtime)]);
    plan.inputs.push(FlowInputSpec::with_default(
        "v",
        FlowValue::from(true).sensitive(),
    ));
    let mut stream = runtime
        .execute_flow(
            compile_flow(&plan, &Default::default()).unwrap(),
            FlowSessionEnvironment {
                inputs: [("v".into(), FlowValue::from(true))].into(),
                ..Default::default()
            },
        )
        .unwrap();
    let events = stream.by_ref().collect::<Vec<_>>().await;
    assert_eq!(stream.report().unwrap().outcome, RunOutcome::Succeeded);
    assert!(exported(&events, "read", "row_count").is_sensitive());
    assert_private_assertion(&recording.take());
}

fn sensitive_update() -> SqlStepDefinition {
    let mut update = query("SELECT 13 AS next", SqlDialect::Sqlite);
    update.exports.insert(
        "next".into(),
        SqlExport {
            projection: Projection::Scalar,
            sensitive: true,
        },
    );
    update
}

#[tokio::test]
async fn sensitive_carry_update_protects_consumer_even_on_first_iteration() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let mut read = checked_read("SELECT ? AS n");
    read.params = SqlParams::Positional(vec![ValueReference::input("n").into()]);
    let mut poll = polling(
        vec![
            sql("read", read, &runtime),
            sql("update", sensitive_update(), &runtime),
        ],
        ConditionExpr::Eq(ValueReference::literal(true), ValueReference::literal(true)),
    );
    poll.carry.push(LoopCarry {
        name: "n".into(),
        initial: ValueReference::literal(7_i64),
        step_id: "update".into(),
        output: "next".into(),
    });
    let (events, report) = run(
        &flow(vec![StepDefinition::new(
            "poll",
            StepAction::RepeatUntil(poll),
        )]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(exported(&events, "read", "scalar").as_text(), "7");
    assert!(exported(&events, "read", "row_count").is_sensitive());
    assert_private_assertion(&recording.take());
}

#[tokio::test]
async fn nested_carry_initialization_protects_independent_first_iteration_observations() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let done = ConditionExpr::Eq(ValueReference::literal(true), ValueReference::literal(true));
    let mut inner = polling(
        vec![sql("read", checked_read("SELECT 1 AS n"), &runtime)],
        done.clone(),
    );
    inner.carry.push(LoopCarry {
        name: "b".into(),
        initial: ValueReference::input("a"),
        step_id: "read".into(),
        output: "scalar".into(),
    });
    let mut outer = polling(
        vec![
            StepDefinition::new("inner", StepAction::RepeatUntil(inner)),
            sql("update", sensitive_update(), &runtime),
        ],
        done,
    );
    outer.carry.push(LoopCarry {
        name: "a".into(),
        initial: ValueReference::literal(7_i64),
        step_id: "update".into(),
        output: "next".into(),
    });
    let plan = flow(vec![StepDefinition::new(
        "outer",
        StepAction::RepeatUntil(outer),
    )]);
    let (events, report) = run(&plan, &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(exported(&events, "read", "row_count").is_sensitive());
    assert_private_assertion(&recording.take());
}

#[tokio::test]
async fn derived_projection_secrets_are_private_even_before_assertions() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    for (secret, actual, expected) in [
        (r#"{"n":7}"#, Projection::FirstRow, FlowValue::null()),
        (r#"[{"n":7}]"#, Projection::Rows, FlowValue::null()),
        (
            "[7]",
            Projection::Column { column: "n".into() },
            FlowValue::null(),
        ),
        (
            "null",
            Projection::Cell {
                row: 1,
                column: "n".into(),
            },
            1_i64.into(),
        ),
    ] {
        let mut read = query("SELECT 7 AS n", SqlDialect::Sqlite);
        read.assertions.push(SqlAssertion {
            actual,
            predicate: Predicate::Ne,
            expected: SqlValueRef::literal(expected),
        });
        let mut plan = flow(vec![sql("read", read, &runtime)]);
        plan.inputs
            .push(FlowInputSpec::with_default("protected", secret).sensitive());
        let (_, report) = run(&plan, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert_private_assertion(&recording.take());
    }
}

#[tokio::test]
async fn typed_host_matcher_protects_reconstructed_projections_and_synthesized_nulls() {
    use serde_json::json;
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    for (actual, secret) in [
        (Projection::FirstRow, json!({"n":7})),
        (Projection::Rows, json!([{"n":7}])),
        (Projection::Column { column: "n".into() }, json!([7])),
        (
            Projection::Cell {
                row: 1,
                column: "n".into(),
            },
            json!(null),
        ),
        (Projection::Scalar, json!(null)),
    ] {
        let secret = FlowValue::from_json(secret);
        let runtime = fixture
            .runtime
            .clone()
            .with_observer(recording.clone())
            .with_observation_secret_matcher(move |v| v.value() == secret.value());
        let statement = if actual == Projection::Scalar {
            "SELECT 7 AS n WHERE 0"
        } else {
            "SELECT 7 AS n"
        };
        let mut read = query(statement, SqlDialect::Sqlite);
        read.assertions.push(SqlAssertion {
            actual,
            predicate: Predicate::Ne,
            expected: SqlValueRef::literal(1_i64),
        });
        let (_, report) = run(&flow(vec![sql("read", read, &runtime)]), &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert_private_assertion(&recording.take());
    }
}

#[tokio::test]
async fn observation_matching_handles_the_marker_and_short_secrets_without_replacement() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    for text in [
        "[REDACTED]".to_owned(),
        "R".repeat(4096),
        "R".repeat(32 * 1024),
    ] {
        fixture
            .connection()
            .execute(
                "INSERT OR REPLACE INTO items(id,name) VALUES(1, ?)",
                [&text],
            )
            .unwrap();
        let mut plan = flow(vec![sql(
            "read",
            checked_read("SELECT name FROM items"),
            &runtime,
        )]);
        let secrets: &[&str] = if text == "[REDACTED]" {
            &["[REDACTED]"]
        } else {
            &["R", "E", "D", "A", "C", "T", "[", "]"]
        };
        for (index, secret) in secrets.iter().enumerate() {
            plan.inputs
                .push(FlowInputSpec::with_default(format!("v{index}"), *secret).sensitive());
        }
        let (_, report) = run(&plan, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert_private_assertion(&recording.take());
    }
}

#[tokio::test]
async fn standalone_cleanup_counts_recovered_guard_failures_only_after_begin() {
    let fixture = Fixture::new();
    let recording = std::sync::Arc::new(Recording::default());
    let runtime = fixture.runtime.clone().with_observer(recording.clone());
    let recovered = |id: &str| {
        let invalid = ValueReference::Calc(
            common_flow::calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap(),
        );
        let mut child = pending().when(ConditionExpr::Eq(invalid, ValueReference::literal(0_i64)));
        child.id = format!("{id}_guard");
        let mut step = continue_once(vec![child]);
        step.id = id.to_owned();
        step
    };
    for later in [false, true] {
        let mut plan = flow(vec![
            recovered("before"),
            tx(
                "begin",
                TransactionAction::Begin,
                ExecutionMode::Write,
                false,
                SqlDialect::Sqlite,
                &runtime,
            ),
        ]);
        if later {
            plan.steps.push(recovered("after"));
        }
        let (_, report) = run(&plan, &runtime).await;
        assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
        assert_eq!(report.failures.len(), 1 + usize::from(later));
        assert!(report.failures.iter().all(|f| f.code == "ConditionFailed"));
        assert!(
            matches!(recording.take().last(), Some(SqlObservation::Transaction {
            scope: TransactionScope::Cleanup, prior_failure, ..
        }) if *prior_failure == later)
        );
    }
}
