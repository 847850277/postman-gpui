use super::{lock, PoolState, QueryRequest};
use crate::{
    model::{ColumnType, ExecutionMode, IsolationLevel},
    runtime::{driver_error, error, type_error, PoolSnapshot},
    values::{convert, float, unique_columns, QueryData, MAX_ROWS},
};
use common_flow::{Discard, FlowValue, FlowValueKind, StepError};
use rusqlite::{
    types::{Value, ValueRef},
    Connection, InterruptHandle,
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

#[derive(Clone)]
pub(crate) struct SqlitePool {
    path: Arc<PathBuf>,
    state: Arc<Mutex<PoolState<Connection>>>,
}
impl SqlitePool {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: Arc::new(path),
            state: Arc::new(Mutex::new(PoolState::default())),
        }
    }
    pub fn snapshot(&self) -> PoolSnapshot {
        lock(&self.state).snapshot()
    }
    pub async fn acquire(&self) -> Result<SqliteLease, StepError> {
        let idle = lock(&self.state).idle.pop();
        let mut connection = if let Some(connection) = idle {
            connection
        } else {
            let path = self.path.clone();
            tokio::task::spawn_blocking(move || {
                let connection = Connection::open(path.as_path()).map_err(|_| driver_error())?;
                connection
                    .busy_timeout(Duration::from_secs(1))
                    .map_err(|_| driver_error())?;
                connection
                    .execute_batch("PRAGMA foreign_keys = ON;")
                    .map_err(|_| driver_error())?;
                Ok::<_, StepError>(connection)
            })
            .await
            .map_err(|_| driver_error())??
        };
        let poisoned = Arc::new(AtomicBool::new(false));
        let progress_poison = poisoned.clone();
        // sqlite3_interrupt is a no-op when no statement is currently running.
        // This callback also cancels a statement that starts just after discard
        // poisons the slot but before its worker releases the connection mutex.
        connection
            .progress_handler(1000, Some(move || progress_poison.load(Ordering::Acquire)))
            .map_err(|_| driver_error())?;
        let interrupt = connection.get_interrupt_handle();
        lock(&self.state).acquired();
        Ok(SqliteLease {
            slot: Arc::new(Slot {
                connection: Mutex::new(Some(connection)),
                poisoned,
            }),
            interrupt,
            pool: self.state.clone(),
        })
    }
}
struct Slot {
    connection: Mutex<Option<Connection>>,
    poisoned: Arc<AtomicBool>,
}
impl Slot {
    fn close(&self, pool: &Mutex<PoolState<Connection>>) -> Result<(), StepError> {
        // Keep the slot locked through rollback, close and accounting. Synchronous
        // stream drop must also wait for a cancelled cleanup worker that got here first.
        let mut slot = lock(&self.connection);
        let Some(mut connection) = slot.take() else {
            return Ok(());
        };
        if !self.poisoned.load(Ordering::Acquire) && connection.is_autocommit() {
            lock(pool).release(connection);
            return Ok(());
        }
        let cleared = connection.progress_handler(0, None::<fn() -> bool>);
        let rollback = if connection.is_autocommit() {
            Ok(())
        } else {
            connection.execute_batch("ROLLBACK")
        };
        drop(connection);
        lock(pool).discarded();
        cleared.and(rollback).map_err(|_| driver_error())
    }
}
pub(crate) struct SqliteLease {
    slot: Arc<Slot>,
    interrupt: InterruptHandle,
    pool: Arc<Mutex<PoolState<Connection>>>,
}
struct InterruptOnDrop<'a> {
    lease: &'a SqliteLease,
    armed: bool,
}
impl Drop for InterruptOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.lease.poison();
        }
    }
}
impl SqliteLease {
    fn poison(&self) {
        self.slot.poisoned.store(true, Ordering::Release);
        self.interrupt.interrupt();
    }

