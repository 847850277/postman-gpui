mod mysql;
mod sqlite;

use crate::{
    model::{ColumnType, ExecutionMode, IsolationLevel},
    runtime::{PoolSnapshot, SensitiveString},
    values::QueryData,
};
use common_flow::{Discard, FlowValue, StepError};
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
}
impl DriverPool {
    pub fn sqlite(path: PathBuf) -> Self {
        Self::Sqlite(sqlite::SqlitePool::new(path))
    }
    pub fn mysql(url: SensitiveString) -> Self {
        Self::MySql(mysql::MySqlPool::new(url))
    }
    pub fn contains_secret(&self, value: &FlowValue) -> bool {
        match self {
            Self::Sqlite(_) => false,
            Self::MySql(p) => p.contains_secret(value),
        }
    }
    pub fn snapshot(&self) -> PoolSnapshot {
        match self {
            Self::Sqlite(p) => p.snapshot(),
            Self::MySql(p) => p.snapshot(),
        }
    }
    pub async fn acquire(&self) -> Result<Lease, StepError> {
        match self {
            Self::Sqlite(p) => p.acquire().await.map(Lease::Sqlite),
            Self::MySql(p) => p.acquire().await.map(Lease::MySql),
        }
    }
}
pub(crate) struct QueryRequest {
    pub sql: String,
    pub params: Vec<FlowValue>,
    pub column_types: BTreeMap<String, ColumnType>,
    pub is_query: bool,
}
pub(crate) enum Lease {
    Sqlite(sqlite::SqliteLease),
    MySql(mysql::MySqlLease),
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
        }
    }
    pub async fn finish(&mut self, commit: bool) -> Result<(), StepError> {
        match self {
            Self::Sqlite(v) => v.finish(commit).await,
            Self::MySql(v) => v.finish(commit).await,
        }
    }
    pub async fn query(&mut self, request: QueryRequest) -> Result<QueryData, StepError> {
        match self {
            Self::Sqlite(v) => v.query(request).await,
            Self::MySql(v) => v.query(request).await,
        }
    }
}
impl Discard for Lease {
    fn discard(self) {
        match self {
            Self::Sqlite(v) => v.discard(),
            Self::MySql(v) => v.discard(),
        }
    }
}
