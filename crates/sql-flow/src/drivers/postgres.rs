mod codec;

use super::{lock, value_contains, FinishStatus, PoolState, QueryRequest};
use crate::{
    model::{ExecutionMode, IsolationLevel},
    runtime::{driver_error, error, PoolSnapshot, SensitiveString},
    values::{convert, unique_columns, QueryData, MAX_ROWS},
};
use common_flow::{Discard, FlowValue, StepError};
use futures::{future::poll_fn, TryStreamExt};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use tokio::task::JoinHandle;
use tokio_postgres::{
    config::{SslMode, SslNegotiation},
    Client, Config,
};
use tokio_postgres_rustls::MakeRustlsConnect;

#[derive(Clone)]
pub(crate) struct PostgresPool {
    config: Arc<Config>,
    secrets: Arc<Vec<SensitiveString>>,
    state: Arc<Mutex<PoolState<Session>>>,
}

fn configuration_error() -> StepError {
    error(
        "SqlConfiguration",
        "invalid PostgreSQL connection configuration",
    )
}

impl PostgresPool {
    pub fn new(url: SensitiveString) -> Result<Self, StepError> {
        let raw = url.expose();
        let uri = url::Url::parse(raw).map_err(|_| configuration_error())?;
        let mut options = BTreeSet::new();
        if !matches!(uri.scheme(), "postgres" | "postgresql")
            || uri.host().is_none()
            || uri.fragment().is_some()
            || raw.chars().any(char::is_whitespace)
            || raw.chars().any(char::is_control)
            || raw.matches('@').count() > 1
            || uri.path().contains('@')
            || uri.query().is_some_and(|query| query.contains('@'))
            || uri.host_str().is_some_and(|host| host.contains('%'))
            || raw.match_indices('%').any(|(i, _)| {
                !raw.as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            })
            || uri.port() == Some(0)
            || uri.query_pairs().any(|(key, _)| !options.insert(key))
        {
            return Err(configuration_error());
        }
        // Use the driver's parser at profile load time too. In particular,
        // reject unknown URL options before an earlier HTTP step can run.
        let config: Config = raw.parse().map_err(|_| configuration_error())?;
        if config.get_ssl_negotiation() == SslNegotiation::Direct
            && config.get_ssl_mode() != SslMode::Require
        {
            return Err(configuration_error());
        }
        // Require an unambiguous TCP endpoint. Alternate hosts in query
        // options must not redirect a validated URL to another server.
        if config.get_hosts().len() != 1
            || !config.get_hostaddrs().is_empty()
            || config.get_ports().len() > 1
            || config.get_ports().contains(&0)
            || (options.contains("user") && !uri.username().is_empty())
            || (options.contains("password") && uri.password().is_some())
        {
            return Err(configuration_error());
        }
        // Url normalizes userinfo (e.g. a literal ':' in a password becomes
        // '%3A'). Retain the spelling in the host file as well as the URL
        // representation and the driver's decoded credentials.
        let mut secrets = BTreeSet::new();
        if let Some((userinfo, _)) = raw
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
        {
            secrets.extend(userinfo.splitn(2, ':'));
        }
        for query in [raw.split_once('?').map(|(_, q)| q), uri.query()]
            .into_iter()
            .flatten()
        {
            for ((key, _), pair) in uri
                .query_pairs()
                .zip(query.split('&').filter(|s| !s.is_empty()))
            {
                if matches!(key.as_ref(), "user" | "password") {
                    if let Some((_, value)) = pair.split_once('=') {
                        secrets.insert(value);
                    }
                }
            }
        }
        secrets.insert(uri.username());
        secrets.extend(uri.password());
        secrets.extend(config.get_user());
        secrets.extend(
            config
                .get_password()
                .map(std::str::from_utf8)
                .transpose()
                .map_err(|_| configuration_error())?,
        );
        let mut secrets = secrets
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(SensitiveString::new)
            .collect::<Vec<_>>();
        secrets.push(url);
        Ok(Self {
            config: Arc::new(config),
            secrets: Arc::new(secrets),
            state: Arc::new(Mutex::new(PoolState::default())),
        })
    }

    pub fn contains_secret(&self, value: &FlowValue) -> bool {
        self.secrets
            .iter()
            .any(|s| value_contains(value, s.expose()))
    }

