use super::{lock, value_contains, FinishStatus, PoolState, QueryRequest};
use crate::{
    model::{ExecutionMode, IsolationLevel},
    runtime::{driver_error, error, type_error, PoolSnapshot, SensitiveString},
    values::{convert, decimal, float, timestamp, unique_columns, QueryData, MAX_ROWS},
};
use chrono::{Datelike, Timelike, Utc};
use common_flow::{Discard, FlowValue, FlowValueKind, StepError};
use mysql_async::{consts::ColumnType, prelude::Queryable, Column, Conn, Opts, Params, Value};
use std::sync::{Arc, Mutex};

/// Only standalone Conn::new connections enter this pool. They are never attached
/// to mysql_async::Pool. Removing a dirty lease therefore synchronously detaches
/// it from every possible reuse path, regardless of driver disconnect scheduling.
#[derive(Clone)]
pub(crate) struct MySqlPool {
    secrets: Arc<Vec<SensitiveString>>,
    opts: Option<Opts>,
    state: Arc<Mutex<PoolState<Conn>>>,
}
impl MySqlPool {
    pub fn new(url: SensitiveString) -> Self {
        let opts = Opts::from_url(url.expose()).ok();
        // Driver option validation and credential discovery are independent.
        // A profile unusable for checkout may still contain a real password.
        let mut secrets = std::collections::BTreeSet::new();
        if let Some((_, rest)) = url.expose().split_once("://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            if let Some((userinfo, _)) = authority.rsplit_once('@') {
                secrets.extend(userinfo.splitn(2, ':').map(str::to_owned));
            }
        }
        if let Ok(uri) = url::Url::parse(url.expose()) {
            // Retain the original, URL-normalized and decoded spellings.
            let original = url
                .expose()
                .split('#')
                .next()
                .and_then(|raw| raw.split_once('?'));
            for query in [original.map(|(_, query)| query), uri.query()]
                .into_iter()
                .flatten()
            {
                for ((key, value), pair) in uri
                    .query_pairs()
                    .zip(query.split('&').filter(|s| !s.is_empty()))
                {
                    let lower = key.to_ascii_lowercase();
                    if common_flow::sensitive_name(&key)
                        || common_flow::sensitive_name(&lower)
                        || matches!(
                            lower.as_str(),
                            "user" | "username" | "uid" | "pass" | "password" | "pwd" | "passwd"
                        )
                    {
                        if let Some((_, raw)) = pair.split_once('=') {
                            secrets.insert(raw.to_owned());
                        }
                        secrets.insert(value.into_owned());
                    }
                }
            }
            for part in [Some(uri.username()), uri.password()].into_iter().flatten() {
                secrets.insert(part.to_owned());
                // Userinfo treats '+' and '&' as data, unlike form decoding.
                let encoded = format!("v={}", part.replace('+', "%2B").replace('&', "%26"));
                if let Some((_, decoded)) = url::form_urlencoded::parse(encoded.as_bytes()).next() {
                    secrets.insert(decoded.into_owned());
                }
            }
        }
        if let Some(opts) = &opts {
            secrets.extend(
                [opts.user(), opts.pass()]
                    .into_iter()
                    .flatten()
                    .map(str::to_owned),
            );
        }
        let mut secrets: Vec<_> = secrets
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(SensitiveString::new)
            .collect();
        if !url.expose().is_empty() {
            secrets.push(url);
        }
        Self {
            secrets: Arc::new(secrets),
            opts,
            state: Arc::new(Mutex::new(PoolState::default())),
        }
    }
    pub fn snapshot(&self) -> PoolSnapshot {
        lock(&self.state).snapshot()
    }
    pub fn contains_secret(&self, value: &FlowValue) -> bool {
        self.secrets
            .iter()
            .any(|s| value_contains(value, s.expose()))
    }

    pub async fn acquire(&self) -> Result<MySqlLease, StepError> {
        let connection = loop {
            let idle = lock(&self.state).idle.pop();
            if let Some(mut connection) = idle {
                // The server may have closed an idle session. Check before sending user SQL.
                if connection.ping().await.is_ok() {
                    break connection;
                }
                continue;
            }
            let opts = self.opts.clone().ok_or_else(|| {
                error("SqlConfiguration", "invalid MySQL connection configuration")
            })?;
            let mut connection = Conn::new(opts).await.map_err(|_| driver_error())?;
            // Trusted initialization, never supplied by a flow definition. Explicit
            // UTC avoids interpreting a TIMESTAMP using an unknown session zone.
            connection
                .query_drop("SET time_zone = '+00:00'")
                .await
                .map_err(|_| driver_error())?;
            connection
                .query_drop("SET autocommit = 1")
                .await
                .map_err(|_| driver_error())?;
            break connection;
        };
        lock(&self.state).acquired();
        Ok(MySqlLease {
            connection: Some(connection),
            pool: self.state.clone(),
            in_transaction: false,
            poisoned: false,
        })
    }
}
pub(crate) struct MySqlLease<C = Conn> {
    connection: Option<C>,
    pool: Arc<Mutex<PoolState<C>>>,
    in_transaction: bool,
    poisoned: bool,
}
/// An unfinished command may leave packets on the wire, including when row
/// conversion returns an error. Arm at first I/O, after local parameter encoding.
struct MySqlOperation<'a, C> {
    connection: &'a mut C,
    poisoned: &'a mut bool,
    armed: bool,
}
impl<C> MySqlOperation<'_, C> {
    fn start_io(&mut self) -> &mut C {
        self.armed = true;
        self.connection
    }

    fn complete(mut self) {
        self.armed = false;
    }

    /// A server ERR packet completes the command before a result set opens.
    fn error_before_result(self, err: mysql_async::Error) -> StepError {
        if !err.is_fatal() {
            self.complete();
        }
        driver_error()
    }
}
impl<C> Drop for MySqlOperation<'_, C> {
    fn drop(&mut self) {
        if self.armed {
            *self.poisoned = true;
        }
    }
}
impl<C> MySqlLease<C> {
    fn operation(&mut self) -> Result<MySqlOperation<'_, C>, StepError> {
        if self.poisoned {
            return Err(driver_error());
        }
        Ok(MySqlOperation {
            connection: self.connection.as_mut().ok_or_else(driver_error)?,
            poisoned: &mut self.poisoned,
            armed: false,
        })
    }

    fn discard_connection(&mut self) {
        if let Some(connection) = self.connection.take() {
            lock(&self.pool).discarded();
            drop(connection);
        }
    }

    async fn finish_with(
        &mut self,
        commit: bool,
        send: impl for<'c> FnOnce(
            &'c mut C,
            &'static str,
        ) -> futures::future::BoxFuture<'c, mysql_async::Result<()>>,
    ) -> Result<FinishStatus, StepError> {
        if !commit && self.poisoned {
            self.discard_connection();
            return Ok(FinishStatus::Discarded);
        }
        let mut operation = self.operation()?;
        send(
            operation.start_io(),
            if commit { "COMMIT" } else { "ROLLBACK" },
        )
        .await
        .map_err(|_| driver_error())?;
        operation.complete();
        self.in_transaction = false;
        Ok(FinishStatus::Acknowledged)
    }
}
impl MySqlLease {
    pub async fn begin(
        &mut self,
        mode: ExecutionMode,
        isolation: IsolationLevel,
    ) -> Result<(), StepError> {
        let mut operation = self.operation()?;
        let sql = match isolation {
            IsolationLevel::Serializable => "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            IsolationLevel::ReadCommitted => "SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
            IsolationLevel::RepeatableRead => "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        };
        let connection = operation.start_io();
        let isolation_result = match connection.query_iter(sql).await {
            Ok(result) => result,
            Err(err) => return Err(operation.error_before_result(err)),
        };
        isolation_result
            .drop_result()
            .await
            .map_err(|_| driver_error())?;
        // SET succeeded. A failed START can leave next-transaction settings on the session.
        connection
            .query_drop(if mode == ExecutionMode::ReadOnly {
                "START TRANSACTION READ ONLY"
            } else {
                "START TRANSACTION READ WRITE"
            })
            .await
            .map_err(|_| driver_error())?;
        operation.complete();
        self.in_transaction = true;
        Ok(())
    }
    pub async fn finish(&mut self, commit: bool) -> Result<FinishStatus, StepError> {
        self.finish_with(commit, |connection, sql| connection.query_drop(sql))
            .await
    }
    pub async fn query(&mut self, request: QueryRequest) -> Result<QueryData, StepError> {
        let mut operation = self.operation()?;
        let parameters = request
            .params
            .iter()
            .map(bind)
            .collect::<Result<Vec<_>, _>>()?;
        let connection = operation.start_io();
        let mut result = match connection
            .exec_iter(request.sql.as_str(), Params::Positional(parameters))
            .await
        {
            Ok(result) => result,
            Err(err) => return Err(operation.error_before_result(err)),
        };
        let columns = result
            .columns()
            .map(|columns| columns.to_vec())
            .unwrap_or_default();
        let names = columns
            .iter()
            .map(|column| column.name_str().into_owned())
            .collect::<Vec<_>>();
        unique_columns(&names)?;
        let mut data = QueryData {
            columns: names,
            rows: vec![],
            affected_rows: 0,
        };
        while let Some(row) = result.next().await.map_err(|_| driver_error())? {
            check_row_limit(data.rows.len())?;
            let mut values = Vec::new();
            for (index, column) in columns.iter().enumerate() {
                let raw = row.as_ref(index).ok_or_else(type_error)?;
                let value = normalize(raw, column)?;
                values.push(convert(
                    value,
                    request.column_types.get(&data.columns[index]).copied(),
                )?);
            }
            data.rows.push(values);
        }
        result.drop_result().await.map_err(|_| driver_error())?;
        if !request.is_query {
            data.affected_rows = connection.affected_rows();
        }
        operation.complete();
        Ok(data)
    }
}
impl Discard for MySqlLease {
    fn discard(mut self) {
        self.discard_connection();
    }
}
impl<C> Drop for MySqlLease<C> {
    fn drop(&mut self) {
        if self.in_transaction || self.poisoned {
            self.discard_connection();
        } else if let Some(connection) = self.connection.take() {
            lock(&self.pool).release(connection);
        }
    }
}
fn check_row_limit(rows_read: usize) -> Result<(), StepError> {
    if rows_read >= MAX_ROWS {
        return Err(error(
            "SqlResultLimit",
            "SQL result exceeds 10000 rows; add a LIMIT or aggregate",
        ));
    }
    Ok(())
}
fn bind(value: &FlowValue) -> Result<Value, StepError> {
    Ok(match value.value() {
        FlowValueKind::Null => Value::NULL,
        FlowValueKind::Bool(v) => Value::Int(i64::from(*v)),
        FlowValueKind::Int(v) => {
            if let Ok(v) = i64::try_from(*v) {
                Value::Int(v)
            } else if let Ok(v) = u64::try_from(*v) {
                Value::UInt(v)
            } else {
                Value::Bytes(v.to_string().into_bytes())
            }
        }
        FlowValueKind::Decimal(v) => Value::Bytes(v.to_string().into_bytes()),
        FlowValueKind::String(v) => Value::Bytes(v.as_bytes().to_vec()),
        FlowValueKind::Bytes(v) => Value::Bytes(v.clone()),
        FlowValueKind::Timestamp { value, .. } => {
            let value = value.with_timezone(&Utc);
            let nanos = value.nanosecond();
            if nanos >= 1_000_000_000 || nanos % 1000 != 0 || !(1000..=9999).contains(&value.year())
            {
                return Err(type_error());
            }
            Value::Date(
                value.year() as u16,
                value.month() as u8,
                value.day() as u8,
                value.hour() as u8,
                value.minute() as u8,
                value.second() as u8,
                nanos / 1000,
            )
        }
        FlowValueKind::Array(_) | FlowValueKind::Object(_) => return Err(type_error()),
    })
}
fn normalize(value: &Value, column: &Column) -> Result<FlowValue, StepError> {
    Ok(match value {
        Value::NULL => FlowValue::null(),
        Value::Int(v) => FlowValue::from(*v),
        Value::UInt(v) => FlowValue::from(*v as i128),
        Value::Float(v) => {
            if !v.is_finite() {
                return Err(type_error());
            }
            decimal(&v.to_string())?
        }
        Value::Double(v) => float(*v)?,
        Value::Bytes(v) => match column.column_type() {
            ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => {
                decimal(std::str::from_utf8(v).map_err(|_| type_error())?)?
            }
            ColumnType::MYSQL_TYPE_BIT if column.column_length() == 1 && v.len() == 1 => {
                FlowValue::from(v[0] != 0)
            }
            ColumnType::MYSQL_TYPE_JSON => {
                FlowValue::from(std::str::from_utf8(v).map_err(|_| type_error())?)
            }
            _ if column.character_set() == 63 => FlowValue::new(FlowValueKind::Bytes(v.clone())),
            _ => FlowValue::from(std::str::from_utf8(v).map_err(|_| type_error())?),
        },
        Value::Date(year, month, day, hour, minute, second, microseconds) => timestamp(&format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{microseconds:06}"
        ))?,
        Value::Time(negative, days, hours, minutes, seconds, micros) => FlowValue::from(format!(
            "{}{:02}:{minutes:02}:{seconds:02}.{micros:06}",
            if *negative { "-" } else { "" },
            u64::from(*days) * 24 + u64::from(*hours)
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    fn test_lease<C>(connection: C, in_transaction: bool) -> MySqlLease<C> {
        let pool = Arc::new(Mutex::new(PoolState::default()));
        lock(&pool).acquired();
        MySqlLease {
            connection: Some(connection),
            pool,
            in_transaction,
            poisoned: false,
        }
    }

    fn assert_poisoned_and_discarded(mut lease: MySqlLease<()>) {
        assert!(lease.poisoned);
        assert_eq!(lease.operation().err().unwrap().code, "SqlDriver");
        let pool = lease.pool.clone();
        drop(lease);
        assert_eq!(
            lock(&pool).snapshot(),
            PoolSnapshot {
                acquired: 1,
                discarded: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn cancelling_an_in_flight_command_discards_the_lease() {
        let mut lease = test_lease((), false);
        let query = async {
            let mut operation = lease.operation().unwrap();
            operation.start_io();
            futures::future::pending::<()>().await;
            operation.complete();
        };
        assert!(query.now_or_never().is_none());
        assert_poisoned_and_discarded(lease);
    }

    #[test]
    fn errors_while_reading_rows_discard_the_lease() {
        fn check_undrained(expected: &str, read_row: impl FnOnce() -> Result<(), StepError>) {
            let mut lease = test_lease((), false);
            let read_result = || {
                let mut operation = lease.operation()?;
                operation.start_io();
                read_row()?;
                operation.complete();
                Ok::<_, StepError>(())
            };
            assert_eq!(read_result().unwrap_err().code, expected);
            assert_poisoned_and_discarded(lease);
        }
        check_undrained("SqlProjection", || {
            unique_columns(&["id".into(), "id".into()])
        });
        check_undrained("SqlResultLimit", || check_row_limit(MAX_ROWS));
        check_undrained("SqlType", || {
            convert(FlowValue::from(2_i64), Some(crate::model::ColumnType::Bool)).map(drop)
        });
    }

    #[tokio::test]
    async fn fatal_errors_before_a_result_discard_without_sending_rollback() {
        for err in [
            mysql_async::DriverError::PacketOutOfOrder.into(),
            std::io::Error::from(std::io::ErrorKind::ConnectionReset).into(),
            mysql_async::Error::Other("other driver failure".into()),
            mysql_async::UrlError::Invalid.into(),
        ] {
            let mut lease = test_lease((), true);
            let mut operation = lease.operation().unwrap();
            operation.start_io();
            assert_eq!(operation.error_before_result(err).code, "SqlDriver");
            assert!(lease.poisoned);
            let status = lease
                .finish_with(false, |_, _| {
                    panic!("sent a command on a poisoned connection")
                })
                .await
                .unwrap();
            assert_eq!(status, FinishStatus::Discarded);
            assert_poisoned_and_discarded(lease);
        }
    }

    #[tokio::test]
    async fn server_error_before_a_result_allows_awaited_rollback_and_clean_return() {
        let mut lease = test_lease(Vec::new(), true);
        let pool = lease.pool.clone();
        let mut operation = lease.operation().unwrap();
        operation.start_io();
        let err = operation.error_before_result(
            mysql_async::ServerError {
                code: 1062,
                state: "23000".into(),
                message: "private duplicate key".into(),
            }
            .into(),
        );
        assert_eq!(err.code, "SqlDriver");
        assert!(!err.to_string().contains("private duplicate key"));
        assert!(!lease.poisoned);
        assert!(lease.in_transaction);

        let (ack, response) = tokio::sync::oneshot::channel();
        let mut rollback = Box::pin(lease.finish_with(false, |commands, sql| {
            commands.push(sql);
            Box::pin(async move {
                response.await.unwrap();
                Ok(())
            })
        }));
        assert!(rollback.as_mut().now_or_never().is_none());
        assert_eq!(
            lock(&pool).snapshot(),
            PoolSnapshot {
                acquired: 1,
                active: 1,
                ..Default::default()
            }
        );
        ack.send(()).unwrap();
        assert_eq!(rollback.await.unwrap(), FinishStatus::Acknowledged);
        assert!(!lease.in_transaction);
        drop(lease);
        let pool = lock(&pool);
        assert_eq!(pool.idle[0], ["ROLLBACK"]);
        assert_eq!(
            pool.snapshot(),
            PoolSnapshot {
                acquired: 1,
                clean_returns: 1,
                idle: 1,
                ..Default::default()
            }
        );
    }

    #[tokio::test]
    async fn a_discarded_mysql_lease_only_accepts_rollback_cleanup() {
        let mut lease = MySqlLease {
            connection: None,
            pool: Arc::new(Mutex::new(PoolState::default())),
            in_transaction: true,
            poisoned: true,
        };
        assert_eq!(
            lease
                .begin(ExecutionMode::Write, IsolationLevel::Serializable)
                .await
                .unwrap_err()
                .code,
            "SqlDriver"
        );
        let request = QueryRequest {
            sql: "SELECT ?".into(),
            params: vec![FlowValue::new(FlowValueKind::Array(vec![]))],
            column_types: Default::default(),
            is_query: true,
        };
        assert_eq!(lease.query(request).await.err().unwrap().code, "SqlDriver");
        assert_eq!(lease.finish(true).await.unwrap_err().code, "SqlDriver");
        assert_eq!(lease.finish(false).await.unwrap(), FinishStatus::Discarded);
        assert_eq!(lock(&lease.pool).snapshot(), PoolSnapshot::default());
    }

    #[test]
    fn unsupported_options_do_not_disable_credential_masking() {
        for password in ["503", "%35%30%33"] {
            let pool = MySqlPool::new(SensitiveString::new(format!(
                "mysql://reader:{password}@host.invalid/db?unsupported=1"
            )));
            assert!(pool.opts.is_none());
            assert!(pool.contains_secret(&FlowValue::from(503_i64)));
            assert!(pool.contains_secret(&FlowValue::from("reader")));
            assert!(!pool.contains_secret(&FlowValue::from(502_i64)));
        }
    }

    #[test]
    fn query_credentials_are_remembered_in_raw_and_decoded_forms() {
        for key in [
            "password",
            "passWord",
            "pass%57ord",
            "%70assWord",
            "p%61ss",
            "pwd",
            "Passwd",
            "user",
            "username",
            "uid",
            "access_token",
            "access_toKen",
            "access_to%4Ben",
            "api_KeY",
            "accessToken",
        ] {
            let pool = MySqlPool::new(SensitiveString::new(format!(
                "mysql://reader@host.invalid/db?{key}=%35%30%33&unsupported=1"
            )));
            assert!(pool.opts.is_none());
            assert!(pool.contains_secret(&FlowValue::from(503_i64)), "{key}");
            assert!(pool.contains_secret(&FlowValue::from("%35%30%33")), "{key}");
            assert!(!pool.contains_secret(&FlowValue::from(1_i64)));
        }
    }

    #[test]
    fn credentials_and_binding_precision_are_preserved_without_debug_leaks() {
        let secret = SensitiveString::new("mysql://user:p%40ssword@host/db");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        let pool = MySqlPool::new(secret);
        assert!(pool.contains_secret(&FlowValue::from("p@ssword")));
        let numeric = MySqlPool::new(SensitiveString::new("mysql://user:314159@host/db"));
        assert!(numeric.contains_secret(&FlowValue::from(314159_i64)));
        assert!(numeric.contains_secret(&decimal("314159.00").unwrap()));
        assert!(matches!(
            bind(&FlowValue::from(u64::MAX as i128)).unwrap(),
            Value::UInt(u64::MAX)
        ));
        let decimal = FlowValue::from(
            "123456789012.12340000"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        );
        assert_eq!(
            bind(&decimal).unwrap(),
            Value::Bytes(b"123456789012.12340000".to_vec())
        );
    }
    #[tokio::test]
    async fn mysql_replaces_a_disconnected_idle_session_before_checkout() {
        let Ok(url) = std::env::var("SQL_FLOW_TEST_MYSQL_URL") else {
            eprintln!("MySQL test skipped: SQL_FLOW_TEST_MYSQL_URL is unset");
            return;
        };
        let mut admin = Conn::new(Opts::from_url(&url).unwrap()).await.unwrap();
        let pool = MySqlPool::new(SensitiveString::new(url));
        let lease = pool.acquire().await.unwrap();
        let idle_id = lease.connection.as_ref().unwrap().id();
        drop(lease);
        let reused = pool.acquire().await.unwrap();
        assert_eq!(reused.connection.as_ref().unwrap().id(), idle_id);
        drop(reused);

        admin
            .query_drop(format!("KILL CONNECTION {idle_id}"))
            .await
            .unwrap();
        let mut next = pool.acquire().await.unwrap();
        let conn = next.connection.as_mut().unwrap();
        assert_ne!(conn.id(), idle_id);
        assert_eq!(
            conn.query_first::<u64, _>("SELECT 42").await.unwrap(),
            Some(42)
        );
    }

    #[tokio::test]
    async fn mysql_engine_rejects_writes_in_read_only_transaction_without_ast() {
        let Ok(url) = std::env::var("SQL_FLOW_TEST_MYSQL_URL") else {
            eprintln!("MySQL test skipped: SQL_FLOW_TEST_MYSQL_URL is unset");
            return;
        };
        let pool = MySqlPool::new(SensitiveString::new(url));
        let mut lease = common_flow::DirtyResource::new_dirty(pool.acquire().await.unwrap());
        // Fixture DDL is trusted test setup. A permanent InnoDB table is required:
        // MySQL deliberately permits writes to temporary tables in READ ONLY.
        lease.dirty_mut().connection.as_mut().unwrap().query_drop("CREATE TABLE IF NOT EXISTS sql_flow_engine_ro (id BIGINT PRIMARY KEY) ENGINE=InnoDB").await.unwrap();
        lease
            .dirty_mut()
            .begin(ExecutionMode::ReadOnly, IsolationLevel::Serializable)
            .await
            .unwrap();
        let insert = QueryRequest {
            sql: "INSERT INTO sql_flow_engine_ro VALUES (1)".into(),
            params: vec![],
            column_types: Default::default(),
            is_query: false,
        };
        let err = lease.dirty_mut().query(insert).await.err().unwrap();
        assert_eq!(err.code, "SqlDriver");
        assert!(!lease.dirty_mut().poisoned);
        lease.dirty_mut().finish(false).await.unwrap();
        lease
            .dirty_mut()
            .connection
            .as_mut()
            .unwrap()
            .query_drop("DROP TABLE sql_flow_engine_ro")
            .await
            .unwrap();
        lease.mark_clean();
        drop(lease);
        assert_eq!(
            pool.snapshot(),
            PoolSnapshot {
                acquired: 1,
                clean_returns: 1,
                idle: 1,
                ..Default::default()
            }
        );
    }
    #[test]
    fn mysql_wire_types_normalize_without_precision_loss() {
        let decimal_column = Column::new(ColumnType::MYSQL_TYPE_NEWDECIMAL);
        let decimal_text = "123456789012.12340000";
        let value = normalize(
            &Value::Bytes(decimal_text.as_bytes().to_vec()),
            &decimal_column,
        )
        .unwrap();
        assert!(matches!(value.value(), FlowValueKind::Decimal(_)));
        assert_eq!(value.to_json()["value"], decimal_text);
        assert_eq!(
            normalize(
                &Value::UInt(u64::MAX),
                &Column::new(ColumnType::MYSQL_TYPE_LONGLONG)
            )
            .unwrap(),
            FlowValue::from(u64::MAX as i128)
        );
        assert_eq!(
            normalize(&Value::NULL, &decimal_column).unwrap(),
            FlowValue::null()
        );
        assert_eq!(
            normalize(
                &Value::Bytes(vec![1]),
                &Column::new(ColumnType::MYSQL_TYPE_BIT).with_column_length(1)
            )
            .unwrap(),
            FlowValue::from(true)
        );
        assert_eq!(
            normalize(
                &Value::Bytes(vec![0, 255]),
                &Column::new(ColumnType::MYSQL_TYPE_BLOB).with_character_set(63)
            )
            .unwrap(),
            FlowValue::new(FlowValueKind::Bytes(vec![0, 255]))
        );
        assert_eq!(
            normalize(
                &Value::Bytes(b"hello".to_vec()),
                &Column::new(ColumnType::MYSQL_TYPE_VAR_STRING).with_character_set(45)
            )
            .unwrap(),
            FlowValue::from("hello")
        );
        assert_eq!(
            normalize(
                &Value::Bytes(b"{\"key\":1}".to_vec()),
                &Column::new(ColumnType::MYSQL_TYPE_JSON)
            )
            .unwrap(),
            FlowValue::from("{\"key\":1}")
        );
        let stamp = normalize(
            &Value::Date(2025, 6, 10, 4, 13, 14, 123456),
            &Column::new(ColumnType::MYSQL_TYPE_TIMESTAMP),
        )
        .unwrap();
        assert_eq!(stamp.to_json()["value"], "2025-06-10T04:13:14.123456+00:00");
        for text in ["2016-12-31T23:59:60Z", "2025-06-10T04:13:14.123456001Z"] {
            assert_eq!(bind(&timestamp(text).unwrap()).unwrap_err().code, "SqlType");
        }
        assert!(normalize(
            &Value::Date(0, 0, 0, 0, 0, 0, 0),
            &Column::new(ColumnType::MYSQL_TYPE_DATE)
        )
        .is_err());
        for value in [
            Value::Double(f64::NAN),
            Value::Double(f64::INFINITY),
            Value::Float(f32::NEG_INFINITY),
        ] {
            assert_eq!(
                normalize(&value, &Column::new(ColumnType::MYSQL_TYPE_DOUBLE))
                    .unwrap_err()
                    .code,
                "SqlType"
            );
        }
    }

    #[tokio::test]
    async fn mysql_connection_errors_never_format_the_url_or_credentials() {
        let pool = MySqlPool::new(SensitiveString::new(
            "mysql://private-user:private-password@host/db?invalid=private-token",
        ));
        let error = pool
            .acquire()
            .await
            .err()
            .expect("invalid URL must fail before networking");
        assert_eq!(error.code, "SqlConfiguration");
        for text in [
            format!("{error:?}"),
            format!("{error}"),
            error.message.to_json().to_string(),
        ] {
            for secret in [
                "private-user",
                "private-password",
                "private-token",
                "mysql://",
            ] {
                assert!(!text.contains(secret));
            }
        }
    }

    #[test]
    fn mysql_secrets_retain_original_normalized_and_decoded_userinfo_spellings() {
        let pool = MySqlPool::new(SensitiveString::new(
            "mysql://reader:pw%40one:two@host.invalid/db?unsupported=1",
        ));
        for spelling in ["reader", "pw%40one:two", "pw%40one%3Atwo", "pw@one:two"] {
            assert!(
                pool.contains_secret(&FlowValue::from(spelling)),
                "expected secret spelling to match: {spelling}"
            );
        }
        assert!(!pool.contains_secret(&FlowValue::from("host.invalid")));
    }
}
