use super::*;
use crate::observation::*;
use std::{cell::Cell, sync::atomic::AtomicUsize};

// Independent of the expression budget. Keep room for the end of every
// admitted operation even when a single transform consumes all the detail.
const MAX_INVOCATIONS: usize = 16_384;
const MAX_DETAILS: usize = 65_536;
const MAX_BINDINGS: usize = 4096;
const MAX_FIELD_BYTES: usize = 256;
const MAX_EXPRESSION_DETAILS: usize = 128;

pub(super) struct Observations(Option<Box<State>>);

struct State {
    observer: Arc<dyn RunObserver>,
    clock: Arc<dyn Clock>,
    epoch: u64,
    normalize: bool,
    invocations: usize,
    // Only the active lexical path, bounded by the compiler's loop depth.
    active: Vec<Invocation>,
    waiting: Option<(Site, u64, u64)>,
    decisions: AtomicUsize,
    reads: AtomicUsize,
    omitted_decisions: AtomicUsize,
    omitted_reads: AtomicUsize,
}

#[derive(Clone, Copy)]
pub(super) struct Invocation {
    pub site: Site,
    offset_ms: u64,
}

impl Invocation {
    pub fn in_iteration(mut self, iteration: Self) -> Self {
        self.site.iteration = iteration.site.iteration;
        self
    }
}

impl State {
    fn offset(&self) -> u64 {
        if self.normalize {
            0
        } else {
            self.clock.monotonic_ms().saturating_sub(self.epoch)
        }
    }
}

impl Observations {
    pub fn new(handle: ObserverHandle, env: &FlowSessionEnvironment, epoch: u64) -> Self {
        Self(handle.start().map(|observer| {
            Box::new(State {
                observer,
                clock: env.clock.clone(),
                epoch,
                normalize: env.normalize_durations,
                invocations: 0,
                active: Vec::new(),
                waiting: None,
                decisions: Default::default(),
                reads: Default::default(),
                omitted_decisions: Default::default(),
                omitted_reads: Default::default(),
            })
        }))
    }

    pub fn start(
        &mut self,
        parent: Option<Invocation>,
        operation: Operation,
    ) -> Option<Invocation> {
        let state = self.0.as_mut()?;
        state.invocations += 1;
        if state.invocations > MAX_INVOCATIONS {
            return None;
        }
        let id = InvocationId(state.invocations);
        let site = Site {
            invocation: id,
            iteration: match operation {
                Operation::Iteration(index) => Some(Iteration { id, index }),
                _ => parent.and_then(|p| p.site.iteration),
            },
        };
        let offset_ms = if operation == Operation::Flow {
            0
        } else {
            state.offset()
        };
        state.observer.observe(Observation::Started {
            site,
            parent: parent.map(|p| p.site.invocation),
            operation,
            offset_ms,
        });
        let invocation = Invocation { site, offset_ms };
        if operation != Operation::Flow {
            state.active.push(invocation);
        }
        Some(invocation)
    }

    // Actions close before sending their result events. The step wrapper
    // handles early exits (e.g. an unavailable read) that bypass those sites.
    pub fn finish(&mut self, invocation: Option<Invocation>) {
        let (Some(state), Some(invocation)) = (&mut self.0, invocation) else {
            return;
        };
        if state
            .active
            .last()
            .is_some_and(|last| last.site == invocation.site)
        {
            state.active.pop();
            state.observer.observe(Observation::Finished {
                invocation: invocation.site.invocation,
                duration_ms: state.offset().saturating_sub(invocation.offset_ms),
            });
        }
    }

    pub fn cancel(&mut self) {
        self.finish_wait();
        if let Some(state) = &mut self.0 {
            let end = state.offset();
            while let Some(invocation) = state.active.pop() {
                state.observer.observe(Observation::Finished {
                    invocation: invocation.site.invocation,
                    duration_ms: end.saturating_sub(invocation.offset_ms),
                });
            }
        }
    }

    pub fn complete(&self, root: Option<Invocation>, duration_ms: u64) {
        if let (Some(state), Some(root)) = (&self.0, root) {
            let invocations = state.invocations.saturating_sub(MAX_INVOCATIONS);
            let decisions = state.omitted_decisions.load(Ordering::Relaxed);
            let reads = state.omitted_reads.load(Ordering::Relaxed);
            if invocations != 0 || decisions != 0 || reads != 0 {
                state.observer.observe(Observation::Omitted {
                    invocations,
                    decisions,
                    reads,
                });
            }
            state.observer.observe(Observation::Finished {
                invocation: root.site.invocation,
                duration_ms,
            });
        }
    }