    pub fn snapshot(&self) -> PoolSnapshot {
        lock(&self.state).snapshot()
    }

    pub async fn acquire(&self) -> Result<PostgresLease, StepError> {
        let session = loop {
            let idle = lock(&self.state).idle.pop();
            let Some(session) = idle else {
                break Session::connect(&self.config).await?;
            };
            if !session.client.is_closed() && session.client.check_connection().await.is_ok() {
                break session;
            }
        };
        lock(&self.state).acquired();
        Ok(PostgresLease {
            session: Some(session),
            pool: self.state.clone(),
            in_transaction: false,
            poisoned: false,
        })
    }
}

// The client and the task driving its socket always travel together. Dropping
// just the client would leave the task draining an abandoned query.
struct Session {
    client: Client,
    task: JoinHandle<()>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Session {
    async fn connect(config: &Config) -> Result<Self, StepError> {
        // Select ring locally even if an embedding application uses another provider.
        let mut tls = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .map_err(|_| configuration_error())?
        .with_root_certificates(rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        })
        .with_no_client_auth();
        if config.get_ssl_negotiation() == SslNegotiation::Direct {
            tls.alpn_protocols.push(b"postgresql".to_vec());
        }
        let (client, mut connection) = config
            .connect(MakeRustlsConnect::new(tls))
            .await
            .map_err(|_| driver_error())?;
        let task = tokio::spawn(async move {
            // Consume notices here instead of logging server-supplied messages.
            while let Some(Ok(_)) = poll_fn(|cx| connection.poll_message(cx)).await {}
        });
        let session = Self { client, task };
        session
            .client
            .batch_execute("SET TIME ZONE 'UTC'; SET standard_conforming_strings = on")
            .await
            .map_err(|_| driver_error())?;
        Ok(session)
    }
}

pub(crate) struct PostgresLease {
    session: Option<Session>,
    pool: Arc<Mutex<PoolState<Session>>>,
    in_transaction: bool,
    poisoned: bool,
}

impl PostgresLease {
    // Stay poisoned across each await, including prepare and row decoding.
    // An early return cannot enqueue another command on a half-read stream.
    fn start(&mut self) -> Result<&Client, StepError> {
        if self.poisoned {
            return Err(driver_error());
        }
        self.poisoned = true;
        Ok(&self.session.as_ref().ok_or_else(driver_error)?.client)
    }

    pub async fn begin(
        &mut self,
        mode: ExecutionMode,
        isolation: IsolationLevel,
    ) -> Result<(), StepError> {
        let isolation = match isolation {
            IsolationLevel::Serializable => "SERIALIZABLE",
            IsolationLevel::RepeatableRead => "REPEATABLE READ",
            IsolationLevel::ReadCommitted => "READ COMMITTED",
        };
        let access = match mode {
            ExecutionMode::ReadOnly => "READ ONLY",
            ExecutionMode::Write => "READ WRITE",
        };
        self.start()?
            .batch_execute(&format!("BEGIN ISOLATION LEVEL {isolation} {access}"))
            .await
            .map_err(|_| driver_error())?;
        self.in_transaction = true;
        self.poisoned = false;
        Ok(())
    }

    pub async fn finish(&mut self, commit: bool) -> Result<FinishStatus, StepError> {
        if !commit && self.poisoned {
            self.discard_session();
            return Ok(FinishStatus::Discarded);
        }
        self.start()?
            .batch_execute(if commit { "COMMIT" } else { "ROLLBACK" })
            .await
            .map_err(|_| driver_error())?;
        self.in_transaction = false;
        self.poisoned = false;
        Ok(FinishStatus::Acknowledged)
    }

