use super::{
    super::{CompiledFlow, MultiEvent, MultiRun, StepKind},
    limits::{Projection, Recorder},
    *,
};
use common_flow::{FailureOrigin, FlowEvent as K, IterationFailure, LoopFinishReason, RunOutcome};

#[cfg(feature = "http")]
mod http;
mod inspection;
mod observations;

// The compiler permits three nested loops. Keep correlation independent of
// retention, even when whole subtrees are omitted. Never grow a stack from
// untrusted events. Root + (loop, iteration) * 3 + leaf.
const FRAME_COUNT: usize = 8;

#[derive(Clone, Copy)]
struct Step<'a> {
    id: &'a str,
    kind: StepKind,
    #[cfg(feature = "http")]
    continues: bool,
}

#[derive(Clone, Copy, Default)]
struct Frame<'a> {
    span: Option<SpanId>,
    step: Option<&'a str>,
    iteration: Option<usize>,
    failures_at_start: usize,
    reported: bool,
    #[cfg(feature = "http")]
    http: http::HttpFrame,
}

/// A single pass over one run. Borrows only the compiled step metadata. No
/// execution context, credentials, transport or run resources are captured.
pub struct ExecutionTraceBuilder<'a> {
    // Sorted once in compiled map order. The position is the public ordinal.
    steps: Vec<Step<'a>>,
    options: TraceOptions,
    recorder: Recorder,
    engine: Option<observations::Engine>,
    frames: [Frame<'a>; FRAME_COUNT],
    depth: usize,
    #[cfg(feature = "http")]
    cancelled: bool,
}

impl<'a> ExecutionTraceBuilder<'a> {
    pub fn new(flow: &'a CompiledFlow, options: TraceOptions) -> Self {
        let mut recorder = Recorder::new(options.limits);
        let mut frames = [Frame::default(); FRAME_COUNT];
        let mut steps = Vec::new();
        if options.enabled {
            frames[0].span = recorder.span(0, None, "flow.run");
            steps.extend(flow.steps().iter().map(|(id, info)| Step {
                id,
                kind: info.kind,
                #[cfg(feature = "http")]
                continues: flow.legacy_continue.contains(id),
            }));
        }
        Self {
            steps,
            options,
            recorder,
            engine: None,
            frames,
            depth: 0,
            #[cfg(feature = "http")]
            cancelled: false,
        }
    }

