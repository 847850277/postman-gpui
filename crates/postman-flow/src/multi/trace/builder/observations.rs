//! The kernel sends a zero-capacity lifecycle event before it can start the
//! next invocation. Drain the preceding observations at that same boundary.
//! No inspection context or callback into a sink under the buffer lock.
use super::*;
use common_flow::observation::{
    BindingKind, DecisionError, DecisionResult, Field, InvocationId, Observation, Operation,
    Operator, RunObserver, Site,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

// Keep the order even when the caller buffers several lifecycle events
// before passing them to the builder.
#[derive(Clone, Copy)]
enum Record {
    Kernel(Observation),
    #[cfg(feature = "sql")]
    Sql(sql_flow::SqlObservation),
}

#[derive(Default)]
struct Batch {
    records: VecDeque<(usize, Record)>,
    // Count even omitted starts. Replay must wait for the same lifecycle
    // position before assigning the next retained start to a span.
    starts: usize,
    kernel_count: usize,
    #[cfg(feature = "sql")]
    sql_count: usize,
    #[cfg(feature = "sql")]
    failed_assertion_count: usize,
    #[cfg(feature = "sql")]
    discard_count: usize,
    #[cfg(feature = "sql")]
    cleanup_count: usize,
    #[cfg(feature = "sql")]
    in_step: bool,
    lost: usize,
}

impl Batch {
    fn push(&mut self, record: Record) {
        self.records.push_back((self.starts, record));
    }

    // Statement discards belong to their step. Neither they nor ordinary
    // SQL records can consume the separate run-finish cleanup reserve.
    #[cfg(feature = "sql")]
    fn sql_budget(&mut self, record: sql_flow::SqlObservation) -> (&mut usize, usize) {
        use sql_flow::{
            SqlObservation::{Assertion, Transaction},
            TransactionOutcome, TransactionScope,
        };
        const ORDINARY: usize = 256;
        const FAILURE_RESERVE: usize = 16;
        match record {
            Transaction {
                scope: TransactionScope::Cleanup,
                ..
            } => (&mut self.cleanup_count, 16),
            Transaction {
                outcome: TransactionOutcome::Discarded,
                ..
            } => (&mut self.discard_count, 16),
            // Failures have dedicated slots and can use spare ordinary
            // capacity. Only failures beyond the reserve compete with detail.
            Assertion {
                failure: Some(_), ..
            } => (
                &mut self.failed_assertion_count,
                FAILURE_RESERVE + ORDINARY - self.sql_count,
            ),
            _ => (
                &mut self.sql_count,
                ORDINARY - self.failed_assertion_count.saturating_sub(FAILURE_RESERVE),
            ),
        }
    }
}

struct Buffer {
    batch: Mutex<Batch>,
    #[cfg(feature = "sql")]
    control: Arc<sql_flow::SqlControl>,
}

impl RunObserver for Buffer {
    fn observe(&self, record: Observation) {
        let mut batch = self.batch.lock().expect("observation buffer");
        // Reserve space for timing and terminal records even if a domain
        // resolves many bindings within one poll, or the host stops observing.
        let detail = matches!(
            record,
            Observation::Read { .. } | Observation::Decision { .. }
        );
        let retain = batch.kernel_count < if detail { 256 } else { 272 };
        if let Observation::Started { operation, .. } = record {
            if operation != Operation::Flow {
                batch.starts += 1;
            }
        }
        #[cfg(feature = "sql")]
        {
            self.control.observe_kernel(record, retain);
            match record {
                Observation::Started { operation, .. } => {
                    batch.in_step = retain && matches!(operation, Operation::Step(_));
                }
                Observation::Finished { .. } => batch.in_step = false,
                _ => {}
            }
        }
        if retain {
            batch.kernel_count += 1;
            batch.push(Record::Kernel(record));
        } else {
            batch.lost += 1;
        }
    }
}

#[cfg(feature = "sql")]
impl sql_flow::SqlObserver for Buffer {
    fn observe(&self, record: sql_flow::SqlObservation) {
        let mut batch = self.batch.lock().expect("observation buffer");
        let owned = batch.in_step
            || matches!(
                record,
                sql_flow::SqlObservation::Transaction {
                    scope: sql_flow::TransactionScope::Cleanup,
                    ..
                }
            );
        let (used, limit) = batch.sql_budget(record);
        if !owned || *used >= limit {
            batch.lost += 1;
            return;
        }
        *used += 1;
        batch.push(Record::Sql(record));
    }
}

pub(super) struct Engine {
    buffer: Arc<Buffer>,
    openings: usize,
    pub(super) before_finish: TraceSummary,
    // Only retained spans participate. Never synthesize a span for a binding.
    spans: BTreeMap<InvocationId, SpanId>,
}

impl ExecutionTraceBuilder<'_> {
    /// Opt into live kernel observations before polling. Returns false when
    /// disabled, already attached, or the run has started. Continue to pass
    /// each event to [Self::observe_updates] or [Self::observe] in order.
    pub fn attach(&mut self, run: &MultiRun<'_>) -> bool {
        if !self.options.enabled || self.engine.is_some() || self.terminal() {
            return false;
        }
        let engine = Engine {
            buffer: Arc::new(Buffer {
                batch: Mutex::default(),
                #[cfg(feature = "sql")]
                control: run.sql_observer.control.clone(),
            }),
            openings: 0,
            before_finish: TraceSummary::default(),
            spans: BTreeMap::new(),
        };
        if !run.observer.attach(engine.buffer.clone()) {
            return false;
        }
        #[cfg(feature = "sql")]
        let _ = run.sql_observer.observer.set(engine.buffer.clone());
        self.engine = Some(engine);
        true
    }

    pub(super) fn drain(
        &mut self,
        opening: bool,
        span: Option<SpanId>,
        mut closing: Option<&mut Vec<SpanId>>,
    ) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        engine.openings += usize::from(opening);
        let mut batch = engine.buffer.batch.lock().expect("observation buffer");
        self.recorder.trace.summary.omitted.observations += std::mem::take(&mut batch.lost);
        while let Some(&(position, record)) = batch.records.front() {
            // Missing starts still consume lifecycle positions. An admitted
            // start and its SQL records advance together.
            if position > engine.openings {
                break;
            }
            batch.records.pop_front();
            #[cfg(not(feature = "sql"))]
            let Record::Kernel(record) = record;
            #[cfg(feature = "sql")]
            let record = match record {
                Record::Kernel(record) => record,
                Record::Sql(record) => {
                    let (used, _) = batch.sql_budget(record);
                    *used -= 1;
                    let root = self.frames[0].span;
                    if let Some(frame) = self.frames.get_mut(self.depth) {
                        self.recorder.sql(record, frame, root);
                    } else {
                        self.recorder.trace.summary.omitted.observations += 1;
                    }
                    continue;
                }
            };
            batch.kernel_count -= 1;
            match record {
                Observation::Started {
                    site,
                    operation,
                    offset_ms,
                    ..
                } => {
                    if matches!(operation, Operation::Iteration(_)) {
                        if let Some(frame) = self.frames.get_mut(self.depth) {
                            frame.iteration_invocation = Some(site.invocation);
                        }
                    }
                    if let Some(id) = span {
                        engine.spans.insert(site.invocation, id);
                        self.recorder.trace.spans[id.index()].start_offset_ms = Some(offset_ms);
                    }
                }
                Observation::Finished {
                    invocation,
                    duration_ms,
                } => {
                    // Buffered finishes can close a child and its enclosing
                    // iteration together. Match by invocation on the fixed stack.
                    if let Some(frame) = self
                        .frames
                        .iter_mut()
                        .take(self.depth + 1)
                        .find(|frame| frame.iteration_invocation == Some(invocation))
                    {
                        frame.iteration_duration_ms = Some(duration_ms);
                    }
                    if let Some(id) = engine.spans.get(&invocation) {
                        let child = &mut self.recorder.trace.spans[id.index()];
                        if child.duration_ms.replace(duration_ms) != Some(duration_ms)
                            && child.parent_span_id.is_some()
                        {
                            if let Some(ids) = &mut closing {
                                ids.push(*id);
                            }
                        }
                    }
                }
                Observation::Read {
                    site,
                    field,
                    source,
                    available,
                    offset_ms,
                } => {
                    let id = engine.spans.get(&site.invocation).copied();
                    let mut attrs = vec![
                        Attribute::BindingKind(kind(source.kind)),
                        Attribute::BindingTarget(role(field)),
                    ];
                    if let Some(available) = available {
                        attrs.push(Attribute::BindingAvailable(available));
                    }
                    if let Some(index) = source.ordinal {
                        attrs.push(Attribute::BindingOutput(index));
                    }
                    if let Some(index) = target(field) {
                        attrs.push(Attribute::BindingTargetIndex(index));
                    }
                    if let Some(iteration) = site.iteration {
                        attrs.push(Attribute::Iteration(iteration.index));
                    }
                    // Initial carry reads by repeat predicates are local to the loop.
                    if let Some(producer) = source.producer.filter(|p| *p != site.invocation) {
                        self.recorder
                            .dependency(id, engine.spans.get(&producer).copied(), &attrs);
                    } else {
                        self.recorder
                            .event_at(id, "flow.read", &attrs, Some(offset_ms));
                    }
                }
                Observation::Decision {
                    site,
                    field,
                    operator,
                    result,
                    offset_ms,
                } => {
                    let id = engine.spans.get(&site.invocation).copied();
                    let attrs = decision(site, field, operator, result);
                    self.recorder
                        .event_at(id, "flow.decision", &attrs, Some(offset_ms));
                }
                Observation::Wait {
                    site,
                    offset_ms,
                    interval_ms,
                    elapsed_ms,
                } => {
                    self.last_completed_wait_ms = Some(elapsed_ms);
                    let id = engine.spans.get(&site.invocation).copied();
                    self.recorder.event_at(
                        id,
                        "flow.loop.wait",
                        &[
                            Attribute::Iteration(site.iteration.expect("repeat iteration").index),
                            Attribute::IntervalMs(interval_ms),
                            Attribute::WaitMs(elapsed_ms),
                        ],
                        Some(offset_ms),
                    );
                }
                Observation::Omitted {
                    invocations,
                    decisions,
                    reads,
                } => {
                    self.recorder.trace.summary.omitted.observations +=
                        invocations + decisions + reads;
                }
            }
        }
    }
}

