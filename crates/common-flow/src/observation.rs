//! Optional, value-free evidence from one execution. All ordinals are zero based.
//! No observation borrows a binding, an expression, a diagnostic or a user label.

use crate::LoopKind;
use std::sync::{Arc, OnceLock};

/// Identity within a run. Different invocations of a compiled step are distinct.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct InvocationId(pub(crate) usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Flow,
    /// Position in the definition's depth-first traversal.
    Step(usize),
    Loop(usize, LoopKind),
    Iteration(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Iteration {
    pub id: InvocationId,
    pub index: usize,
}

/// The owning invocation and the iteration responsible for this evaluation.
/// A loop can still evaluate expressions after its iteration body has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    pub invocation: InvocationId,
    pub iteration: Option<Iteration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    When,
    Items,
    Item,
    Index,
    Until,
    FailWhen,
    Termination,
    CarryInitial(usize),
    CarryUpdate(usize),
    Collect(usize),
    /// Position in the contract's ordered reads.
    Read(usize),
    FlowOutput(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    And,
    Or,
    Not,
    Input,
    Output,
    Literal,
    Array,
    Object,
    Text,
    Calc,
    Scope,
    IterationFailures,
    Map,
    Filter,
    Merge,
    Coalesce,
    Get,
    Bind,
    Collect,
    Carry,
    Deadline,
    IterationLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionError {
    Evaluation,
    InvalidItems,
    Unavailable,
    Budget,
    Timeout,
    MaxIterations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionResult {
    Boolean(bool),
    Resolved,
    Bound,
    Collected,
    Missing,
    Selected(usize),
    Found,
    Default,
    Error(DecisionError),
    Redacted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    Input,
    Builtin,
    Item,
    Index,
    Carry,
    Output,
    Collection,
    IterationFailures,
}

/// A declared input or built-in has no producing invocation. Output positions
/// follow the contract's ordered writes or the loop's collection declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub kind: BindingKind,
    pub producer: Option<InvocationId>,
    pub ordinal: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Started {
        site: Site,
        parent: Option<InvocationId>,
        operation: Operation,
        offset_ms: u64,
    },
    Finished {
        invocation: InvocationId,
        duration_ms: u64,
    },
    Decision {
        site: Site,
        field: Field,
        operator: Operator,
        result: DecisionResult,
        offset_ms: u64,
    },
    /// A runtime lookup, including an attempted read of an absent output.
    Read {
        site: Site,
        field: Field,
        source: Binding,
        /// Withheld for protected sources, even when the output is absent.
        available: Option<bool>,
        offset_ms: u64,
    },
    Wait {
        site: Site,
        offset_ms: u64,
        interval_ms: u64,
        elapsed_ms: u64,
    },
    Omitted {
        invocations: usize,
        decisions: usize,
        reads: usize,
    },
}

/// Called synchronously in the polling task. Implementations should return
/// promptly and must not panic. Retain only as much evidence as needed.
pub trait RunObserver: Send + Sync {
    fn observe(&self, observation: Observation);
}

/// A single optional observer, frozen by the first poll. Cloning a handle
/// neither drives the stream nor keeps its resources alive.
#[derive(Clone, Default)]
pub struct ObserverHandle(Arc<OnceLock<Option<Arc<dyn RunObserver>>>>);

impl ObserverHandle {
    /// Returns false if polling has begun or an observer is already attached.
    pub fn attach(&self, observer: Arc<dyn RunObserver>) -> bool {
        self.0.set(Some(observer)).is_ok()
    }

    pub(crate) fn start(&self) -> Option<Arc<dyn RunObserver>> {
        self.0.get_or_init(|| None).clone()
    }
}