    pub fn begin_wait(&mut self, owner: Option<Invocation>, start: u64, interval_ms: u64) {
        if let (Some(state), Some(owner)) = (&mut self.0, owner) {
            let offset_ms = if state.normalize {
                0
            } else {
                start.saturating_sub(state.epoch)
            };
            state.waiting = Some((owner.site, offset_ms, interval_ms));
        }
    }

    pub fn finish_wait(&mut self) {
        let Some(state) = &mut self.0 else { return };
        if let Some((site, offset_ms, interval_ms)) = state.waiting.take() {
            state.observer.observe(Observation::Wait {
                site,
                offset_ms,
                interval_ms,
                elapsed_ms: state.offset().saturating_sub(offset_ms),
            });
        }
    }

    pub fn termination(&self, site: Option<Invocation>, reason: LoopFinishReason) {
        let (operator, error) = match reason {
            LoopFinishReason::Timeout => (Operator::Deadline, DecisionError::Timeout),
            LoopFinishReason::MaxIterations => {
                (Operator::IterationLimit, DecisionError::MaxIterations)
            }
            _ => return,
        };
        self.decision(
            site,
            Field::Termination,
            operator,
            DecisionResult::Error(error),
        );
    }

    pub fn decision(
        &self,
        owner: Option<Invocation>,
        field: Field,
        operator: Operator,
        result: DecisionResult,
    ) {
        if let (Some(state), Some(owner)) = (&self.0, owner) {
            if state.decisions.fetch_add(1, Ordering::Relaxed) < MAX_DETAILS {
                state.observer.observe(Observation::Decision {
                    site: owner.site,
                    field,
                    operator,
                    result,
                    offset_ms: state.offset(),
                });
            } else {
                state.omitted_decisions.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn read(
        &self,
        owner: Option<Invocation>,
        field: Field,
        source: Option<Binding>,
        available: Option<bool>,
    ) {
        if let (Some(state), Some(owner)) = (&self.0, owner) {
            if let Some(source) = source {
                if state.reads.fetch_add(1, Ordering::Relaxed) < MAX_DETAILS {
                    state.observer.observe(Observation::Read {
                        site: owner.site,
                        field,
                        source,
                        available,
                        offset_ms: state.offset(),
                    });
                    return;
                }
            }
            state.omitted_reads.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
struct Producer {
    id: InvocationId,
    plan: Arc<StepPlan>,
    private_guard: bool,
}

// Lexical metadata follows the same save/restore as the execution bindings.
#[derive(Clone, Default)]
pub(super) struct Origins {
    inputs: BTreeMap<String, Binding>,
    producers: BTreeMap<String, Producer>,
    pub private: bool,
}

impl Origins {
    pub fn new(plan: &FlowPlan) -> Box<Self> {
        let mut origins = Self::default();
        for (ordinal, input) in plan.inputs.iter().take(MAX_BINDINGS).enumerate() {
            origins.input(
                &input.name,
                Binding {
                    kind: BindingKind::Input,
                    producer: None,
                    ordinal: Some(ordinal),
                },
            );
        }
        Box::new(origins)
    }

    pub fn input(&mut self, name: &str, binding: Binding) {
        if name.len() <= MAX_FIELD_BYTES
            && (self.inputs.len() < MAX_BINDINGS || self.inputs.contains_key(name))
        {
            self.inputs.insert(name.into(), binding);
        }
    }

    pub fn enter_loop(&mut self, step: &str) {
        self.private |= self.producers.get(step).is_none_or(|p| p.private_guard);
    }

    fn output(&self, step: &str, name: &str) -> Option<Binding> {
        let producer = self.producers.get(step)?;
        let (kind, ordinal) = match &producer.plan.action {
            ActionPlan::Domain { writes, .. } => (
                BindingKind::Output,
                writes.keys().take(MAX_BINDINGS).position(|key| key == name),
            ),
            ActionPlan::ForEach { collect, .. } => (
                BindingKind::Collection,
                collect
                    .iter()
                    .take(MAX_BINDINGS)
                    .position(|c| c.name == name),
            ),
            _ => return None,
        };
        Some(Binding {
            kind,
            producer: Some(producer.id),
            ordinal: Some(ordinal?),
        })
    }

    // A skipped or failed output has no FlowValue to inspect. Also consult
    // the declaration, including the inspection policy for legacy exports.
    fn protected(&self, context: &Bindings, reference: &Reference) -> bool {
        let (step, name) = match reference {
            Reference::Output(step, name) => (step.as_str(), name.as_str()),
            Reference::Symbol(name)
                if !context.inputs.contains_key(name) && !is_builtin_variable(name) =>
            {
                let Some(parts) = name.split_once('.') else {
                    return true;
                };
                parts
            }
            Reference::Input(name) | Reference::Symbol(name) => {
                return name.len() > MAX_FIELD_BYTES || sensitive_name(name);
            }
        };
        self.protected_output(step, name)
    }

    fn protected_output(&self, step: &str, name: &str) -> bool {
        let Some(producer) = self.producers.get(step) else {
            return true;
        };
        let plan = &producer.plan;
        producer.private_guard
            || plan.sensitive
            || name.len() > MAX_FIELD_BYTES
            || sensitive_name(name)
            || match &plan.action {
                ActionPlan::Domain { writes, .. } => writes.get(name).is_none_or(|w| w.sensitive),
                ActionPlan::ForEach { sensitivity, .. } => {
                    sensitivity.get(name).copied().unwrap_or(true)
                }
                ActionPlan::RepeatUntil { .. } => true,
            }
    }

    fn source(&self, context: &Bindings, reference: &Reference) -> Option<Binding> {
        let name = match reference {
            Reference::Symbol(name)
                if !context.inputs.contains_key(name) && !is_builtin_variable(name) =>
            {
                let (step, name) = name.split_once('.')?;
                return self.output(step, name);
            }
            Reference::Input(name) | Reference::Symbol(name) => name,
            Reference::Output(step, name) => return self.output(step, name),
        };
        if context.inputs.contains_key(name) {
            return self.inputs.get(name).copied();
        }
        Some(Binding {
            kind: BindingKind::Builtin,
            producer: None,
            ordinal: Some(
                [
                    "$timestamp",
                    "$timestamp_ms",
                    "$uuid",
                    "$guid",
                    "$randomInt",
                ]
                .iter()
                .position(|n| n == name)?,
            ),
        })
    }
}

impl Bindings {
    pub(super) fn protected_output(
        &self,
        step: &str,
        name: &str,
        value: Option<&FlowValue>,
    ) -> bool {
        self.control_sensitive
            || self.sensitive_steps.contains(step)
            || value.is_some_and(FlowValue::is_sensitive)
            || self
                .origins
                .as_ref()
                .is_none_or(|o| o.private || o.protected_output(step, name))
    }

    pub(super) fn source_output(&self, step: &str, name: &str) -> Option<Binding> {
        self.origins.as_ref()?.output(step, name)
    }
}

// Only real calls to resolve reach this adapter. Sensitivity queries never
// become reads, including the conservative analysis of unused branches.
struct Evaluation<'a> {
    context: &'a Bindings,
    observations: &'a Observations,
    owner: Option<Invocation>,
    field: Field,
    private: Cell<bool>,
    remaining: Cell<usize>,
}

impl Evaluation<'_> {
    // Use a fresh bounded analysis even for v1. Its execution path keeps
    // the legacy limits and never sees this observer's budget or errors.
    fn protect_legacy(&self, inspect: impl FnOnce(&mut Analysis) -> Result<(), String>) {
        if !self.context.legacy || self.private.get() {
            return;
        }
        let mut analysis = Analysis::default();
        if inspect(&mut analysis).is_err() {
            self.private.set(true);
            if let Some(state) = &self.observations.0 {
                state.omitted_decisions.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.protect(analysis.sensitive, &analysis.references);
        }
    }

    fn admit(&self, decision: bool) -> bool {
        if self.private.get() {
            return false;
        }
        if let Some(remaining) = self.remaining.get().checked_sub(1) {
            self.remaining.set(remaining);
            return true;
        }
        if let Some(state) = &self.observations.0 {
            let counter = if decision {
                &state.omitted_decisions
            } else {
                &state.omitted_reads
            };
            counter.fetch_add(1, Ordering::Relaxed);
        }
        false
    }
}

impl Resolver for Evaluation<'_> {
    fn legacy(&self) -> bool {
        self.context.legacy
    }
    fn sensitive(&self, reference: &Reference) -> bool {
        self.context.sensitive(reference)
    }
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        self.context.inspection_sensitive(reference)
    }
    fn resolve(&self, reference: &Reference) -> Result<FlowValue, String> {
        let result = self.context.resolve(reference);
        if self.admit(false) {
            let source = self
                .context
                .origins
                .as_ref()
                .and_then(|o| o.source(self.context, reference));
            self.observations
                .read(self.owner, self.field, source, Some(result.is_ok()));
        }
        result
    }
    fn failures(&self) -> FlowValue {
        if self.admit(false) {
            self.observations.read(
                self.owner,
                self.field,
                Some(Binding {
                    kind: BindingKind::IterationFailures,
                    producer: self.owner.and_then(|o| o.site.iteration.map(|i| i.id)),
                    ordinal: None,
                }),
                Some(true),
            );
        }
        self.context.failures()
    }
    fn fallback(&self, operator: Operator, result: DecisionResult) {
        if self.admit(true) {
            self.observations
                .decision(self.owner, self.field, operator, result);
        }
    }
    fn protect(&self, sensitive: bool, references: &BTreeSet<Reference>) {
        if sensitive
            || references.iter().any(|r| {
                self.sensitive(r)
                    || self.inspection_sensitive(r)
                    || self
                        .context
                        .origins
                        .as_ref()
                        .is_some_and(|o| o.protected(self.context, r))
            })
        {
            self.private.set(true);
        }
    }
}

impl Observations {
    fn evaluation<'a>(
        &'a self,
        owner: Option<Invocation>,
        context: &'a Bindings,
        field: Field,
    ) -> Evaluation<'a> {
        Evaluation {
            context,
            observations: self,
            owner,
            field,
            private: Cell::new(
                context.control_sensitive || context.origins.as_ref().is_some_and(|o| o.private),
            ),
            remaining: Cell::new(MAX_EXPRESSION_DETAILS),
        }
    }

    pub fn lazy_read(
        &self,
        owner: Option<Invocation>,
        context: &Bindings,
        reads: &Reads,
        name: &str,
        value: &ValueReference,
    ) -> Result<FlowValue, String> {
        if owner.is_some() {
            if let Some(index) = reads.keys().take(MAX_BINDINGS).position(|key| key == name) {
                return self.value(owner, context, Field::Read(index), value);
            }
            if let Some(state) = &self.0 {
                state.omitted_reads.fetch_add(1, Ordering::Relaxed);
            }
        }
        value.evaluate(context)
    }

    pub fn value(
        &self,
        owner: Option<Invocation>,
        context: &Bindings,
        field: Field,
        value: &ValueReference,
    ) -> Result<FlowValue, String> {
        if owner.is_none() {
            return value.evaluate(context);
        }
        let evaluation = self.evaluation(owner, context, field);
        evaluation.protect_legacy(|analysis| analysis.value(value, 0));
        let result = value.evaluate(&evaluation);
        if matches!(field, Field::Items | Field::CarryInitial(_)) {
            let decision = match &result {
                _ if evaluation.private.get() => DecisionResult::Redacted,
                Err(_) => DecisionResult::Error(DecisionError::Evaluation),
                Ok(v) if v.is_sensitive() => DecisionResult::Redacted,
                Ok(v) if field == Field::Items && !matches!(v.value(), FlowValueKind::Array(_)) => {
                    DecisionResult::Error(DecisionError::InvalidItems)
                }
                Ok(_) => DecisionResult::Resolved,
            };
            self.decision(owner, field, value.operator(), decision);
        }
        result
    }

    // Register even unguarded steps. Keep guard privacy with the producer
    // before the caller can leave via a skip or condition error.
    pub fn step_guard(
        &self,
        owner: Option<Invocation>,
        context: &mut Bindings,
        step: &Arc<StepPlan>,
    ) -> Option<Result<bool, String>> {
        let guard = step
            .when
            .as_ref()
            .map(|when| self.evaluate_condition(owner, context, Field::When, when));
        if let (Some(origins), Some(invocation)) = (&mut context.origins, owner) {
            if step.id.len() <= MAX_FIELD_BYTES && origins.producers.len() < MAX_BINDINGS {
                origins.producers.insert(
                    step.id.clone(),
                    Producer {
                        id: invocation.site.invocation,
                        plan: step.clone(),
                        private_guard: guard.as_ref().is_some_and(|(_, private)| *private),
                    },
                );
            } else if let Some(state) = &self.0 {
                state.omitted_reads.fetch_add(1, Ordering::Relaxed);
            }
        }
        guard.map(|(result, _)| result)
    }

    pub fn condition(
        &self,
        owner: Option<Invocation>,
        context: &Bindings,
        field: Field,
        condition: &ConditionExpr,
    ) -> Result<bool, String> {
        self.evaluate_condition(owner, context, field, condition).0
    }

    fn evaluate_condition(
        &self,
        owner: Option<Invocation>,
        context: &Bindings,
        field: Field,
        condition: &ConditionExpr,
    ) -> (Result<bool, String>, bool) {
        if owner.is_none() {
            return (condition.evaluate(context), false);
        }
        let evaluation = self.evaluation(owner, context, field);
        evaluation.protect_legacy(|analysis| analysis.condition(condition, 0));
        let result = condition.evaluate(&evaluation);
        let decision = if evaluation.private.get() {
            DecisionResult::Redacted
        } else {
            match result {
                Ok(value) => DecisionResult::Boolean(value),
                Err(_) => DecisionResult::Error(DecisionError::Evaluation),
            }
        };
        self.decision(owner, field, condition.operator(), decision);
        (result, evaluation.private.get())
    }
}
