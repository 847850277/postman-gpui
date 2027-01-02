//! Caller-driven, in-memory traces for both versions of the Flow event stream.
//!
//! Call [`ExecutionTraceBuilder::attach`] before the first poll to include
//! live decisions, dependency links, SQL observations and engine timing.
//! Pass each stream item to [`ExecutionTraceBuilder::observe_updates`] after polling.
//! The builder never polls the stream or invokes user code. An update is a
//! replacement snapshot of one span, keyed by ID, not another invocation.
//! The finalized trace is authoritative even if updates were omitted.
//!
//! Attached SQL steps include the validated database operation and bound
//! position count. Public results include counts even if an assertion fails.
//! Each `flow.sql.assertion` identifies the zero-based declaration index.
//! Transaction events name the actual action on success. Compare
//! `flow.sql.transaction.requested` with `flow.sql.transaction.outcome`
//! and check `flow.sql.dry_run` and `flow.sql.transaction.prior_failure`.
//! Cleanup events belong to the root. The adapter stages up to 256 SQL
//! observations independently of the kernel's detail limit.
//!
//! No input text is trusted, including labels that might only be recognized as
//! credentials *later* in the run. Step identifiers are zero-based positions in
//! [`super::CompiledFlow::steps`] (sorted by DSL ID). A host with the plan can
//! resolve them locally. Only closed categories and numeric evidence cross the
//! extension boundary. See `examples/execution_trace.rs`.

mod builder;
mod limits;
mod model;

pub use builder::ExecutionTraceBuilder;
pub use limits::{TraceInspection, TraceLimits, TraceOptions};
pub use model::*;

/// Call explicitly outside the execution engine and inspection locks. Return
/// promptly. Buffering, transport and handling errors are the caller's concern.
pub trait TraceSink {
    type Error;
    fn on_update(&mut self, update: &TraceUpdate<'_>) -> Result<(), Self::Error>;
}

/// A caller can export after dropping the stream. Export errors have no effect
/// on the execution outcome, cancellation or transaction cleanup.
pub trait TraceExporter {
    type Error;
    fn export(&mut self, trace: &ExecutionTrace) -> Result<(), Self::Error>;
}
