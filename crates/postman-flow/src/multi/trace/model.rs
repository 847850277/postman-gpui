use super::super::StepKind;
use common_flow::{FailureOrigin, LoopFinishReason, RunOutcome};
use serde::{Serialize, Serializer};
use std::{
    fmt,
    num::{NonZeroU128, NonZeroU64},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TraceId(NonZeroU128);

impl TraceId {
    pub(super) fn generate() -> Self {
        // Correlation only. RandomState would advance the thread-local seed
        // used by SystemRandom::random_int. Keep even that sequence isolated.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let prefix = nanos ^ (u128::from(std::process::id()) << 32);
        let bits = (prefix << 64) | u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
        Self(NonZeroU128::new(bits).unwrap_or(NonZeroU128::MIN))
    }

    pub fn to_bytes(self) -> [u8; 16] {
        self.0.get().to_be_bytes()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpanId(NonZeroU64);

impl SpanId {
    pub(super) fn for_index(index: usize) -> Self {
        Self(NonZeroU64::new(index as u64 + 1).expect("span index fits in a Vec"))
    }

    pub(super) fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    pub fn to_bytes(self) -> [u8; 8] {
        self.0.get().to_be_bytes()
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}
impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}
impl Serialize for TraceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
impl Serialize for SpanId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanStatus {
    Unset,
    Ok,
    Error,
}

/// Each variant allows exactly one scalar type. Strings are static vocabulary,
/// never display text, user-defined keys or runtime values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub enum Attribute {
    #[serde(rename = "flow.step.id")]
    StepId(usize),
    #[serde(rename = "flow.step.kind")]
    StepKind(StepKind),
    #[serde(rename = "flow.loop.limit")]
    LoopLimit(usize),
    #[serde(rename = "flow.loop.iteration")]
    Iteration(usize),
    #[serde(rename = "flow.loop.executed")]
    Executed(usize),
    #[serde(rename = "flow.loop.interval_ms")]
    IntervalMs(u64),
    #[serde(rename = "flow.loop.wait_ms")]
    WaitMs(u64),
    #[serde(rename = "flow.decision.role")]
    DecisionRole(&'static str),
    #[serde(rename = "flow.decision.operator")]
    DecisionOperator(&'static str),
    #[serde(rename = "flow.decision.result")]
    DecisionResult(&'static str),
    #[serde(rename = "flow.decision.candidate")]
    Candidate(usize),
    #[serde(rename = "flow.binding.kind")]
    BindingKind(&'static str),
    #[serde(rename = "flow.binding.output")]
    BindingOutput(usize),
    #[serde(rename = "flow.binding.target")]
    BindingTarget(&'static str),
    #[serde(rename = "flow.binding.target_index")]
    BindingTargetIndex(usize),
    #[serde(rename = "flow.binding.available")]
    BindingAvailable(bool),
    #[serde(rename = "http.request.method")]
    HttpMethod(&'static str),
    #[serde(rename = "http.response.status_code")]
    HttpStatus(u16),
    #[serde(rename = "flow.http.elapsed_ms")]
    HttpElapsedMs(u64),
    #[serde(rename = "db.system.name")]
    DbSystemName(&'static str),
    #[serde(rename = "db.operation.name")]
    DbOperationName(&'static str),
    #[serde(rename = "flow.sql.mode")]
    SqlMode(&'static str),
    #[serde(rename = "flow.sql.dry_run")]
    SqlDryRun(bool),
    #[serde(rename = "flow.sql.parameter_count")]
    SqlParameterCount(u64),
    #[serde(rename = "flow.sql.row_count")]
    SqlRowCount(u64),
    #[serde(rename = "flow.sql.affected_rows")]
    SqlAffectedRows(u64),
    #[serde(rename = "flow.sql.column_count")]
    SqlColumnCount(u64),
    #[serde(rename = "flow.assertion.index")]
    AssertionIndex(u64),
    #[serde(rename = "flow.assertion.projection")]
    AssertionProjection(&'static str),
    #[serde(rename = "flow.assertion.predicate")]
    AssertionPredicate(&'static str),
    #[serde(rename = "flow.assertion.outcome")]
    AssertionOutcome(&'static str),
    #[serde(rename = "flow.assertion.expected_type")]
    AssertionExpectedType(&'static str),
    #[serde(rename = "flow.assertion.actual_type")]
    AssertionActualType(&'static str),
    #[serde(rename = "flow.sql.transaction.requested")]
    SqlTransactionRequested(&'static str),
    #[serde(rename = "flow.sql.transaction.outcome")]
    SqlTransactionOutcome(&'static str),
    #[serde(rename = "flow.sql.transaction.scope")]
    SqlTransactionScope(&'static str),
    #[serde(rename = "flow.sql.transaction.prior_failure")]
    SqlTransactionPriorFailure(bool),
    #[serde(rename = "flow.check.index")]
    CheckIndex(usize),
    #[serde(rename = "flow.check.success")]
    CheckSuccess(bool),
    #[serde(rename = "flow.output.preview")]
    OutputPreview(&'static str),
    #[serde(rename = "flow.output.count")]
    OutputCount(usize),
    #[serde(rename = "flow.error.category")]
    ErrorCategory(&'static str),
    #[serde(rename = "flow.error.origin")]
    ErrorOrigin(#[serde(serialize_with = "serialize_origin")] FailureOrigin),
    #[serde(rename = "flow.outcome")]
    Outcome(RunOutcome),
}

#[derive(Clone, Debug, Serialize)]
pub struct SpanEvent {
    /// Monotonic offset from execution start, when observed by the engine.
    pub offset_ms: Option<u64>,
    pub name: &'static str,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpanLink {
    pub span_id: SpanId,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TraceSpan {
    pub span_id: SpanId,
    pub parent_span_id: Option<SpanId>,
    pub name: &'static str,
    /// Absent when the engine supplies no timing. HTTP transport elapsed
    /// time has its own attribute.
    pub start_offset_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub status: SpanStatus,
    pub skipped: bool,
    pub loop_finish_reason: Option<LoopFinishReason>,
    pub attributes: Vec<Attribute>,
    pub events: Vec<SpanEvent>,
    pub links: Vec<SpanLink>,
    // Keep charging a snapshot O(1) even for spans with many observations.
    #[serde(skip)]
    pub(super) bytes: usize,
}

// IterationFailure intentionally skips this field in the kernel's wire format.
fn serialize_origin<S: Serializer>(origin: &FailureOrigin, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(match origin {
        FailureOrigin::Step => "step",
        FailureOrigin::RunStart => "run_start",
        FailureOrigin::RunFinish => "run_finish",
        FailureOrigin::FlowOutput => "flow_output",
    })
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct TraceFailure {
    pub span_id: Option<SpanId>,
    /// Compiled step ordinal, even when its span did not fit.
    pub step_id: Option<usize>,
    /// Outermost index first. The kernel permits three nested loops.
    #[serde(serialize_with = "serialize_iteration")]
    pub iteration: [Option<usize>; 3],
    #[serde(serialize_with = "serialize_origin")]
    pub origin: FailureOrigin,
    pub category: &'static str,
}

fn serialize_iteration<S: Serializer>(path: &[Option<usize>; 3], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(path.iter().flatten())
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[non_exhaustive]
pub struct TraceOmissions {
    pub spans: usize,
    pub events: usize,
    pub links: usize,
    pub observations: usize,
    pub attributes: usize,
    pub truncated_previews: usize,
    pub failures: usize,
    pub updates: usize,
}

/// Fixed-size evidence survives even when no spans can be retained.
#[derive(Clone, Copy, Debug, Default, Serialize)]
#[non_exhaustive]
pub struct TraceSummary {
    /// None for an incomplete stream or a stream error.
    pub outcome: Option<RunOutcome>,
    pub stream_error: bool,
    pub failure_count: usize,
    pub first_failure: Option<TraceFailure>,
    pub omitted: TraceOmissions,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExecutionTrace {
    pub trace_id: TraceId,
    pub summary: TraceSummary,
    /// Preorder. Each retained non-root span has a retained parent.
    pub spans: Vec<TraceSpan>,
    /// Conservative upper bound on compact JSON bytes, including the full
    /// summary charge. Bounded by [`super::TraceLimits::effective_max_bytes`].
    pub retained_bytes: usize,
    pub update_bytes: usize,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct TraceUpdate<'a> {
    pub trace_id: TraceId,
    /// May be absent on a terminal update when detail was exhausted.
    pub span: Option<&'a TraceSpan>,
    pub summary: &'a TraceSummary,
}
