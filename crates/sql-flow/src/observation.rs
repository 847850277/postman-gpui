//! Optional, value-free SQL evidence in execution order. A record never borrows
//! a statement, identifier, diagnostic, binding or database value.

use crate::{ExecutionMode, Predicate, Projection, SqlAssertion, SqlDialect, TransactionAction};
use common_flow::{FlowValue, FlowValueKind};
use std::sync::Arc;

/// The outer operation accepted by the SQL validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlOperation {
    Select,
    Values,
    Insert,
    Update,
    Delete,
}

impl SqlOperation {
    pub(crate) fn is_query(self) -> bool {
        matches!(self, Self::Select | Self::Values)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssertionFailure {
    UnavailableInput,
    SqlProjection,
    SqlType,
    SqlAssertion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionScope {
    Explicit,
    /// A single statement wrapped in a read-only or dry-run transaction.
    Statement,
    /// Run finish, including explicit cancellation.
    Cleanup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionOutcome {
    Began,
    Committed,
    RolledBack,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlObservation {
    Statement {
        dialect: SqlDialect,
        operation: SqlOperation,
        mode: ExecutionMode,
        dry_run: bool,
        /// Bound positions, including repeated markers, excluding expectations.
        parameter_count: u64,
    },
    /// Emitted before assertions, only for public results.
    Result {
        row_count: u64,
        affected_rows: u64,
        column_count: u64,
    },
    Assertion {
        index: u64,
        projection: &'static str,
        predicate: Predicate,
        expected_type: Option<&'static str>,
        actual_type: Option<&'static str>,
        /// None means the predicate was evaluated and passed.
        failure: Option<AssertionFailure>,
    },
    Transaction {
        dialect: SqlDialect,
        mode: ExecutionMode,
        dry_run: bool,
        scope: TransactionScope,
        requested: TransactionAction,
        outcome: TransactionOutcome,
        prior_failure: bool,
    },
}

/// Called synchronously in the polling task. Return promptly and do not panic.
/// The host controls retention, including any limit on recorded assertions.
pub trait SqlObserver: Send + Sync {
    fn observe(&self, observation: SqlObservation);
}

#[derive(Clone, Default)]
pub(crate) struct Observers(Vec<Arc<dyn SqlObserver>>);

impl Observers {
    pub fn add(&mut self, observer: Arc<dyn SqlObserver>) {
        self.0.push(observer);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn emit(&self, record: SqlObservation) {
        for observer in &self.0 {
            observer.observe(record);
        }
    }

    pub fn assertion(
        &self,
        index: usize,
        assertion: &SqlAssertion,
        expected: Option<&FlowValue>,
        actual: Option<&FlowValue>,
        failure: Option<AssertionFailure>,
    ) {
        if self.is_empty() {
            return;
        }
        self.emit(SqlObservation::Assertion {
            index: index as u64,
            projection: match assertion.actual {
                Projection::Rows => "rows",
                Projection::FirstRow => "first_row",
                Projection::Scalar => "scalar",
                Projection::RowCount => "row_count",
                Projection::AffectedRows => "affected_rows",
                Projection::Row { .. } => "row",
                Projection::Column { .. } => "column",
                Projection::Cell { .. } => "cell",
            },
            predicate: assertion.predicate,
            expected_type: expected.map(value_type),
            actual_type: actual.map(value_type),
            failure,
        });
    }
}

fn value_type(value: &FlowValue) -> &'static str {
    match value.value() {
        FlowValueKind::Null => "null",
        FlowValueKind::Bool(_) => "boolean",
        FlowValueKind::Int(_) => "integer",
        FlowValueKind::Decimal(_) => "decimal",
        FlowValueKind::String(_) => "string",
        FlowValueKind::Bytes(_) => "bytes",
        FlowValueKind::Array(_) => "array",
        FlowValueKind::Object(_) => "object",
        FlowValueKind::Timestamp { .. } => "timestamp",
    }
}