fn decision(
    site: Site,
    field: Field,
    operator: Operator,
    result: DecisionResult,
) -> Vec<Attribute> {
    use DecisionResult::*;
    let name = match result {
        Boolean(true) => "true",
        Boolean(false) => "false",
        Resolved => "resolved",
        Bound => "bound",
        Collected => "collected",
        Missing => "missing",
        Selected(_) => "selected",
        Found => "found",
        Default => "default",
        Error(_) => "error",
        Redacted => "redacted",
    };
    let mut attrs = vec![
        Attribute::DecisionRole(role(field)),
        Attribute::DecisionOperator(operator_name(operator)),
        Attribute::DecisionResult(name),
    ];
    match result {
        Selected(index) => attrs.push(Attribute::Candidate(index)),
        Error(error) => attrs.push(Attribute::ErrorCategory(match error {
            DecisionError::Evaluation => "evaluation",
            DecisionError::InvalidItems => "invalid_items",
            DecisionError::Unavailable => "unavailable",
            DecisionError::Budget => "budget",
            DecisionError::Timeout => "timeout",
            DecisionError::MaxIterations => "max_iterations",
        })),
        _ => {}
    }
    if let Some(iteration) = site.iteration {
        attrs.push(Attribute::Iteration(iteration.index));
    }
    if let Some(index) = target(field) {
        attrs.push(Attribute::BindingTargetIndex(index));
    }
    attrs
}