    async fn blocking<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut Connection) -> Result<T, StepError> + Send + 'static,
    ) -> Result<T, StepError> {
        if self.slot.poisoned.load(Ordering::Acquire) {
            return Err(driver_error());
        }
        let slot = self.slot.clone();
        let mut guard = InterruptOnDrop {
            lease: self,
            armed: true,
        };
        let result = tokio::task::spawn_blocking(move || {
            let mut connection = lock(&slot.connection);
            if slot.poisoned.load(Ordering::Acquire) {
                return Err(driver_error());
            }
            let connection = connection.as_mut().ok_or_else(driver_error)?;
            f(connection)
        })
        .await
        .map_err(|_| driver_error())?;
        // Even a SQL error means the worker has stopped using the connection.
        guard.armed = false;
        result
    }
    pub async fn begin(
        &mut self,
        mode: ExecutionMode,
        isolation: IsolationLevel,
    ) -> Result<(), StepError> {
        self.blocking(move |connection| {
            if isolation != IsolationLevel::Serializable {
                return Err(error(
                    "SqlTransaction",
                    "SQLite requires serializable isolation",
                ));
            }
            connection
                .execute_batch(if mode == ExecutionMode::ReadOnly {
                    "PRAGMA query_only = ON; BEGIN DEFERRED;"
                } else {
                    "PRAGMA query_only = OFF; BEGIN IMMEDIATE;"
                })
                .map_err(|_| driver_error())
        })
        .await
    }
    pub async fn finish(&mut self, commit: bool) -> Result<(), StepError> {
        if !commit && self.slot.poisoned.load(Ordering::Acquire) {
            let slot = self.slot.clone();
            let pool = self.pool.clone();
            return tokio::task::spawn_blocking(move || slot.close(&pool))
                .await
                .map_err(|_| driver_error())?;
        }
        self.blocking(move |connection| {
            // A failing SQLite OR ROLLBACK statement may have already aborted it.
            if !connection.is_autocommit() {
                connection
                    .execute_batch(if commit { "COMMIT" } else { "ROLLBACK" })
                    .map_err(|_| driver_error())?;
            }
            connection
                .execute_batch("PRAGMA query_only = OFF;")
                .map_err(|_| driver_error())
        })
        .await
    }
    pub async fn query(&mut self, request: QueryRequest) -> Result<QueryData, StepError> {
        self.blocking(move |connection| query(connection, request))
            .await
    }
}
impl Discard for SqliteLease {
    fn discard(self) {
        self.poison();
        // Drop now closes the slot synchronously.
    }
}
impl Drop for SqliteLease {
    fn drop(&mut self) {
        let _ = self.slot.close(&self.pool);
    }
}
fn bind(value: &FlowValue) -> Result<Value, StepError> {
    Ok(match value.value() {
        FlowValueKind::Null => Value::Null,
        FlowValueKind::Bool(v) => Value::Integer(i64::from(*v)),
        FlowValueKind::Int(v) => match i64::try_from(*v) {
            Ok(v) => Value::Integer(v),
            Err(_) => Value::Text(v.to_string()),
        },
        FlowValueKind::Decimal(v) => Value::Text(v.to_string()),
        FlowValueKind::Timestamp { value, .. } => Value::Text(value.to_rfc3339()),
        FlowValueKind::String(v) => Value::Text(v.clone()),
        FlowValueKind::Bytes(v) => Value::Blob(v.clone()),
        FlowValueKind::Array(_) | FlowValueKind::Object(_) => return Err(type_error()),
    })
}
fn declared_hint(declaration: Option<&str>) -> Option<ColumnType> {
    let declaration = declaration?.to_ascii_uppercase();
    let name = declaration.split(['(', ' ']).next()?;
    match name {
        "BOOL" | "BOOLEAN" => Some(ColumnType::Bool),
        "DECIMAL" | "NUMERIC" => Some(ColumnType::Decimal),
        "TIMESTAMP" | "DATETIME" | "DATE" => Some(ColumnType::Timestamp),
        _ => None,
    }
}
fn query(connection: &mut Connection, request: QueryRequest) -> Result<QueryData, StepError> {
    let parameters = request
        .params
        .iter()
        .map(bind)
        .collect::<Result<Vec<_>, _>>()?;
    let mut statement = connection
        .prepare(&request.sql)
        .map_err(|_| driver_error())?;
    if statement.parameter_count() != parameters.len() {
        return Err(error(
            "SqlParameters",
            "driver parameter count does not match the compiled binding order",
        ));
    }
    let columns = statement.columns().collect::<Vec<_>>();
    let names = columns
        .iter()
        .map(|c| c.name().to_owned())
        .collect::<Vec<_>>();
    unique_columns(&names)?;
    let hints = columns
        .iter()
        .map(|c| {
            request
                .column_types
                .get(c.name())
                .copied()
                .or_else(|| declared_hint(c.decl_type()))
        })
        .collect::<Vec<_>>();
    let mut data = QueryData {
        columns: names,
        rows: vec![],
        affected_rows: 0,
    };
    if data.columns.is_empty() {
        data.affected_rows = statement
            .execute(rusqlite::params_from_iter(parameters))
            .map_err(|_| driver_error())? as u64;
    } else {
        let mut rows = statement
            .query(rusqlite::params_from_iter(parameters))
            .map_err(|_| driver_error())?;
        while let Some(row) = rows.next().map_err(|_| driver_error())? {
            if data.rows.len() >= MAX_ROWS {
                return Err(error(
                    "SqlResultLimit",
                    "SQL result exceeds 10000 rows; add a LIMIT or aggregate",
                ));
            }
            let mut values = Vec::new();
            for (index, hint) in hints.iter().enumerate() {
                let value = match row.get_ref(index).map_err(|_| driver_error())? {
                    ValueRef::Null => FlowValue::null(),
                    ValueRef::Integer(v) => FlowValue::from(v),
                    ValueRef::Real(v) => {
                        // A NUMERIC affinity conversion has already lost precision/scale.
                        if *hint == Some(ColumnType::Decimal) {
                            return Err(type_error());
                        }
                        float(v)?
                    }
                    ValueRef::Text(v) => {
                        FlowValue::from(std::str::from_utf8(v).map_err(|_| type_error())?)
                    }
                    ValueRef::Blob(v) => FlowValue::new(FlowValueKind::Bytes(v.to_vec())),
                };
                values.push(convert(value, *hint)?);
            }
            data.rows.push(values);
        }
        drop(rows);
        if !request.is_query {
            data.affected_rows = connection.changes();
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use common_flow::DirtyResource;
    #[tokio::test]
    async fn database_read_only_enforcement_without_ast_validation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        Connection::open(file.path())
            .unwrap()
            .execute_batch("CREATE TABLE t (id INTEGER);")
            .unwrap();
        let pool = SqlitePool::new(file.path().into());
        let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
        lease
            .dirty_mut()
            .begin(ExecutionMode::ReadOnly, IsolationLevel::Serializable)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET id = 2",
            "DELETE FROM t",
            "CREATE TABLE bad (id INTEGER)",
            "DROP TABLE t",
            "ALTER TABLE t ADD COLUMN bad TEXT",
        ] {
            assert!(lease
                .dirty_mut()
                .query(QueryRequest {
                    sql: sql.into(),
                    params: vec![],
                    column_types: Default::default(),
                    is_query: false
                })
                .await
                .is_err());
        }
        lease.dirty_mut().finish(false).await.unwrap();
        lease.mark_clean();
        drop(lease);
        assert_eq!(pool.snapshot().clean_returns, 1);
    }
    #[tokio::test]
    async fn dirty_drop_is_synchronous_and_never_reuses_the_connection() {
        let file = tempfile::NamedTempFile::new().unwrap();
        Connection::open(file.path())
            .unwrap()
            .execute_batch("CREATE TABLE t (id INTEGER);")
            .unwrap();
        let pool = SqlitePool::new(file.path().into());
        let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
        lease
            .dirty_mut()
            .begin(ExecutionMode::Write, IsolationLevel::Serializable)
            .await
            .unwrap();
        lease
            .dirty_mut()
            .query(QueryRequest {
                sql: "INSERT INTO t VALUES (1)".into(),
                params: vec![],
                column_types: Default::default(),
                is_query: false,
            })
            .await
            .unwrap();
        drop(lease);
        assert_eq!(pool.snapshot().discarded, 1);
        assert_eq!(pool.snapshot().idle, 0);
        assert_eq!(
            Connection::open(file.path())
                .unwrap()
                .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    #[tokio::test]
    async fn cancelling_an_in_flight_worker_keeps_its_lease_dirty_until_discard() {
        use futures::FutureExt;
        let file = tempfile::NamedTempFile::new().unwrap();
        Connection::open(file.path())
            .unwrap()
            .execute_batch("CREATE TABLE t(id INTEGER)")
            .unwrap();
        let pool = SqlitePool::new(file.path().into());
        let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
        lease
            .dirty_mut()
            .begin(ExecutionMode::Write, IsolationLevel::Serializable)
            .await
            .unwrap();
        let slot = lease.dirty_mut().slot.clone();
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let (resume, resume_rx) = std::sync::mpsc::channel();
        let mut operation = Box::pin(lease.dirty_mut().blocking(move |connection| {
            connection
                .execute("INSERT INTO t VALUES(1)", [])
                .map_err(|_| driver_error())?;
            started.send(()).unwrap();
            resume_rx.recv().unwrap();
            // Cancellation already called interrupt while this worker had no active
            // SQLite statement. The progress callback must catch this later SQL.
            let late_query = connection.query_row::<i64, _, _>(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x < 100000) SELECT SUM(x) FROM n",
                [], |row| row.get(0),
            );
            assert!(late_query.is_err(), "poisoned worker continued executing SQL");
            Ok(())
        }));
        // Poll once, then cancel while the blocking task still owns its mutex.
        assert!(operation.as_mut().now_or_never().is_none());
        started_rx.await.unwrap();
        drop(operation);
        assert!(slot.poisoned.load(Ordering::Acquire));
        let discard = std::thread::spawn(move || drop(lease));
        resume.send(()).unwrap();
        discard.join().unwrap();
        assert_eq!(pool.snapshot().discarded, 1);
        assert_eq!(pool.snapshot().clean_returns, 0);
        assert_eq!(pool.snapshot().active, 0);
        assert_eq!(pool.snapshot().idle, 0);
        assert_eq!(
            Connection::open(file.path())
                .unwrap()
                .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn stream_cancel_interrupts_an_enlisted_statement_inside_sqlite() {
        use crate::{
            drivers::DriverPool, DatasourceProfile, SqlDialect, SqlObservation, SqlObserver,
            SqlRuntime, SqlStep, SqlStepDefinition, TransactionAction, TransactionScope,
            TransactionStep, TransactionStepDefinition, WritePolicy,
        };
        use common_flow::{
            compile_flow, execute_flow, FlowDefinition, FlowEvent, FlowSessionEnvironment,
            RunOutcome, StepAction, StepDefinition,
        };
        use futures::{FutureExt, StreamExt};

        #[derive(Default)]
        struct Cleanup(Mutex<Vec<bool>>);
        impl SqlObserver for Cleanup {
            fn observe(&self, record: SqlObservation) {
                if let SqlObservation::Transaction {
                    scope: TransactionScope::Cleanup,
                    prior_failure,
                    ..
                } = record
                {
                    lock(&self.0).push(prior_failure);
                }
            }
        }

        let file = tempfile::NamedTempFile::new().unwrap();
        let mut connection = Connection::open(file.path()).unwrap();
        connection
            .execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY)")
            .unwrap();
        let (entered, entered_rx) = tokio::sync::oneshot::channel();
        let mut entered = Some(entered);
        // SQLite invokes this hook inside the second INSERT, before evaluating
        // its long RETURNING expression. The first INSERT has already succeeded.
        connection
            .update_hook(Some(move |_, _: &str, _: &str, rowid| {
                if rowid == 2 {
                    entered.take().unwrap().send(()).unwrap();
                }
            }))
            .unwrap();
        let profile = DatasourceProfile::sqlite(file.path(), WritePolicy::insert_only(["t"]));
        let DriverPool::Sqlite(pool) = &profile.pool else {
            unreachable!()
        };
        lock(&pool.state).idle.push(connection);
        let cleanup = Arc::new(Cleanup::default());
        let runtime = Arc::new(
            SqlRuntime::new([("main".into(), profile.clone())].into())
                .with_observer(cleanup.clone()),
        );
        let catalog = runtime.catalog();
        let mut flow = FlowDefinition::new("cancel_in_sqlite");
        let begin = TransactionStepDefinition {
            datasource: "main".into(),
            dialect: SqlDialect::Sqlite,
            transaction: "scope".into(),
            action: TransactionAction::Begin,
            mode: ExecutionMode::Write,
            isolation: IsolationLevel::Serializable,
            dry_run: false,
        };
        flow.steps.push(StepDefinition::new(
            "begin",
            StepAction::Domain(Arc::new(TransactionStep::new(begin, catalog.clone()))),
        ));
        let long_insert = "INSERT INTO t VALUES (2) RETURNING (
            WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM r WHERE x < 50000000)
            SELECT SUM(x) FROM r)";
        for (id, sql) in [("one", "INSERT INTO t VALUES (1)"), ("long", long_insert)] {
            let mut d = SqlStepDefinition::new("main", SqlDialect::Sqlite, sql);
            d.transaction = Some("scope".into());
            d.mode = ExecutionMode::Write;
            let step = SqlStep::new(d, catalog.clone());
            flow.steps
                .push(StepDefinition::new(id, StepAction::Domain(Arc::new(step))));
        }
        let plan = compile_flow(&flow, &Default::default()).unwrap();
        let mut stream = execute_flow(
            plan,
            FlowSessionEnvironment {
                hooks: runtime,
                ..Default::default()
            },
        )
        .unwrap();
        loop {
            if matches!(stream.next().await.unwrap(), FlowEvent::StepStarted { step_id } if step_id == "long")
            {
                break;
            }
        }
        assert!(stream.next().now_or_never().is_none());
        let deadline = Duration::from_secs(5);
        tokio::time::timeout(deadline, entered_rx)
            .await
            .unwrap()
            .unwrap();
        let report = tokio::time::timeout(deadline, stream.cancel())
            .await
            .expect("cancel waited for the recursive query");
        assert_eq!(report.outcome, RunOutcome::Cancelled);
        assert!(report.failures.is_empty());
        assert_eq!(*lock(&cleanup.0), [false]);
        assert_eq!(
            profile.pool_snapshot(),
            PoolSnapshot {
                acquired: 1,
                discarded: 1,
                ..Default::default()
            }
        );
        let count = Connection::open(file.path())
            .unwrap()
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn a_cancelled_queued_worker_cannot_write_after_its_lease_is_discarded() {
        use futures::FutureExt;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let file = tempfile::NamedTempFile::new().unwrap();
            Connection::open(file.path())
                .unwrap()
                .execute_batch("CREATE TABLE t(id INTEGER)")
                .unwrap();
            let pool = SqlitePool::new(file.path().into());
            let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
            let (started, started_rx) = tokio::sync::oneshot::channel();
            let (resume, resume_rx) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                resume_rx.recv().unwrap();
            });
            started_rx.await.unwrap();
            assert!(lease
                .dirty_mut()
                .query(QueryRequest {
                    sql: "INSERT INTO t VALUES(1)".into(),
                    params: vec![],
                    column_types: Default::default(),
                    is_query: false
                })
                .now_or_never()
                .is_none());
            drop(lease);
            assert_eq!(pool.snapshot().discarded, 1);
            assert_eq!(pool.snapshot().clean_returns, 0);
            resume.send(()).unwrap();
            blocker.await.unwrap();
            // Drain the single worker queue before inspecting the database.
            tokio::task::spawn_blocking(|| {}).await.unwrap();
            assert_eq!(
                Connection::open(file.path())
                    .unwrap()
                    .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
        });
    }
    #[test]
    fn queued_insert_skips_a_connection_that_rolled_back_before_the_worker_ran() {
        use futures::FutureExt;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let file = tempfile::NamedTempFile::new().unwrap();
            let observer = Connection::open(file.path()).unwrap();
            observer
                .execute_batch("CREATE TABLE t(id INTEGER)")
                .unwrap();
            let pool = SqlitePool::new(file.path().into());
            let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
            lease
                .dirty_mut()
                .begin(ExecutionMode::Write, IsolationLevel::Serializable)
                .await
                .unwrap();
            let slot = lease.dirty_mut().slot.clone();
            let insert = || QueryRequest {
                sql: "INSERT INTO t VALUES (1)".into(),
                params: vec![],
                column_types: Default::default(),
                is_query: false,
            };
            {
                let mut connection = lock(&slot.connection);
                assert!(lease.dirty_mut().query(insert()).now_or_never().is_none());
                assert!(slot.poisoned.load(Ordering::Acquire));
                // Force rollback to win the mutex race. The queued worker gets
                // a live autocommit connection before cleanup can take it away.
                connection
                    .as_mut()
                    .unwrap()
                    .execute_batch("ROLLBACK")
                    .unwrap();
            }
            tokio::task::spawn_blocking(|| {}).await.unwrap(); // drain the single worker queue
            assert_eq!(
                observer
                    .query_row("SELECT COUNT(*) FROM t", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
            assert_eq!(
                lease.dirty_mut().query(insert()).await.err().unwrap().code,
                "SqlDriver"
            );
            assert_eq!(
                lease
                    .dirty_mut()
                    .begin(ExecutionMode::Write, IsolationLevel::Serializable)
                    .await
                    .unwrap_err()
                    .code,
                "SqlDriver"
            );
            assert_eq!(
                lease.dirty_mut().finish(true).await.unwrap_err().code,
                "SqlDriver"
            );
            lease.dirty_mut().finish(false).await.unwrap();
            lease.dirty_mut().finish(false).await.unwrap();
            lease.mark_clean();
            drop(lease);
            assert_eq!(
                pool.snapshot(),
                PoolSnapshot {
                    acquired: 1,
                    discarded: 1,
                    ..Default::default()
                }
            );
        });
    }

    #[tokio::test]
    async fn sqlite_driver_errors_do_not_echo_sensitive_identifiers() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let pool = SqlitePool::new(file.path().into());
        let mut lease = DirtyResource::new_dirty(pool.acquire().await.unwrap());
        let result = lease
            .dirty_mut()
            .query(QueryRequest {
                sql: "SELECT * FROM \"mysql://private-user:private-password@host/db\"".into(),
                params: vec![],
                column_types: Default::default(),
                is_query: true,
            })
            .await;
        let error = result.err().expect("missing table must fail");
        assert_eq!(error.code, "SqlDriver");
        for text in [
            format!("{error:?}"),
            format!("{error}"),
            error.message.to_json().to_string(),
        ] {
            assert!(!text.contains("private-password"));
            assert!(!text.contains("mysql://"));
        }
    }
}
