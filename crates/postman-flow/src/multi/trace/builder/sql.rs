//! The SQL executor runs between StepStarted and the first output/failure.
//! Run-finish cleanup belongs to the root even when cancellation left a
//! child frame open. No driver text, names or execution values reach here.
use super::*;
use sql_flow::{
    AssertionFailure, ExecutionMode, Predicate, SqlDialect, SqlObservation, SqlOperation,
    TransactionAction, TransactionOutcome, TransactionScope,
};

impl Recorder {
    pub(super) fn sql(
        &mut self,
        record: SqlObservation,
        frame: &mut Frame<'_>,
        root: Option<SpanId>,
        private: bool,
    ) {
        use Attribute as A;
        let id = frame.span;
        match record {
            SqlObservation::Statement {
                dialect,
                operation,
                mode,
                dry_run,
                parameter_count,
            } => {
                self.attribute(id, A::DbSystemName(system(dialect)));
                self.attribute(
                    id,
                    A::DbOperationName(match operation {
                        SqlOperation::Select => "SELECT",
                        SqlOperation::Values => "VALUES",
                        SqlOperation::Insert => "INSERT",
                        SqlOperation::Update => "UPDATE",
                        SqlOperation::Delete => "DELETE",
                    }),
                );
                self.attribute(id, A::SqlMode(mode_name(mode)));
                self.attribute(id, A::SqlDryRun(dry_run));
                self.attribute(id, A::SqlParameterCount(parameter_count));
            }
            SqlObservation::Result {
                row_count,
                affected_rows,
                column_count,
            } => {
                if !private {
                    frame.suppress_previews = false;
                    self.attribute(id, A::SqlRowCount(row_count));
                    self.attribute(id, A::SqlAffectedRows(affected_rows));
                    self.attribute(id, A::SqlColumnCount(column_count));
                }
            }
            SqlObservation::Assertion {
                index,
                projection,
                predicate,
                expected_type,
                actual_type,
                failure,
            } => {
                let mut attrs = vec![
                    A::AssertionIndex(index),
                    A::AssertionProjection(projection),
                    A::AssertionPredicate(match predicate {
                        Predicate::Eq => "eq",
                        Predicate::Ne => "ne",
                        Predicate::Gt => "gt",
                        Predicate::Gte => "gte",
                        Predicate::Lt => "lt",
                        Predicate::Lte => "lte",
                    }),
                    A::AssertionOutcome(if failure.is_none() {
                        "passed"
                    } else {
                        "failed"
                    }),
                ];
                if let Some(failure) = failure {
                    attrs.push(A::ErrorCategory(match failure {
                        AssertionFailure::SqlAssertion => "sql_assertion",
                        AssertionFailure::SqlProjection => "sql_projection",
                        AssertionFailure::SqlType => "sql_type",
                        AssertionFailure::UnavailableInput => "unavailable_input",
                    }));
                }
                if !private {
                    attrs.extend(expected_type.map(A::AssertionExpectedType));
                    attrs.extend(actual_type.map(A::AssertionActualType));
                }
                self.event(id, "flow.sql.assertion", &attrs);
            }
            SqlObservation::Transaction {
                dialect,
                mode,
                dry_run,
                scope,
                requested,
                outcome,
                prior_failure,
            } => {
                let mut attrs = vec![
                    A::SqlTransactionRequested(match requested {
                        TransactionAction::Begin => "begin",
                        TransactionAction::Commit => "commit",
                        TransactionAction::Rollback => "rollback",
                    }),
                    A::SqlTransactionOutcome(match outcome {
                        TransactionOutcome::Began => "began",
                        TransactionOutcome::Committed => "committed",
                        TransactionOutcome::RolledBack => "rolled_back",
                        TransactionOutcome::Failed => "failed",
                    }),
                    A::SqlTransactionPriorFailure(prior_failure),
                    A::SqlDryRun(dry_run),
                    A::SqlTransactionScope(match scope {
                        TransactionScope::Explicit => "explicit",
                        TransactionScope::Statement => "statement",
                        TransactionScope::Cleanup => "cleanup",
                    }),
                ];
                if scope == TransactionScope::Cleanup {
                    attrs.push(A::DbSystemName(system(dialect)));
                    attrs.push(A::SqlMode(mode_name(mode)));
                    self.event(root, "flow.sql.transaction.cleanup", &attrs);
                    return;
                }
                if scope == TransactionScope::Explicit {
                    self.attribute(id, A::DbSystemName(system(dialect)));
                    self.attribute(id, A::SqlMode(mode_name(mode)));
                    self.attribute(id, A::SqlDryRun(dry_run));
                }
                // Name a confirmed action by its actual outcome. On error the
                // event describes the attempted request and carries "failed".
                let action = match outcome {
                    TransactionOutcome::Began => TransactionAction::Begin,
                    TransactionOutcome::Committed => TransactionAction::Commit,
                    TransactionOutcome::RolledBack => TransactionAction::Rollback,
                    TransactionOutcome::Failed => requested,
                };
                let name = match action {
                    TransactionAction::Begin => "flow.sql.transaction.begin",
                    TransactionAction::Commit => "flow.sql.transaction.commit",
                    TransactionAction::Rollback => "flow.sql.transaction.rollback",
                };
                self.event(id, name, &attrs);
            }
        }
    }
}

fn system(dialect: SqlDialect) -> &'static str {
    match dialect {
        SqlDialect::Sqlite => "sqlite",
        SqlDialect::MySql => "mysql",
        SqlDialect::Postgres => "postgresql",
    }
}

fn mode_name(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::ReadOnly => "read_only",
        ExecutionMode::Write => "write",
    }
}
