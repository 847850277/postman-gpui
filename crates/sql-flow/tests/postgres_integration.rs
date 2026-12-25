//! Live tests require a disposable database. The guard tests always run offline.
#[path = "support/postgres.rs"]
mod postgres;
mod support;
use common_flow::*;
use sql_flow::*;
use std::time::Duration;
use support::*;
use tokio_postgres::Client;

const PG: SqlDialect = SqlDialect::Postgres;
const URL: &str = "SQL_FLOW_TEST_POSTGRES_URL";
const PRECISE: &str = "123456789012345678901234567890.123456789012345678901234567800";

fn runtime(profile: &DatasourceProfile) -> SqlRuntime {
    SqlRuntime::new([("main".into(), profile.clone())].into())
}

#[tokio::test]
async fn postgres_rechecks_policy_and_protects_credentials_before_io() {
    let url = "postgres://operator:%33%31%34%31%35%39@host/db";
    let profile = |policy| DatasourceProfile::postgres(SensitiveString::new(url), policy).unwrap();
    let full = runtime(&profile(full_policy("app.Items")));
    let restricted = profile(WritePolicy::insert_only(["app.items"]));
    assert!(!format!("{restricted:?} {restricted}").contains("operator"));
    let narrow = runtime(&restricted);
    let d = write(r#"INSERT INTO app."Items" VALUES (1)"#, PG);
    let (_, report) = run(&flow(vec![sql("write", d, &full)]), &narrow).await;
    assert_eq!(report.failures[0].code, "SqlTableDenied");
    let mut d = query("SELECT :a::bigint, :b::int", PG);
    d.params = SqlParams::Named(
        [
            ("a".into(), SqlValueRef::literal(314159_i64)),
            (
                "b".into(),
                SqlValueRef::Calc(CalcRef {
                    calc: "1 / 0".into(),
                }),
            ),
        ]
        .into(),
    );
    let (_, report) = run(&flow(vec![sql("read", d, &narrow)]), &narrow).await;
    assert_eq!(report.failures[0].code, "UnavailableInput");
    assert_eq!(report.failures[0].message, "[REDACTED]");
    assert_eq!(restricted.pool_snapshot().acquired, 0);
}

fn insert(table: &str, id: i64, payload: &str) -> SqlStepDefinition {
    let mut d = write(
        &format!("INSERT INTO {table} (id, note) VALUES (:id, :note)"),
        PG,
    );
    d.params = SqlParams::Named(
        [
            ("id".into(), SqlValueRef::literal(id)),
            ("note".into(), SqlValueRef::literal(payload)),
        ]
        .into(),
    );
    d
}

async fn payload(admin: &Client, table: &str, id: i64) -> Option<String> {
    admin
        .query_opt(&format!("SELECT note FROM {table} WHERE id = $1"), &[&id])
        .await
        .unwrap()
        .map(|r| r.get(0))
}

async fn values_and_conflicts(runtime: &SqlRuntime, admin: &Client, table: &str) {
    let instant = chrono::DateTime::parse_from_rfc3339("2025-06-10T12:13:14.123456+08:00").unwrap();
    let stamp = FlowValue::new(FlowValueKind::Timestamp {
        value: instant,
        timezone: None,
    });
    let binary = FlowValue::new(FlowValueKind::Bytes(vec![0, 255, 128]));
    let uuid = "71224f87-deb8-4c61-b701-18ee98e71e29";
    let mut d = query("SELECT :n::numeric(60,30) AS n, :stamp::timestamp AS t, :stamp::timestamptz AS tz,
        :binary::bytea AS b, :id::uuid AS u, :j::json AS j, :j::jsonb AS jb, :enabled::boolean AS enabled,
        :time::time AS tm, DATE '2024-02-29' AS dt, :absent::int AS missing, :big::bigint AS big",PG);
    d.params = SqlParams::Named(
        [
            (
                "n".into(),
                SqlValueRef::literal(PRECISE.parse::<bigdecimal::BigDecimal>().unwrap()),
            ),
            ("stamp".into(), SqlValueRef::literal(stamp)),
            ("binary".into(), SqlValueRef::literal(binary.clone())),
            ("id".into(), SqlValueRef::literal(uuid)),
            ("j".into(), SqlValueRef::literal(PRECISE)),
            ("enabled".into(), SqlValueRef::literal(true)),
            ("time".into(), SqlValueRef::literal("23:59:59.000001")),
            ("absent".into(), SqlValueRef::literal(FlowValue::null())),
            ("big".into(), SqlValueRef::literal(i64::MAX)),
        ]
        .into(),
    );
    let (events, report) = run(&flow(vec![sql("typed", d, runtime)]), runtime).await;
    assert_eq!(
        report.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        report.failures
    );
    let first = exported(&events, "typed", "first_row");
    let FlowValueKind::Object(row) = first.value() else {
        panic!("missing row")
    };
    assert_eq!(row["n"].to_json()["value"], PRECISE);
    for name in ["t", "tz"] {
        assert!(matches!(row[name].value(),FlowValueKind::Timestamp{value,..} if *value==instant));
    }
    assert!(
        matches!(row["dt"].value(),FlowValueKind::Timestamp{value,..} if value.to_rfc3339()=="2024-02-29T00:00:00+00:00")
    );
    assert_eq!(row["b"], binary);
    assert_eq!(row["u"], FlowValue::from(uuid));
    assert_eq!(row["tm"], FlowValue::from("23:59:59.000001"));
    assert_eq!(row["enabled"], FlowValue::from(true));
    assert_eq!(row["big"], FlowValue::from(i64::MAX));
    assert_eq!(row["missing"], FlowValue::null());
    for name in ["j", "jb"] {
        assert_eq!(row[name], FlowValue::from(PRECISE));
    }
    assert_eq!(
        exported(&events, "typed", "affected_rows"),
        FlowValue::from(0_i64)
    );

    // An unconstrained NUMERIC must retain the original scale across steps.
    let mut rebound = query("SELECT :n::numeric::text AS amount", PG);
    rebound.params = SqlParams::Named(
        [(
            "n".into(),
            ValueReference::step_output("zero", "scalar").into(),
        )]
        .into(),
    );
    let steps = flow(vec![
        sql(
            "zero",
            query("SELECT 0.0000::numeric AS amount", PG),
            runtime,
        ),
        sql("rebound", rebound, runtime),
    ]);
    let (events, report) = run(&steps, runtime).await;
    assert_eq!(
        report.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        report.failures
    );
    assert_eq!(
        exported(&events, "rebound", "scalar"),
        FlowValue::from("0.0000")
    );

    let literal = "literal ' ; DROP TABLE harmless; --";
    for (value, suffix, affected, rows, expected) in [
        (literal, "", 1_i64, 0_i64, literal),
        ("ignored", " ON CONFLICT (id) DO NOTHING", 0, 0, literal),
        (
            "changed",
            " ON CONFLICT (id) DO UPDATE SET note = EXCLUDED.note RETURNING id",
            1,
            1,
            "changed",
        ),
    ] {
        let mut d = insert(table, 1, value);
        d.sql.push_str(suffix);
        d.assertions
            .push(assert_eq_projection(Projection::AffectedRows, affected));
        d.assertions
            .push(assert_eq_projection(Projection::RowCount, rows));
        let (_, report) = run(&flow(vec![sql("insert", d, runtime)]), runtime).await;
        assert_eq!(
            report.outcome,
            RunOutcome::Succeeded,
            "{:?}",
            report.failures
        );
        assert_eq!(payload(admin, table, 1).await.as_deref(), Some(expected));
    }
}

async fn transactions(
    runtime: &SqlRuntime,
    profile: &DatasourceProfile,
    admin: &Client,
    table: &str,
) {
    use TransactionAction::{Begin, Commit, Rollback};
    let begin = |dry| tx("begin", Begin, ExecutionMode::Write, dry, PG, runtime);
    for (id, action, dry) in [
        (10, Commit, false),
        (11, Rollback, false),
        (12, Commit, true),
    ] {
        let f = flow(vec![
            begin(dry),
            sql("write", enlisted(insert(table, id, "value")), runtime),
            tx("end", action, ExecutionMode::ReadOnly, false, PG, runtime),
        ]);
        let before = profile.pool_snapshot();
        assert_eq!(run(&f, runtime).await.1.outcome, RunOutcome::Succeeded);
        assert_eq!(
            profile.pool_snapshot().clean_returns,
            before.clean_returns + 1
        );
        assert_eq!(payload(admin, table, id).await.is_some(), id == 10);
    }
    let mut dry = insert(table, 13, "dry");
    dry.dry_run = true;
    assert_eq!(
        run(&flow(vec![sql("dry", dry, runtime)]), runtime)
            .await
            .1
            .outcome,
        RunOutcome::Succeeded
    );
    assert!(payload(admin, table, 13).await.is_none());

    // Both 1 and 10 exist. Dropping the predicate after CR would update both.
    let mut scoped = write(
        &format!("UPDATE {table} SET note='dry' WHERE id > 0 -- scope\r AND id=10"),
        PG,
    );
    scoped.dry_run = true;
    scoped
        .assertions
        .push(assert_eq_projection(Projection::AffectedRows, 1_i64));
    let (_, report) = run(&flow(vec![sql("scoped", scoped, runtime)]), runtime).await;
    assert_eq!(
        report.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        report.failures
    );
    assert_eq!(payload(admin, table, 10).await.as_deref(), Some("value"));

    for (code, id) in [("SqlAssertion", 14), ("SqlDriver", 15)] {
        let mut d = insert(table, id, "private-error-canary");
        if code == "SqlAssertion" {
            d.assertions
                .push(assert_eq_projection(Projection::AffectedRows, 2_i64));
        }
        let f = flow(vec![
            begin(false),
            sql("before", enlisted(insert(table, 16, "before")), runtime),
            sql("failed", enlisted(d), runtime),
            tx("end", Commit, ExecutionMode::ReadOnly, false, PG, runtime),
        ]);
        let (events, report) = run(&f, runtime).await;
        assert_eq!(report.failures[0].code, code);
        assert!(!format!("{events:?} {report:?}").contains("private-error-canary"));
        assert!(payload(admin, table, 16).await.is_none());
        assert!(payload(admin, table, id).await.is_none());
        assert_eq!(profile.pool_snapshot().active, 0);
    }
    for (id, cancel) in [(20, false), (21, true)] {
        let f = flow(vec![
            begin(false),
            sql("write", enlisted(insert(table, id, "pending")), runtime),
            pending(),
        ]);
        let before = profile.pool_snapshot();
        let mut stream = stream(&f, runtime);
        reach_pending(&mut stream).await;
        if cancel {
            assert_eq!(stream.cancel().await.outcome, RunOutcome::Cancelled);
        } else {
            std::thread::spawn(move || drop(stream)).join().unwrap();
        }
        let after = profile.pool_snapshot();
        assert_eq!(after.active, 0);
        assert_eq!(
            after.clean_returns,
            before.clean_returns + usize::from(cancel)
        );
        assert_eq!(after.discarded, before.discarded + usize::from(!cancel));
        // A second backend can take the same key only after rollback releases it.
        tokio::time::timeout(
            Duration::from_secs(10),
            admin.execute(&format!("INSERT INTO {table} VALUES ($1,'fresh')"), &[&id]),
        )
        .await
        .unwrap()
        .unwrap();
    }
}

// Hold a conflicting lock on the fixture connection. Unlike cancellation
// between steps, abandoning this UPDATE leaves an incomplete driver response.
async fn cancel_blocked_write(
    runtime: &SqlRuntime,
    profile: &DatasourceProfile,
    admin: &Client,
    table: &str,
) {
    use futures::StreamExt;
    admin
        .batch_execute(&format!(
            "BEGIN; SELECT id FROM {table} WHERE id=1 FOR UPDATE"
        ))
        .await
        .unwrap();
    let f = flow(vec![
        tx(
            "begin",
            TransactionAction::Begin,
            ExecutionMode::Write,
            false,
            PG,
            runtime,
        ),
        sql("first", enlisted(insert(table, 22, "pending")), runtime),
        sql(
            "blocked",
            enlisted(write(
                &format!("UPDATE {table} SET note = 'blocked' WHERE id = 1"),
                PG,
            )),
            runtime,
        ),
    ]);
    let before = profile.pool_snapshot();
    let mut events = stream(&f, runtime);
    loop {
        let event = events.next().await.expect("run ended before blocked step");
        if matches!(event,FlowEvent::StepStarted{step_id} if step_id=="blocked") {
            break;
        }
    }
    assert!(tokio::time::timeout(
        Duration::from_millis(100),
        events.by_ref().collect::<Vec<_>>()
    )
    .await
    .is_err());
    assert_eq!(events.cancel().await.outcome, RunOutcome::Cancelled);
    let after = profile.pool_snapshot();
    assert_eq!((after.active, after.idle), (0, 0));
    assert_eq!(after.discarded, before.discarded + 1);
    admin.batch_execute("ROLLBACK").await.unwrap();
    // With the blocker removed, the disconnected writer must release its own
    // lock and roll back both changes. The fixture has a bounded lock timeout.
    admin
        .batch_execute(&format!("INSERT INTO {table} VALUES (22,'fresh')"))
        .await
        .unwrap();
    assert_eq!(payload(admin, table, 1).await.as_deref(), Some("changed"));
}

#[tokio::test]
async fn postgres_values_transactions_and_stream_cleanup() {
    let Some(admin) = postgres::fixture_connection().await else {
        return;
    };
    let table = format!("sql_flow_test_{}", std::process::id());
    admin
        .batch_execute(&format!(
            "CREATE TABLE {table} (id BIGINT PRIMARY KEY CHECK (id <> 15), note TEXT)"
        ))
        .await
        .unwrap();
    let profile =
        DatasourceProfile::postgres(SensitiveString::from_env(URL).unwrap(), full_policy(&table))
            .unwrap();
    let runtime = runtime(&profile);
    values_and_conflicts(&runtime, &admin, &table).await;
    transactions(&runtime, &profile, &admin, &table).await;
    cancel_blocked_write(&runtime, &profile, &admin, &table).await;
    let oversized = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<101)
                     SELECT a.i FROM n AS a CROSS JOIN n AS b";
    for (statement, code) in [
        ("SELECT 1 AS n, 2 AS n", "SqlProjection"),
        ("SELECT 'NaN'::numeric", "SqlType"),
        ("SELECT 'Infinity'::float8", "SqlType"),
        ("SELECT '1 day'::interval", "SqlType"),
        (oversized, "SqlResultLimit"),
    ] {
        let before = profile.pool_snapshot();
        let (_, report) = run(
            &flow(vec![sql("bad", query(statement, PG), &runtime)]),
            &runtime,
        )
        .await;
        assert_eq!(report.failures[0].code, code, "{statement}");
        let after = profile.pool_snapshot();
        assert_eq!((after.active, after.idle), (0, 0));
        assert_eq!(after.discarded, before.discarded + 1);
    }
    let config = std::env::var(URL)
        .unwrap()
        .parse::<tokio_postgres::Config>()
        .unwrap();
    if let Some(password) = config.get_password().filter(|p| !p.is_empty()) {
        let password = std::str::from_utf8(password).unwrap();
        let mut d = query("SELECT :p::text AS echo", PG);
        d.params = SqlParams::Named([("p".into(), SqlValueRef::literal(password))].into());
        let (events, report) = run(
            &flow(vec![sql("secret", d, &runtime), log_secret()]),
            &runtime,
        )
        .await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(exported(&events, "secret", "scalar").is_sensitive());
        // Step IDs are public metadata and can equal the password ("secret").
        let mut logged = false;
        for event in &events {
            let value = match event {
                FlowEvent::OutputExported { value, .. } => value,
                FlowEvent::Log { value, .. } => {
                    logged = true;
                    value
                }
                _ => continue,
            };
            assert!(value.is_sensitive());
            assert!(serde_json::to_value(value).unwrap() == "[REDACTED]");
        }
        assert!(logged, "missing credential echo in log events");
    }
    admin
        .batch_execute(&format!("DROP TABLE {table}"))
        .await
        .unwrap();
}