    /// Observe one item *after* polling. Supply its run for live inspection
    /// and the v1 kernel outcome. Offline observers can pass None.
    /// An error terminates observation without retaining the error string.
    /// Returns the primary update only. Use [Self::observe_updates] for a live sink.
    pub fn observe(
        &mut self,
        item: &Result<MultiEvent, String>,
        run: Option<&MultiRun<'_>>,
    ) -> Option<TraceUpdate<'_>> {
        self.observe_inner(item, run, None)
    }

    /// Like [Self::observe], including child timers closed by cancellation.
    /// Deliver these replacement snapshots in order, ending with the terminal
    /// update. The same cumulative byte budget covers all snapshots.
    pub fn observe_updates(
        &mut self,
        item: &Result<MultiEvent, String>,
        run: Option<&MultiRun<'_>>,
    ) -> impl Iterator<Item = TraceUpdate<'_>> {
        let mut closing = Vec::new();
        let primary = self
            .observe_inner(item, run, Some(&mut closing))
            .map(|update| update.span.map(|span| span.span_id));
        let trace = &self.recorder.trace;
        let before_finish = self.engine.as_ref().map(|e| &e.before_finish);
        closing
            .into_iter()
            .map(move |id| TraceUpdate {
                trace_id: trace.trace_id,
                span: Some(&trace.spans[id.index()]),
                summary: before_finish.expect("attached observations"),
            })
            .chain(primary.map(|id| TraceUpdate {
                trace_id: trace.trace_id,
                span: id.map(|id| &trace.spans[id.index()]),
                summary: &trace.summary,
            }))
    }

    fn observe_inner(
        &mut self,
        item: &Result<MultiEvent, String>,
        run: Option<&MultiRun<'_>>,
        closing: Option<&mut Vec<SpanId>>,
    ) -> Option<TraceUpdate<'_>> {
        if !self.options.enabled || self.terminal() {
            return None;
        }
        // Cancellation closes all active timers (innermost first) without
        // individual StepFinished or IterationFinished lifecycle events.
        let finishing = match item {
            Ok(MultiEvent::Kernel(K::FlowFinished { .. })) => true,
            #[cfg(feature = "http")]
            Ok(MultiEvent::Http(crate::FlowEvent::FlowFinished { .. })) => true,
            _ => false,
        };
        let mut closing = closing.filter(|_| finishing);
        self.drain(false, self.frames[0].span, closing.as_deref_mut());
        if let (Some(ids), Some(engine)) = (closing, &mut self.engine) {
            ids.retain(|id| {
                self.recorder
                    .update(Projection::Update(*id), false)
                    .is_some()
            });
            engine.before_finish = self.recorder.trace.summary;
        }
        let changed = match item {
            Ok(MultiEvent::Kernel(event)) => self.kernel(event, run),
            #[cfg(feature = "http")]
            Ok(MultiEvent::Http(event)) => self.http(event, run),
            #[cfg(feature = "http")]
            Err(_) if run.and_then(MultiRun::legacy_outcome) == Some(RunOutcome::Failed) => {
                // The v1 adapter replaces FlowFinished with Err only for the
                // first unavailable flow output. It exposes no output values.
                self.failure(
                    self.frames[0].span,
                    FailureOrigin::FlowOutput,
                    category("UnavailableOutput"),
                    None,
                );
                Projection::for_span(self.complete(RunOutcome::Failed, None, 0))
            }
            Err(_) => {
                self.recorder.trace.summary.stream_error = true;
                let root = self.frames[0].span;
                self.status(root, false);
                Projection::for_span(root)
            }
        };
        self.recorder.update(changed, self.terminal())
    }

    /// Link the current invocation to a previously observed producer. The
    /// caller supplies evidence of the relationship, never a value or label.
    pub fn link(&mut self, producer: SpanId) -> Option<TraceUpdate<'_>> {
        let id = self.active().span;
        if !self.options.enabled || self.terminal() || !self.recorder.link(id, producer) {
            return None;
        }
        self.recorder.update(Projection::for_span(id), false)
    }

    /// Unfinished spans remain unset. Ending observation does not cancel a run.
    pub fn finish(self) -> ExecutionTrace {
        self.recorder.trace
    }

    fn terminal(&self) -> bool {
        let summary = &self.recorder.trace.summary;
        summary.outcome.is_some() || summary.stream_error
    }

    fn active(&self) -> Frame<'a> {
        self.frames.get(self.depth).copied().unwrap_or_default()
    }

    fn ordinal(&self, id: &str) -> Option<usize> {
        self.steps.binary_search_by_key(&id, |step| step.id).ok()
    }

    fn push(&mut self, step_id: &str, iteration: Option<usize>) -> Option<SpanId> {
        let parent = self.active().span;
        let ordinal = self.ordinal(step_id);
        let step = ordinal.map(|index| self.steps[index]);
        self.depth += 1;
        let Some(frame) = self.frames.get_mut(self.depth) else {
            self.recorder.trace.summary.omitted.spans += 1;
            return None;
        };
        let kind = step.map(|step| step.kind);
        let name = match (iteration, kind) {
            (Some(_), _) => "flow.iteration",
            (_, Some(StepKind::Http)) => "flow.step.http",
            (_, Some(StepKind::Sql)) => "flow.step.sql",
            (_, Some(StepKind::SqlTransaction)) => "flow.step.sql_transaction",
            (_, Some(StepKind::IterationOutcome)) => "flow.step.iteration_outcome",
            (_, Some(StepKind::ForEach)) => "flow.loop.for_each",
            (_, Some(StepKind::RepeatUntil)) => "flow.loop.repeat_until",
            (_, None) => "flow.step",
        };
        let span = self.recorder.span(self.depth, parent, name);
        *frame = Frame {
            span,
            step: step.map(|step| step.id),
            iteration,
            failures_at_start: self.recorder.trace.summary.failure_count,
            #[cfg(feature = "http")]
            http: http::HttpFrame::new(step.is_some_and(|s| s.continues)),
            ..Default::default()
        };
        if let Some(index) = iteration {
            self.recorder.attribute(span, Attribute::Iteration(index));
        } else if let (Some(index), Some(kind)) = (ordinal, kind) {
            self.recorder.attribute(span, Attribute::StepId(index));
            self.recorder.attribute(span, Attribute::StepKind(kind));
        }
        self.drain(true, span, None);
        span
    }

    fn skip(&mut self, step_id: &str) -> Option<SpanId> {
        let id = self.push(step_id, None);
        if let Some(id) = id {
            self.recorder.trace.spans[id.index()].skipped = true;
        }
        self.depth -= 1;
        id
    }

    fn status(&mut self, id: Option<SpanId>, success: bool) {
        if let Some(id) = id {
            self.recorder.trace.spans[id.index()].status = if success {
                SpanStatus::Ok
            } else {
                SpanStatus::Error
            };
        }
    }

    fn pop(&mut self, success: bool) -> Option<SpanId> {
        if self.depth == 0 {
            return None;
        }
        let frame = self.active();
        self.status(frame.span, success && !frame.reported);
        self.depth -= 1;
        frame.span
    }

    fn loop_start(&mut self, limit: usize) -> Option<SpanId> {
        // LoopStarted/LoopFinished refine the enclosing step invocation.
        let id = self.active().span;
        self.recorder.attribute(id, Attribute::LoopLimit(limit));
        id
    }

    fn wait(&mut self, index: usize, interval: u64) -> Option<SpanId> {
        let id = self.active().span;
        if self.engine.is_some() {
            // The measured wait arrives on resumption of the kernel.
            return id;
        }
        self.recorder.event(
            id,
            "flow.loop.wait",
            &[Attribute::Iteration(index), Attribute::IntervalMs(interval)],
        );
        id
    }

    fn loop_end(&mut self, reason: LoopFinishReason, executed: usize) -> Option<SpanId> {
        let id = self.active().span;
        if let Some(id) = id {
            self.recorder.trace.spans[id.index()].loop_finish_reason = Some(reason);
        }
        self.recorder.attribute(id, Attribute::Executed(executed));
        id
    }

    fn kernel_failure(&mut self, id: Option<SpanId>, failure: &IterationFailure) {
        self.failure(id, failure.origin, category(&failure.code), Some(failure));
    }

    fn failure(
        &mut self,
        id: Option<SpanId>,
        origin: FailureOrigin,
        category: &'static str,
        source: Option<&IterationFailure>,
    ) {
        self.recorder.trace.summary.failure_count += 1;
        if self.recorder.trace.summary.first_failure.is_none() {
            let mut iteration = [None; 3];
            let step = if let Some(failure) = source {
                for (slot, at) in iteration.iter_mut().zip(&failure.iteration) {
                    *slot = Some(at.index);
                }
                (origin == FailureOrigin::Step).then_some(failure.failed_step.as_str())
            } else if origin == FailureOrigin::Step {
                // Legacy StepOutcome carries no IterationFailure.
                let path = self
                    .frames
                    .iter()
                    .take(self.depth)
                    .filter_map(|frame| frame.iteration);
                for (slot, index) in iteration.iter_mut().zip(path) {
                    *slot = Some(index);
                }
                self.active().step
            } else {
                None
            };
            self.recorder.trace.summary.first_failure = Some(TraceFailure {
                span_id: id,
                step_id: step.and_then(|id| self.ordinal(id)),
                iteration,
                origin,
                category,
            });
        }
        if !self.recorder.event(
            id,
            "flow.failure",
            &[
                Attribute::ErrorOrigin(origin),
                Attribute::ErrorCategory(category),
            ],
        ) {
            self.recorder.trace.summary.omitted.failures += 1;
        }
    }

    fn step_failure(&mut self, failure: &IterationFailure) -> Projection {
        // A condition can fail before StepStarted. A propagated child error
        // can also replay a loop's earlier failure. Check the full path.
        let path = self
            .frames
            .iter()
            .take(self.depth + 1)
            .filter_map(|frame| Some((frame.step?, frame.iteration?)));
        if self.active().reported
            || !path.eq(failure
                .iteration
                .iter()
                .map(|at| (at.step_id.as_str(), at.index)))
        {
            return Projection::NoChange;
        }
        if self.depth == 0 || self.active().iteration.is_some() {
            self.push(&failure.failed_step, None);
        }
        let frame = self.active();
        if let Some(frame) = self.frames.get_mut(self.depth) {
            frame.reported = true;
        }
        self.status(frame.span, false);
        self.kernel_failure(frame.span, failure);
        Projection::for_span(frame.span)
    }

    fn reconcile(&mut self, failures: &[IterationFailure], frame: Frame<'_>) {
        // The kernel appends failures in execution order. Iteration reports
        // repeat the subtree's prefix (including nested iterations), and the
        // final report repeats the run prefix before any output/finish errors.
        // Count even omitted failures, without an unbounded set of raw keys.
        let observed = self.recorder.trace.summary.failure_count - frame.failures_at_start;
        for failure in failures.iter().skip(observed) {
            self.kernel_failure(frame.span, failure);
        }
    }

    fn complete(
        &mut self,
        outcome: RunOutcome,
        duration: Option<u64>,
        outputs: usize,
    ) -> Option<SpanId> {
        self.recorder.trace.summary.outcome = Some(outcome);
        let root = self.frames[0].span;
        if let (Some(id), Some(ms)) = (root, duration) {
            self.recorder.trace.spans[id.index()].duration_ms = Some(ms);
        }
        if outcome != RunOutcome::Cancelled {
            self.status(root, outcome != RunOutcome::Failed);
        }
        self.recorder.attribute(root, Attribute::Outcome(outcome));
        self.recorder
            .attribute(root, Attribute::OutputCount(outputs));
        root
    }

    fn kernel(&mut self, event: &K, run: Option<&MultiRun<'_>>) -> Projection {
        let span = match event {
            K::FlowStarted { .. } => self.frames[0].span,
            K::StepStarted { step_id } => self.push(step_id, None),
            K::StepSkipped { step_id } => self.skip(step_id),
            K::StepFailed { failure } => return self.step_failure(failure),
            K::StepFinished { success, .. } => self.pop(*success),
            K::LoopStarted { limit, .. } => self.loop_start(*limit),
            K::IterationStarted { step_id, index } => self.push(step_id, Some(*index)),
            K::IterationFinished { failures, .. } => {
                self.reconcile(failures, self.active());
                self.pop(failures.is_empty())
            }
            K::LoopWaiting {
                index, interval_ms, ..
            } => self.wait(*index, *interval_ms),
            K::LoopFinished {
                total_executed,
                reason,
                ..
            } => self.loop_end(*reason, *total_executed),
            K::OutputExported { name, value, .. } => self.kernel_output(name, value, run),
            K::Log { .. } => return Projection::NoChange,
            K::FlowFinished { report } => {
                self.reconcile(&report.failures, self.frames[0]);
                self.complete(
                    report.outcome,
                    Some(report.elapsed_ms),
                    report.outputs.len(),
                )
            }
        };
        Projection::for_span(span)
    }
}

fn category(code: &str) -> &'static str {
    match code {
        "SqlAssertion" => "sql_assertion",
        "SqlDriver" => "sql_driver",
        "SqlType" => "sql_type",
        "SqlTransaction" | "SqlTransactionFailed" | "SqlUnclosedTransaction" => "sql_transaction",
        "SqlLifecycle" | "SqlDatasource" => "sql_lifecycle",
        "HttpCheck" => "http_check",
        "HttpRequest" | "HttpSigning" => "http_request",
        "HttpTransport" => "http_transport",
        "HttpExport" => "http_export",
        "ConditionFailed" => "condition_failed",
        "FailureCondition" => "failure_condition",
        "UnavailableInput" => "unavailable_input",
        "UnavailableOutput" => "unavailable_output",
        "UnavailableCarry" => "unavailable_carry",
        "InvalidItems" => "invalid_items",
        "MaxIterations" => "max_iterations",
        "Timeout" => "timeout",
        "Cancelled" => "cancelled",
        _ => "other",
    }
}