    pub async fn query(&mut self, request: QueryRequest) -> Result<QueryData, StepError> {
        let client = self.start()?;
        let statement = client
            .prepare(&request.sql)
            .await
            .map_err(|_| driver_error())?;
        if statement.params().len() != request.params.len() {
            return Err(error(
                "SqlParameters",
                "driver parameter count does not match the compiled order",
            ));
        }
        let params = request
            .params
            .iter()
            .zip(statement.params())
            .map(|(value, ty)| codec::bind(value, ty))
            .collect::<Result<Vec<_>, _>>()?;
        let columns = statement
            .columns()
            .iter()
            .map(|column| column.name().to_owned())
            .collect::<Vec<_>>();
        unique_columns(&columns)?;
        let mut data = QueryData {
            columns,
            rows: vec![],
            affected_rows: 0,
        };
        let stream = match client.query_raw(&statement, &params).await {
            Ok(stream) => stream,
            Err(err) => {
                // A server error before opening the stream permits ROLLBACK.
                self.poisoned = err.as_db_error().is_none();
                return Err(driver_error());
            }
        };
        tokio::pin!(stream);
        while let Some(row) = stream.try_next().await.map_err(|_| driver_error())? {
            if data.rows.len() >= MAX_ROWS {
                return Err(error(
                    "SqlResultLimit",
                    "SQL result exceeds 10000 rows; add a LIMIT or aggregate",
                ));
            }
            let mut values = Vec::with_capacity(data.columns.len());
            for (index, name) in data.columns.iter().enumerate() {
                let value = codec::decode(&row, index)?;
                values.push(convert(value, request.column_types.get(name).copied())?);
            }
            data.rows.push(values);
        }
        if !request.is_query {
            data.affected_rows = stream.rows_affected().ok_or_else(driver_error)?;
        }
        self.poisoned = false;
        Ok(data)
    }