fn target(field: Field) -> Option<usize> {
    match field {
        Field::Read(i)
        | Field::CarryInitial(i)
        | Field::CarryUpdate(i)
        | Field::Collect(i)
        | Field::FlowOutput(i) => Some(i),
        _ => None,
    }
}

fn role(field: Field) -> &'static str {
    match field {
        Field::When => "when",
        Field::Items => "items",
        Field::Item => "item",
        Field::Index => "index",
        Field::Until => "until",
        Field::FailWhen => "fail_when",
        Field::Termination => "termination",
        Field::CarryInitial(_) => "carry_initial",
        Field::CarryUpdate(_) => "carry_update",
        Field::Collect(_) => "collect",
        Field::Read(_) => "read",
        Field::FlowOutput(_) => "flow_output",
    }
}

fn kind(kind: BindingKind) -> &'static str {
    match kind {
        BindingKind::Input => "input",
        BindingKind::Builtin => "builtin",
        BindingKind::Item => "item",
        BindingKind::Index => "index",
        BindingKind::Carry => "carry",
        BindingKind::Output => "output",
        BindingKind::Collection => "collection",
        BindingKind::IterationFailures => "iteration_failures",
    }
}

fn operator_name(operator: Operator) -> &'static str {
    use Operator::*;
    match operator {
        Eq => "eq",
        Ne => "ne",
        Gt => "gt",
        Gte => "gte",
        Lt => "lt",
        Lte => "lte",
        In => "in",
        And => "and",
        Or => "or",
        Not => "not",
        Input => "input",
        Output => "output",
        Literal => "literal",
        Array => "array",
        Object => "object",
        Text => "text",
        Calc => "calc",
        Scope => "scope",
        IterationFailures => "iteration_failures",
        Map => "map",
        Filter => "filter",
        Merge => "merge",
        Coalesce => "coalesce",
        Get => "get",
        Bind => "bind",
        Collect => "collect",
        Carry => "carry",
        Deadline => "deadline",
        IterationLimit => "iteration_limit",
    }
}

