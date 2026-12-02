//! Live MySQL 8.4 tests. Compile on every test run; execute only with
//! SQL_FLOW_TEST_MYSQL_URL pointing at an isolated test database.
mod support;
use common_flow::*;
use mysql_async::{prelude::Queryable, Conn, Opts};
use sql_flow::*;
use std::{collections::BTreeMap, time::Duration};
use support::*;

fn insert(table: &str, id: i64) -> SqlStepDefinition {
    let mut d = write(&format!("INSERT INTO {table} (id, amount, precise, unsigned_value, note) VALUES (:id, :amount, :precise, :unsigned_value, :note)"), SqlDialect::MySql);
    d.params = SqlParams::Named(BTreeMap::from([
        ("id".into(), SqlValueRef::literal(id)),
        (
            "amount".into(),
            SqlValueRef::literal(
                "123456789012.12340000"
                    .parse::<bigdecimal::BigDecimal>()
                    .unwrap(),
            ),
        ),
        (
            "precise".into(),
            SqlValueRef::literal(
                "123456789012345678901234567890.123456789012345678901234567800"
                    .parse::<bigdecimal::BigDecimal>()
                    .unwrap(),
            ),
        ),
        (
            "unsigned_value".into(),
            SqlValueRef::literal(u64::MAX as i128),
        ),
        (
            "note".into(),
            SqlValueRef::literal("literal ' ; DROP TABLE harmless; --"),
        ),
    ]));
    d
}
async fn count(connection: &mut Conn, table: &str, condition: &str) -> u64 {
    connection
        .query_first::<u64, _>(format!("SELECT COUNT(*) FROM {table} WHERE {condition}"))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn mysql_84_precision_conflicts_transactions_and_stream_cleanup() {
    let Ok(url) = std::env::var("SQL_FLOW_TEST_MYSQL_URL") else {
        eprintln!("MySQL 8.4 integration suite skipped: set SQL_FLOW_TEST_MYSQL_URL to an isolated test database");
        return;
    };
    let opts = Opts::from_url(&url)
        .unwrap_or_else(|_| panic!("invalid SQL_FLOW_TEST_MYSQL_URL (details redacted)"));
    let mut admin = Conn::new(opts)
        .await
        .unwrap_or_else(|_| panic!("MySQL test connection failed (details redacted)"));
    let version = admin.server_version();
    assert_eq!(
        (version.0, version.1),
        (8, 4),
        "live suite targets MySQL 8.4"
    );
    let table = format!("sql_flow_integration_{}", std::process::id());
    admin
        .query_drop(format!("DROP TABLE IF EXISTS {table}"))
        .await
        .unwrap();
    admin.query_drop(format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY, amount DECIMAL(20,8), precise DECIMAL(60,30), unsigned_value BIGINT UNSIGNED, note TEXT, stamp DATETIME(6), payload VARBINARY(32), enabled BIT(1)) ENGINE=InnoDB")).await.unwrap();
    let profile = DatasourceProfile::mysql(SensitiveString::new(url.clone()), full_policy(&table));
    assert!(!format!("{profile:?} {profile}").contains(&url));
    let runtime = SqlRuntime::new(BTreeMap::from([("main".into(), profile.clone())]));

    let mut first = insert(&table, 1);
    first
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 1_i64));
    let mut ignored = insert(&table, 1);
    ignored.sql = ignored.sql.replace("INSERT INTO", "INSERT IGNORE INTO");
    if let SqlParams::Named(params) = &mut ignored.params {
        params.insert("note".into(), SqlValueRef::literal("must not overwrite"));
    }
    ignored
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 0_i64));
    let mut upsert = insert(&table, 1);
    if let SqlParams::Named(params) = &mut upsert.params {
        params.insert("note".into(), SqlValueRef::literal("must not overwrite"));
    }
    upsert.sql.push_str(" ON DUPLICATE KEY UPDATE id = id");
    let mut read = query(
        &format!("SELECT amount, precise, unsigned_value, note FROM {table} WHERE id = ?"),
        SqlDialect::MySql,
    );
    read.params = SqlParams::Positional(vec![SqlValueRef::literal(1_i64)]);
    let (events, report) = run(
        &flow(vec![
            sql("first", first, &runtime),
            sql("ignore", ignored, &runtime),
            sql("upsert", upsert, &runtime),
            sql("read", read, &runtime),
        ]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    let row = exported(&events, "read", "first_row");
    let FlowValueKind::Object(row) = row.value() else {
        panic!("object expected");
    };
    assert_eq!(row["amount"].to_json()["value"], "123456789012.12340000");
    assert_eq!(
        row["precise"].to_json()["value"],
        "123456789012345678901234567890.123456789012345678901234567800"
    );
    assert!(matches!(row["amount"].value(), FlowValueKind::Decimal(_)));
    assert_eq!(row["unsigned_value"], FlowValue::from(u64::MAX as i128));
    assert_eq!(
        row["note"],
        FlowValue::from("literal ' ; DROP TABLE harmless; --")
    );
    assert_eq!(count(&mut admin, &table, "id = 1").await, 1);

    // Early exits after a result opens must discard the socket and preserve the step error.
    let duplicate = query(
        &format!("SELECT id AS repeated, note AS repeated FROM {table}"),
        SqlDialect::MySql,
    );
    let too_many = query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 101)
         SELECT a.i FROM n AS a CROSS JOIN n AS b",
        SqlDialect::MySql,
    );
    let mut invalid_type = query("SELECT 2 AS flag UNION ALL SELECT 1", SqlDialect::MySql);
    invalid_type
        .column_types
        .insert("flag".into(), ColumnType::Bool);
    for (definition, code) in [
        (duplicate, "SqlProjection"),
        (too_many, "SqlResultLimit"),
        (invalid_type, "SqlType"),
    ] {
        let before = profile.pool_snapshot();
        let (_, report) = run(
            &flow(vec![sql("undrained", definition, &runtime)]),
            &runtime,
        )
        .await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, code);
        let after = profile.pool_snapshot();
        assert_eq!(after.discarded, before.discarded + 1);
        assert_eq!(after.clean_returns, before.clean_returns);
        assert_eq!(after.active, 0);
        assert_eq!(after.idle, 0);
    }

    let instant = chrono::DateTime::parse_from_rfc3339("2025-06-10T12:13:14.123456+08:00").unwrap();
    let mut typed = write(
        &format!("UPDATE {table} SET stamp = ?, payload = ?, enabled = ? WHERE id = 1"),
        SqlDialect::MySql,
    );
    typed.params = SqlParams::Positional(vec![
        SqlValueRef::literal(FlowValue::new(FlowValueKind::Timestamp {
            value: instant,
            timezone: None,
        })),
        SqlValueRef::literal(FlowValue::new(FlowValueKind::Bytes(vec![0, 255, 128]))),
        SqlValueRef::literal(true),
    ]);
    let (events, report) = run(
        &flow(vec![
            sql("typed", typed, &runtime),
            sql(
                "typed_read",
                query(
                    &format!("SELECT stamp, payload, enabled FROM {table} WHERE id = 1"),
                    SqlDialect::MySql,
                ),
                &runtime,
            ),
        ]),
        &runtime,
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    let row = exported(&events, "typed_read", "first_row");
    let FlowValueKind::Object(row) = row.value() else {
        panic!("object expected");
    };
    assert!(
        matches!(row["stamp"].value(), FlowValueKind::Timestamp { value, .. } if *value == instant)
    );
    assert_eq!(
        row["payload"],
        FlowValue::new(FlowValueKind::Bytes(vec![0, 255, 128]))
    );
    assert_eq!(row["enabled"], FlowValue::from(true));

    let committed = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::MySql,
            &runtime,
        ),
        sql("ten", enlisted(insert(&table, 10)), &runtime),
        sql("eleven", enlisted(insert(&table, 11)), &runtime),
        tx(
            "commit",
            TransactionAction::Commit,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::MySql,
            &runtime,
        ),
    ]);
    assert_eq!(
        run(&committed, &runtime).await.1.outcome,
        RunOutcome::Succeeded
    );
    assert_eq!(count(&mut admin, &table, "id IN (10,11)").await, 2);
    let failure = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::MySql,
            &runtime,
        ),
        sql("twenty", enlisted(insert(&table, 20)), &runtime),
        sql("duplicate", enlisted(insert(&table, 20)), &runtime),
    ]);
    let before = profile.pool_snapshot();
    let (_, report) = run(&failure, &runtime).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].failed_step, "duplicate");
    assert_eq!(report.failures[0].code, "SqlDriver");
    let after = profile.pool_snapshot();
    assert_eq!(after.clean_returns, before.clean_returns + 1);
    assert_eq!(after.discarded, before.discarded);
    assert_eq!(after.active, 0);
    assert_eq!(after.idle, 1);
    // A locking read on a second connection checks both rollback and immediate lock release.
    admin.query_drop("START TRANSACTION").await.unwrap();
    let rolled_back = admin
        .query_first::<u64, _>(format!(
            "SELECT id FROM {table} WHERE id = 20 FOR UPDATE NOWAIT"
        ))
        .await
        .unwrap();
    assert_eq!(rolled_back, None);
    admin.query_drop("ROLLBACK").await.unwrap();

    let mut dry = insert(&table, 21);
    dry.dry_run = true;
    assert_eq!(
        run(&flow(vec![sql("dry", dry, &runtime)]), &runtime)
            .await
            .1
            .outcome,
        RunOutcome::Succeeded
    );
    assert_eq!(count(&mut admin, &table, "id = 21").await, 0);
    let rolled_back = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            SqlDialect::MySql,
            &runtime,
        ),
        sql("twentytwo", enlisted(insert(&table, 22)), &runtime),
        tx(
            "rollback",
            TransactionAction::Rollback,
            ExecutionMode::ReadOnly,
            false,
            SqlDialect::MySql,
            &runtime,
        ),
    ]);
    assert_eq!(
        run(&rolled_back, &runtime).await.1.outcome,
        RunOutcome::Succeeded
    );
    assert_eq!(count(&mut admin, &table, "id = 22").await, 0);

    for (id, cancel) in [(30_i64, false), (31, true)] {
        let before = profile.pool_snapshot();
        let f = flow(vec![
            tx(
                "begin",
                TransactionAction::Begin,
                ExecutionMode::Write,
                false,
                SqlDialect::MySql,
                &runtime,
            ),
            sql("pending_insert", enlisted(insert(&table, id)), &runtime),
            pending(),
        ]);
        let mut stream = stream(&f, &runtime);
        reach_pending(&mut stream).await;
        if cancel {
            assert_eq!(stream.cancel().await.outcome, RunOutcome::Cancelled);
        } else {
            std::thread::spawn(move || drop(stream)).join().unwrap();
        }
        let after = profile.pool_snapshot();
        assert_eq!(after.active, 0);
        if cancel {
            assert_eq!(after.clean_returns, before.clean_returns + 1);
            assert_eq!(after.discarded, before.discarded);
        } else {
            assert_eq!(after.discarded, before.discarded + 1);
            assert_eq!(after.clean_returns, before.clean_returns);
        }
        assert_eq!(count(&mut admin, &table, &format!("id = {id}")).await, 0);
        // Also proves the abandoned transaction releases its row locks: a leaked
        // live transaction would block this fresh insert or produce a duplicate.
        let (_, report) = tokio::time::timeout(
            Duration::from_secs(10),
            run(
                &flow(vec![sql("fresh", insert(&table, id), &runtime)]),
                &runtime,
            ),
        )
        .await
        .expect("discarded connection kept row locks");
        assert_eq!(report.outcome, RunOutcome::Succeeded);
    }
    // A secret returned by the server is tainted using runtime profile secrets.
    if let Some(password) = Opts::from_url(&url)
        .unwrap()
        .pass()
        .filter(|v| !v.is_empty())
    {
        let mut echo = query("SELECT ? AS secret_value", SqlDialect::MySql);
        echo.params = SqlParams::Positional(vec![ValueReference::literal(password).into()]);
        let (events, report) = run(&flow(vec![sql("secret", echo, &runtime)]), &runtime).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(exported(&events, "secret", "scalar").is_sensitive());
        assert!(!serde_json::to_string(&events).unwrap().contains(password));
    }
    admin
        .query_drop(format!("DROP TABLE {table}"))
        .await
        .unwrap();
    admin.disconnect().await.unwrap();
}