    fn discard_session(&mut self) {
        if self.session.take().is_some() {
            lock(&self.pool).discarded();
        }
    }
}
impl Discard for PostgresLease {
    fn discard(mut self) {
        self.discard_session();
    }
}
impl Drop for PostgresLease {
    fn drop(&mut self) {
        if self.in_transaction || self.poisoned {
            self.discard_session();
        } else if let Some(session) = self.session.take() {
            lock(&self.pool).release(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_postgres::error::SqlState;

    #[tokio::test]
    async fn poisoned_finish_cannot_confirm_a_rollback() {
        let mut lease = PostgresLease {
            session: None,
            pool: Arc::new(Mutex::new(PoolState::default())),
            in_transaction: true,
            poisoned: true,
        };
        assert_eq!(lease.finish(true).await.unwrap_err().code, "SqlDriver");
        assert_eq!(lease.finish(false).await.unwrap(), FinishStatus::Discarded);
        assert_eq!(lock(&lease.pool).snapshot(), PoolSnapshot::default());
    }

    #[test]
    fn masks_original_normalized_and_decoded_userinfo() {
        let pool = PostgresPool::new(SensitiveString::new(
            "postgresql://r%40le=one:pw%40one:two@host/db",
        ))
        .unwrap();
        for echo in [
            "r%40le=one",
            "r%40le%3Done",
            "r@le=one",
            "pw%40one:two",
            "pw%40one%3Atwo",
            "pw@one:two",
        ] {
            assert!(pool.contains_secret(&FlowValue::from(echo)));
        }
        assert!(!pool.contains_secret(&FlowValue::from("public")));
    }

    #[test]
    fn validates_urls_offline_and_recognizes_credential_echoes() {
        for raw in [
            "postgres://reader:%33%31%34%31%35%39@host/db?sslmode=require",
            "postgresql://host/db?user=reader&password=%33%31%34%31%35%39&sslmode=require",
        ] {
            let pool = PostgresPool::new(SensitiveString::new(raw)).unwrap();
            assert_eq!(pool.config.get_ssl_mode(), SslMode::Require);
            for echo in [
                FlowValue::from(raw),
                FlowValue::from("reader"),
                FlowValue::from("%33%31%34%31%35%39"),
                FlowValue::from(314159_i64),
                FlowValue::from("prefix:314159"),
            ] {
                assert!(pool.contains_secret(&echo));
            }
            assert!(!pool.contains_secret(&FlowValue::from("public")));
            assert_eq!(pool.snapshot().acquired, 0);
        }
        for raw in [
            "mysql://user:private@host/db",
            "postgres:///db",
            "postgres://host/db#private",
            "postgres://host:0/db",
            "postgres://host/db?sslmode=require&sslmode=disable",
            "postgres://host/db?sslmode=invalid",
            "postgres://host/db?sslnegotiation=direct",
            "postgres://host/db?sslnegotiation=direct&sslmode=prefer",
            "postgres://host/db?sslnegotiation=direct&sslmode=disable",
            "postgres://user:priv%ate@host/db",
            "postgres://host/db?secret=private",
            "postgres://host/db?host=other",
            "postgres://host/db?sslmode=require&user=role@other",
            "postgres://%2Ftmp/db?sslmode=require",
        ] {
            let err = PostgresPool::new(SensitiveString::new(raw)).err().unwrap();
            assert!(!format!("{err:?}").contains("priv"));
        }
    }

    #[tokio::test]
    async fn direct_tls_advertises_postgresql_alpn_in_client_hello() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "postgres://role@{}/db?sslmode=require&sslnegotiation=direct",
            listener.local_addr().unwrap()
        );
        let pool = PostgresPool::new(SensitiveString::new(url)).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut acceptor = rustls::server::Acceptor::default();
            let mut buf = [0; 1024];
            let accepted = loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                acceptor.read_tls(&mut &buf[..n]).unwrap();
                if let Some(hello) = acceptor.accept().unwrap() {
                    break hello;
                }
            };
            let hello = accepted.client_hello();
            assert!(hello.alpn().unwrap().eq([b"postgresql".as_slice()]));
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let ((), result) = tokio::join!(server, pool.acquire());
            // The fixture closes after ClientHello, before authentication.
            assert!(result.is_err());
            assert_eq!(pool.snapshot().acquired, 0);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn required_tls_never_sends_plaintext_after_a_server_refusal() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "postgres://role:private-canary@{}/db?sslmode=require",
            listener.local_addr().unwrap()
        );
        let pool = PostgresPool::new(SensitiveString::new(url)).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 8];
            socket.read_exact(&mut request).await.unwrap();
            // PostgreSQL SSLRequest, followed by the server's "no TLS" reply.
            assert_eq!(request, [0, 0, 0, 8, 4, 210, 22, 47]);
            socket.write_all(b"N").await.unwrap();
            let mut next = [0_u8; 1];
            assert_eq!(socket.read(&mut next).await.unwrap(), 0);
        };
        let connect = async {
            let err = pool.acquire().await.err().expect("TLS is mandatory");
            assert!(!format!("{err:?}").contains("canary"));
            assert_eq!(pool.snapshot().acquired, 0);
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, connect);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn postgres_enforces_read_only_and_isolation_without_the_compiler() {
        if std::env::var_os("SQL_FLOW_TEST_POSTGRES_URL").is_none() {
            eprintln!("PostgreSQL driver test skipped: set SQL_FLOW_TEST_POSTGRES_URL to an isolated test database");
            return;
        }
        let pool =
            PostgresPool::new(SensitiveString::from_env("SQL_FLOW_TEST_POSTGRES_URL").unwrap())
                .unwrap();
        let mut lease = pool.acquire().await.unwrap();
        let table = format!("sql_flow_read_only_{}", std::process::id());
        lease
            .session
            .as_ref()
            .unwrap()
            .client
            .batch_execute(&format!("CREATE TABLE {table} (id INT)"))
            .await
            .unwrap();
        for (isolation, expected) in [
            (IsolationLevel::Serializable, "serializable"),
            (IsolationLevel::RepeatableRead, "repeatable read"),
            (IsolationLevel::ReadCommitted, "read committed"),
        ] {
            lease
                .begin(ExecutionMode::ReadOnly, isolation)
                .await
                .unwrap();
            let client = &lease.session.as_ref().unwrap().client;
            let row = client
                .query_one("SHOW transaction_isolation", &[])
                .await
                .unwrap();
            assert_eq!(row.get::<_, String>(0), expected);
            let err = client
                .batch_execute(&format!("INSERT INTO {table} VALUES(1)"))
                .await
                .unwrap_err();
            assert_eq!(err.code(), Some(&SqlState::READ_ONLY_SQL_TRANSACTION));
            lease.finish(false).await.unwrap();
        }
        lease
            .session
            .as_ref()
            .unwrap()
            .client
            .batch_execute(&format!("DROP TABLE {table}"))
            .await
            .unwrap();
        drop(lease);
        assert_eq!(pool.snapshot().clean_returns, 1);
        // An interrupted request is never safe to reuse, even outside a transaction.
        let mut lease = pool.acquire().await.unwrap();
        let request = QueryRequest {
            sql: "SELECT pg_sleep(5)".into(),
            params: vec![],
            column_types: Default::default(),
            is_query: true,
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), lease.query(request))
                .await
                .is_err()
        );
        drop(lease);
        let after = pool.snapshot();
        assert_eq!((after.active, after.discarded, after.idle), (0, 1, 0));
    }
}