#[cfg(all(test, feature = "sql"))]
mod tests {
    use super::*;
    use sql_flow::{
        ExecutionMode, SqlDialect, SqlObservation, SqlObserver, SqlOperation, TransactionAction,
        TransactionOutcome, TransactionScope,
    };

    #[test]
    fn discarded_statement_has_its_own_reserve_and_keeps_its_step_after_64_queries() {
        let buffer = Arc::new(Buffer {
            batch: Mutex::default(),
            control: Arc::default(),
        });
        let transaction = |scope, outcome| SqlObservation::Transaction {
            dialect: SqlDialect::MySql,
            mode: ExecutionMode::ReadOnly,
            dry_run: false,
            scope,
            requested: if outcome == TransactionOutcome::Began {
                TransactionAction::Begin
            } else {
                TransactionAction::Rollback
            },
            outcome,
            prior_failure: outcome == TransactionOutcome::Discarded,
        };
        let statement = SqlObservation::Statement {
            dialect: SqlDialect::MySql,
            operation: SqlOperation::Select,
            mode: ExecutionMode::ReadOnly,
            dry_run: false,
            parameter_count: 0,
        };
        // Model retained step starts without requiring a live server to
        // break a connection in the middle of a query.
        for position in 1..=81 {
            {
                let mut batch = buffer.batch.lock().unwrap();
                batch.starts = position;
                batch.in_step = true;
            }
            if position <= 64 {
                for record in [
                    statement,
                    transaction(TransactionScope::Statement, TransactionOutcome::Began),
                    SqlObservation::Result {
                        row_count: 1,
                        affected_rows: 0,
                        column_count: 1,
                    },
                    transaction(TransactionScope::Statement, TransactionOutcome::RolledBack),
                ] {
                    SqlObserver::observe(&*buffer, record);
                }
            } else {
                SqlObserver::observe(&*buffer, statement);
                SqlObserver::observe(
                    &*buffer,
                    transaction(TransactionScope::Statement, TransactionOutcome::Discarded),
                );
            }
        }
        buffer.batch.lock().unwrap().in_step = false;
        SqlObserver::observe(
            &*buffer,
            transaction(TransactionScope::Cleanup, TransactionOutcome::RolledBack),
        );
        let plan = crate::multi::compile_flow(r#"{"schema_version":2,"datasources":{"db":{"dialect":"mysql"}},"flow":{"name":"test","steps":[{"id":"read","kind":"sql","datasource":"db","dialect":"mysql","sql":"SELECT 1"}]}}"#, &Default::default()).unwrap();
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        builder.engine = Some(Engine {
            buffer,
            openings: 0,
            before_finish: Default::default(),
            spans: BTreeMap::new(),
        });
        for _ in 0..81 {
            builder.push("read", None);
            builder.pop(true);
        }
        let trace = builder.finish();
        // The 17 new statements and one excess discard exceeded their caps.
        assert_eq!(trace.summary.omitted.observations, 18);
        for span in &trace.spans[65..81] {
            let [event] = &span.events[..] else {
                panic!("missing discard event")
            };
            assert_eq!(event.name, "flow.sql.transaction.cleanup");
            assert!(event
                .attributes
                .contains(&Attribute::SqlTransactionOutcome("discarded")));
        }
        assert!(trace.spans[81].events.is_empty());
        assert_eq!(trace.spans[0].events.len(), 1);
        assert!(trace.spans[0].events[0]
            .attributes
            .contains(&Attribute::SqlTransactionScope("cleanup")));
    }
}
