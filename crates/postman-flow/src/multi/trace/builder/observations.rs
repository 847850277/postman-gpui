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
    records: VecDeque<Record>,
    sql_count: usize,
    #[cfg(feature = "sql")]
    in_step: bool,
    lost: usize,
}

#[derive(Default)]
struct Buffer(Mutex<Batch>);

impl RunObserver for Buffer {
    fn observe(&self, record: Observation) {
        let mut batch = self.0.lock().expect("observation buffer");
        // Reserve space for timing and terminal records even if a domain
        // resolves many bindings within one poll, or the host stops observing.
        let detail = matches!(
            record,
            Observation::Read { .. } | Observation::Decision { .. }
        );
        let retain = batch.records.len() - batch.sql_count < if detail { 256 } else { 272 };
        // If a start was omitted, its SQL records cannot safely be assigned
        // to the last retained invocation during buffered replay.
        #[cfg(feature = "sql")]
        match record {
            Observation::Started { operation, .. } => {
                batch.in_step = retain && matches!(operation, Operation::Step(_));
            }
            Observation::Finished { .. } => batch.in_step = false,
            _ => {}
        }
        if retain {
            batch.records.push_back(Record::Kernel(record));
        } else {
            batch.lost += 1;
        }
    }
}

#[cfg(feature = "sql")]
impl sql_flow::SqlObserver for Buffer {
    fn observe(&self, record: sql_flow::SqlObservation) {
        let mut batch = self.0.lock().expect("observation buffer");
        // A large read set must not crowd out the result or assertion failure.
        let cleanup = matches!(
            record,
            sql_flow::SqlObservation::Transaction {
                scope: sql_flow::TransactionScope::Cleanup,
                ..
            }
        );
        if (batch.in_step || cleanup) && batch.sql_count < 256 {
            batch.records.push_back(Record::Sql(record));
            batch.sql_count += 1;
        } else {
            batch.lost += 1;
        }
    }
}

#[derive(Default)]
pub(super) struct Engine {
    buffer: Arc<Buffer>,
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
        let engine = Engine::default();
        if !run.observer.attach(engine.buffer.clone()) {
            return false;
        }
        #[cfg(feature = "sql")]
        let _ = run.sql_observer.set(engine.buffer.clone());
        self.engine = Some(engine);
        true
    }

    pub(super) fn drain(
        &mut self,
        mut opening: bool,
        span: Option<SpanId>,
        mut closing: Option<&mut Vec<SpanId>>,
    ) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        let mut batch = engine.buffer.0.lock().expect("observation buffer");
        self.recorder.trace.summary.omitted.observations += std::mem::take(&mut batch.lost);
        while let Some(&record) = batch.records.front() {
            #[cfg(not(feature = "sql"))]
            let Record::Kernel(record) = record;
            #[cfg(feature = "sql")]
            let record = match record {
                Record::Kernel(record) => record,
                Record::Sql(record) => {
                    batch.records.pop_front();
                    batch.sql_count -= 1;
                    let private = self
                        .frames
                        .iter()
                        .take(self.depth + 1)
                        .any(|f| f.private_control);
                    let root = self.frames[0].span;
                    if let Some(frame) = self.frames.get_mut(self.depth) {
                        self.recorder.sql(record, frame, root, private);
                    } else {
                        self.recorder.trace.summary.omitted.observations += 1;
                    }
                    continue;
                }
            };
            if let Observation::Started { operation, .. } = record {
                // A when may be followed by Started, Skipped or even Failed.
                // Wait for the lifecycle projection to allocate that exact span.
                if operation != Operation::Flow {
                    if !opening {
                        break;
                    }
                    opening = false;
                }
            }
            batch.records.pop_front();
            match record {
                Observation::Started {
                    site, offset_ms, ..
                } => {
                    if let Some(id) = span {
                        engine.spans.insert(site.invocation, id);
                        self.recorder.trace.spans[id.index()].start_offset_ms = Some(offset_ms);
                    }
                }
                Observation::Finished {
                    invocation,
                    duration_ms,
                } => {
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
                    #[cfg(feature = "sql")]
                    if result == DecisionResult::Redacted
                        && matches!(field, Field::When | Field::Items | Field::CarryInitial(_))
                    {
                        if let Some(frame) = self.frames.get_mut(self.depth) {
                            frame.private_control = true;
                        }
                    }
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
