mod mysql;
mod postgres;
mod sqlite;

use crate::{
    model::{ColumnType, ExecutionMode, IsolationLevel},
    runtime::{PoolSnapshot, SensitiveString},
    values::QueryData,
};
use common_flow::{Discard, FlowValue, FlowValueKind, StepError};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Cleanup must be non-panicking even during unwinding.
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn value_contains(value: &FlowValue, secret: &str) -> bool {
    match value.value() {
        FlowValueKind::String(text) => text.contains(secret),
        FlowValueKind::Bytes(bytes) => bytes
            .windows(secret.len())
            .any(|part| part == secret.as_bytes()),
        FlowValueKind::Array(values) => values.iter().any(|v| value_contains(v, secret)),
        FlowValueKind::Object(values) => values
            .iter()
            .any(|(name, v)| name.contains(secret) || value_contains(v, secret)),
        FlowValueKind::Int(n) => n.to_string().contains(secret),
        FlowValueKind::Decimal(n) => n.to_string().contains(secret),
        FlowValueKind::Bool(b) => b.to_string().contains(secret),
        FlowValueKind::Timestamp { value, timezone } => {
            value.to_rfc3339().contains(secret)
                || timezone.as_ref().is_some_and(|zone| zone.contains(secret))
        }
        FlowValueKind::Null => false,
    }
}
pub(crate) struct PoolState<T> {
    idle: Vec<T>,
    stats: PoolSnapshot,
}
impl<T> Default for PoolState<T> {
    fn default() -> Self {
        Self {
            idle: vec![],
            stats: PoolSnapshot::default(),
        }
    }
}
impl<T> PoolState<T> {
    fn snapshot(&self) -> PoolSnapshot {
        PoolSnapshot {
            idle: self.idle.len(),
            ..self.stats
        }
    }
    fn acquired(&mut self) {
        self.stats.acquired += 1;
        self.stats.active += 1;
    }
    fn discarded(&mut self) {
        self.stats.discarded += 1;
        self.stats.active -= 1;
    }
    fn release(&mut self, value: T) {
        self.stats.clean_returns += 1;
        self.stats.active -= 1;
        if self.idle.len() < 4 {
            self.idle.push(value);
        }
    }
}
#[derive(Clone)]
pub(crate) enum DriverPool {
    Sqlite(sqlite::SqlitePool),
    MySql(mysql::MySqlPool),
    Postgres(postgres::PostgresPool),
}
impl DriverPool {
    pub fn sqlite(path: PathBuf) -> Self {
        Self::Sqlite(sqlite::SqlitePool::new(path))
    }
    pub fn mysql(url: SensitiveString) -> Self {
        Self::MySql(mysql::MySqlPool::new(url))
    }
    pub fn postgres(url: SensitiveString) -> Result<Self, StepError> {
        postgres::PostgresPool::new(url).map(Self::Postgres)
    }
    pub fn contains_secret(&self, value: &FlowValue) -> bool {
        match self {
            Self::Sqlite(_) => false,
            Self::MySql(p) => p.contains_secret(value),
            Self::Postgres(p) => p.contains_secret(value),
        }
    }
    pub fn snapshot(&self) -> PoolSnapshot {
        match self {
            Self::Sqlite(p) => p.snapshot(),
            Self::MySql(p) => p.snapshot(),
            Self::Postgres(p) => p.snapshot(),
        }
    }
    pub async fn acquire(&self) -> Result<Lease, StepError> {
        match self {
            Self::Sqlite(p) => p.acquire().await.map(Lease::Sqlite),
            Self::MySql(p) => p.acquire().await.map(Lease::MySql),
            Self::Postgres(p) => p.acquire().await.map(Lease::Postgres),
        }
    }
}
pub(crate) struct QueryRequest {
    pub sql: String,
    pub params: Vec<FlowValue>,
    pub column_types: BTreeMap<String, ColumnType>,
    pub is_query: bool,
}
/// Only an acknowledged command permits the runtime to report completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishStatus {
    Acknowledged,
    Discarded,
}

pub(crate) enum Lease {
    Sqlite(sqlite::SqliteLease),
    MySql(mysql::MySqlLease),
    Postgres(postgres::PostgresLease),
}
impl Lease {
    pub async fn begin(
        &mut self,
        mode: ExecutionMode,
        isolation: IsolationLevel,
    ) -> Result<(), StepError> {
        match self {
            Self::Sqlite(v) => v.begin(mode, isolation).await,
            Self::MySql(v) => v.begin(mode, isolation).await,
            Self::Postgres(v) => v.begin(mode, isolation).await,
        }
    }
    pub async fn finish(&mut self, commit: bool) -> Result<FinishStatus, StepError> {
        match self {
            Self::Sqlite(v) => v.finish(commit).await.map(|()| FinishStatus::Acknowledged),
            Self::MySql(v) => v.finish(commit).await,
            Self::Postgres(v) => v.finish(commit).await,
        }
    }
    pub async fn query(&mut self, request: QueryRequest) -> Result<QueryData, StepError> {
        match self {
            Self::Sqlite(v) => v.query(request).await,
            Self::MySql(v) => v.query(request).await,
            Self::Postgres(v) => v.query(request).await,
        }
    }
}
impl Discard for Lease {
    fn discard(self) {
        match self {
            Self::Sqlite(v) => v.discard(),
            Self::MySql(v) => v.discard(),
            Self::Postgres(v) => v.discard(),
        }
    }
}
