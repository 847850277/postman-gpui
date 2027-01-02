mod observe;
use crate::{
    expression::{Analysis, Reference, Resolver},
    inspection::sensitive_name,
    observation::{
        Binding, BindingKind, DecisionError, DecisionResult, Field, ObserverHandle, Operation,
        Operator,
    },
    plan::{ActionPlan, StepPlan},
    *,
};
use futures::{
    channel::mpsc,
    future::{select, BoxFuture, Either},
    task::AtomicWaker,
    SinkExt, Stream, StreamExt,
};
use observe::{Invocation, Observations, Origins};
use std::{
    collections::{BTreeMap, BTreeSet},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn is_builtin_variable(name: &str) -> bool {
    matches!(
        name,
        "$timestamp" | "$timestamp_ms" | "$uuid" | "$guid" | "$randomInt"
    )
}
/// Wall time, monotonic deadlines, and sleep share an injectable clock. Virtual
/// clocks must advance monotonically and wake sleepers when deadlines elapse.
pub trait Clock: Send + Sync {
    fn unix_time_ms(&self) -> u64;
    fn monotonic_ms(&self) -> u64;
    fn sleep(&self, milliseconds: u64) -> BoxFuture<'static, ()>;
}
pub struct SystemClock {
    epoch: Instant,
}
impl Default for SystemClock {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}
impl Clock for SystemClock {
    fn unix_time_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64
    }
    fn monotonic_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
    fn sleep(&self, milliseconds: u64) -> BoxFuture<'static, ()> {
        Box::pin(futures_timer::Delay::new(Duration::from_millis(
            milliseconds,
        )))
    }
}
pub trait RandomProvider: Send + Sync {
    fn uuid(&self) -> uuid::Uuid;
    /// The runtime normalizes to the v1 range 0..1000.
    fn random_int(&self) -> u64;
}
#[derive(Default)]
pub struct SystemRandom;
impl RandomProvider for SystemRandom {
    fn uuid(&self) -> uuid::Uuid {
        uuid::Uuid::new_v4()
    }
    fn random_int(&self) -> u64 {
        use std::{
            collections::hash_map::RandomState,
            hash::{BuildHasher, Hasher},
        };
        RandomState::new().build_hasher().finish() % 1000
    }
}
/// Hooks run in the caller's stream polling task. Finish is awaited for normal
/// completion/failure/explicit cancellation, including a failed or cancelled start.
/// Direct stream drop cannot await hooks: resources must provide synchronous safety.
pub trait RunHooks: Send + Sync {
    /// Refresh a host's inspection view before domain execution and value events.
    /// These raw lexical values are for authorized projection/redaction only;
    /// domain execution dependencies must still be declared in `StepContract::reads`.
    fn on_inspection_context(
        &self,
        _inputs: &FlowInputs,
        _outputs: &BTreeMap<(String, String), FlowValue>,
    ) {
    }

    fn on_run_start<'a>(
        &'a self,
        _resources: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async { Ok(()) })
    }
    fn on_run_finish<'a>(
        &'a self,
        _outcome: RunOutcome,
        _resources: &'a mut ResourceBag,
    ) -> BoxFuture<'a, Result<(), StepError>> {
        Box::pin(async { Ok(()) })
    }
}
struct NoHooks;
impl RunHooks for NoHooks {}
#[derive(Clone)]
pub struct FlowSessionEnvironment {
    pub inputs: FlowInputs,
    pub clock: Arc<dyn Clock>,
    pub random: Arc<dyn RandomProvider>,
    pub hooks: Arc<dyn RunHooks>,
    /// Normalize report duration to zero without disabling real/virtual deadlines.
    pub normalize_durations: bool,
}
impl Default for FlowSessionEnvironment {
    fn default() -> Self {
        Self {
            inputs: BTreeMap::new(),
            clock: Arc::new(SystemClock::default()),
            random: Arc::new(SystemRandom),
            hooks: Arc::new(NoHooks),
            normalize_durations: false,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowError {
    pub message: String,
}
impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for FlowError {}

#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancelState>,
}
#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    waker: AtomicWaker,
}
impl CancellationToken {
    /// Signals cancellation; keep polling, or call RunStream::cancel, to await finish.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        self.inner.waker.wake();
    }
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }
    async fn cancelled(&self) {
        futures::future::poll_fn(|cx| {
            self.inner.waker.register(cx.waker());
            if self.is_cancelled() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }
}
/// Lazy, bounded event stream. No spawned task survives this value. Dropping it
/// drops the in-flight future and resource bag synchronously. Explicit cancel
/// drives the stream through on_run_finish and returns the terminal report.
pub struct RunStream {
    observer: ObserverHandle,
    receiver: mpsc::Receiver<FlowEvent>,
    driver: Option<BoxFuture<'static, RunReport>>,
    cancellation: CancellationToken,
    report: Option<RunReport>,
}
impl RunStream {
    /// Attach an optional observer before the first poll.
    pub fn observer_handle(&self) -> ObserverHandle {
        self.observer.clone()
    }
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }
    pub fn report(&self) -> Option<&RunReport> {
        self.report.as_ref()
    }
    pub async fn cancel(&mut self) -> RunReport {
        self.cancellation.cancel();
        while self.next().await.is_some() {}
        self.report.clone().expect("driver completed")
    }
}
impl Stream for RunStream {
    type Item = FlowEvent;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(driver) = self.driver.as_mut() {
            if let Poll::Ready(report) = driver.as_mut().poll(cx) {
                self.report = Some(report);
                self.driver = None;
            }
        }
        Pin::new(&mut self.receiver).poll_next(cx)
    }
}
impl Drop for RunStream {
    fn drop(&mut self) {
        self.cancellation.cancel();
        // Drop the future first: cancel its borrows before resources are destroyed.
        self.driver.take();
    }
}

pub fn execute_flow(
    plan: FlowPlan,
    environment: FlowSessionEnvironment,
) -> Result<RunStream, FlowError> {
    let mut inputs = BTreeMap::new();
    for name in environment.inputs.keys() {
        if !plan.inputs.iter().any(|i| &i.name == name) {
            return Err(FlowError {
                message: "provided input is not declared by the plan".into(),
            });
        }
    }
    for input in &plan.inputs {
        let value = environment
            .inputs
            .get(&input.name)
            .cloned()
            .or_else(|| input.default.clone())
            .ok_or_else(|| FlowError {
                message: format!("required input '{}' is missing", input.name),
            })?;
        let value = value.taint(input.sensitive || (!plan.legacy && sensitive_name(&input.name)));
        inputs.insert(
            input.name.clone(),
            if plan.legacy {
                value.taint_inspection(sensitive_name(&input.name))
            } else {
                value
            },
        );
    }
    let context = Bindings {
        origins: None,
        legacy: plan.legacy,
        inputs,
        outputs: BTreeMap::new(),
        sensitive_steps: BTreeSet::new(),
        failures: vec![],
        control_sensitive: false,
        clock: environment.clock.clone(),
        random: environment.random.clone(),
    };
    let (sender, receiver) = mpsc::channel(0);
    let cancellation = CancellationToken::default();
    let observer = ObserverHandle::default();
    let driver = Box::pin(drive(
        observer.clone(),
        plan,
        environment,
        context,
        sender,
        cancellation.clone(),
    ));
    Ok(RunStream {
        observer,
        receiver,
        driver: Some(driver),
        cancellation,
        report: None,
    })
}
#[derive(Clone)]
struct Bindings {
    origins: Option<Box<Origins>>,
    legacy: bool,
    inputs: FlowInputs,
    outputs: BTreeMap<(String, String), FlowValue>,
    // Availability and sensitivity are independent: skipped/failed outputs can
    // still taint a coalesce fallback. Loops restore this with their outer scope
    // before each iteration, independently of run-wide redaction patterns.
    sensitive_steps: BTreeSet<String>,
    failures: Vec<IterationFailure>,
    control_sensitive: bool,
    clock: Arc<dyn Clock>,
    random: Arc<dyn RandomProvider>,
}
impl Resolver for Bindings {
    fn legacy(&self) -> bool {
        self.legacy
    }
    fn resolve(&self, r: &Reference) -> Result<FlowValue, String> {
        match r {
            Reference::Symbol(name) => {
                if self.inputs.contains_key(name) || is_builtin_variable(name) {
                    self.resolve(&Reference::Input(name.clone()))
                } else if let Some((step, output)) = name.split_once('.') {
                    self.resolve(&Reference::Output(step.into(), output.into()))
                } else {
                    Err(if self.legacy {
                        format!("input `{name}` is not bound")
                    } else {
                        "calc reference is unavailable".into()
                    })
                }
            }
            Reference::Input(name) => self
                .inputs
                .get(name)
                .cloned()
                .or_else(|| match name.as_str() {
                    "$timestamp" => {
                        Some(FlowValue::from((self.clock.unix_time_ms() / 1000) as i128))
                    }
                    "$timestamp_ms" => Some(FlowValue::from(self.clock.unix_time_ms() as i128)),
                    "$uuid" | "$guid" => Some(FlowValue::from(self.random.uuid().to_string())),
                    "$randomInt" => Some(FlowValue::from((self.random.random_int() % 1000) as i64)),
                    _ => None,
                })
                .ok_or_else(|| {
                    if self.legacy {
                        format!("input `{name}` is not bound")
                    } else {
                        "input is unavailable".into()
                    }
                }),
            Reference::Output(step, name) => self
                .outputs
                .get(&(step.clone(), name.clone()))
                .cloned()
                .ok_or_else(|| {
                    if self.legacy {
                        format!("output `{step}.{name}` is not available at runtime")
                    } else {
                        "step output is unavailable (failed or skipped step)".into()
                    }
                }),
        }
    }
    fn sensitive(&self, r: &Reference) -> bool {
        match r {
            Reference::Symbol(name) => {
                if self.inputs.contains_key(name) {
                    self.sensitive(&Reference::Input(name.clone()))
                } else {
                    name.split_once('.').is_some_and(|(s, n)| {
                        self.sensitive(&Reference::Output(s.into(), n.into()))
                    })
                }
            }
            Reference::Input(n) => self.inputs.get(n).is_some_and(|v| {
                if self.legacy {
                    v.is_legacy_sensitive()
                } else {
                    v.is_sensitive()
                }
            }),
            Reference::Output(s, n) => {
                self.sensitive_steps.contains(s)
                    || self.outputs.get(&(s.clone(), n.clone())).is_some_and(|v| {
                        if self.legacy {
                            v.is_legacy_sensitive()
                        } else {
                            v.is_sensitive()
                        }
                    })
            }
        }
    }
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        match reference {
            Reference::Input(name) => self.inputs.get(name).is_some_and(FlowValue::is_sensitive),
            Reference::Output(step, name) => self
                .outputs
                .get(&(step.clone(), name.clone()))
                .is_some_and(FlowValue::is_sensitive),
            Reference::Symbol(name) => self
                .inputs
                .get(name)
                .map(FlowValue::is_sensitive)
                .unwrap_or_else(|| {
                    name.split_once('.').is_some_and(|(s, n)| {
                        self.outputs
                            .get(&(s.into(), n.into()))
                            .is_some_and(FlowValue::is_sensitive)
                    })
                }),
        }
    }
    fn failures(&self) -> FlowValue {
        FlowValue::from_json(serde_json::to_value(&self.failures).expect("failure metadata"))
    }
}
impl Bindings {
    fn legacy_redact(&self, message: &str) -> String {
        let mut secrets = self
            .inputs
            .values()
            .chain(self.outputs.values())
            .filter(|v| v.is_legacy_sensitive())
            .flat_map(|v| {
                let raw = v.legacy_text();
                let encoded = if raw.is_empty() {
                    String::new()
                } else {
                    v.to_legacy_json().to_string()
                };
                let unquoted =
                    if encoded.len() >= 2 && encoded.starts_with('"') && encoded.ends_with('"') {
                        encoded[1..encoded.len() - 1].to_owned()
                    } else {
                        String::new()
                    };
                [raw, encoded, unquoted]
            })
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        secrets
            .into_iter()
            .fold(message.to_owned(), |text, secret| {
                text.replace(&secret, "[REDACTED]")
            })
    }
    fn legacy_expression_sensitive(&self, value: &ValueReference) -> bool {
        let mut analysis = Analysis {
            legacy: true,
            ..Default::default()
        };
        let _ = analysis.value(value, 0);
        analysis.references.iter().any(|r| self.sensitive(r))
    }
    fn value_sensitive(&self, value: &ValueReference) -> bool {
        let mut a = Analysis::default();
        let _ = a.value(value, 0);
        a.sensitive || a.references.iter().any(|r| self.sensitive(r))
    }
    fn condition_sensitive(&self, condition: &ConditionExpr) -> bool {
        let mut a = Analysis::default();
        let _ = a.condition(condition, 0);
        a.sensitive || a.references.iter().any(|r| self.sensitive(r))
    }
}

/// Protect echoes of sensitive sibling values in an offline output snapshot.
/// Apply profile, binding and export sensitivity before calling this helper.
/// The live runner also remembers secrets from other steps in the same run.
pub fn protect_output_aliases(outputs: FlowOutputs) -> FlowOutputs {
    if outputs.values().all(FlowValue::is_sensitive) {
        return outputs;
    }
    let mut redactor = Redactor::default();
    // An alias can sort before the export that marks its value sensitive.
    for value in outputs.values() {
        redactor.remember(value);
    }
    if redactor.secrets.is_empty() && !redactor.exhausted {
        return outputs;
    }
    outputs
        .into_iter()
        .map(|(name, value)| (name, redactor.protect(value)))
        .collect()
}

#[derive(Default)]
struct Redactor {
    secrets: Vec<String>,
    bytes: usize,
    exhausted: bool,
}
impl Redactor {
    fn remember(&mut self, value: &FlowValue) {
        if !value.is_sensitive() {
            return;
        }
        self.remember_kind(value.value());
    }
    fn remember_kind(&mut self, value: &FlowValueKind) {
        match value {
            FlowValueKind::Array(items) => {
                for item in items {
                    self.remember_kind(item.value());
                }
            }
            FlowValueKind::Object(fields) => {
                for value in fields.values() {
                    self.remember_kind(value.value());
                }
            }
            _ => {
                let text = FlowValue::new(value.clone()).as_text();
                if text.is_empty() {
                    return;
                }
                let json = serde_json::to_string(&text).expect("string");
                for text in [text, json] {
                    if self.secrets.contains(&text) {
                        continue;
                    }
                    self.bytes = self.bytes.saturating_add(text.len());
                    if self.bytes > 256 * 1024 || self.secrets.len() >= 2048 {
                        self.exhausted = true;
                        return;
                    }
                    self.secrets.push(text);
                }
            }
        }
    }
    fn contains(&self, text: &str) -> bool {
        self.exhausted || self.secrets.iter().any(|s| text.contains(s))
    }
    fn contains_unescaped_text(&self, value: &FlowValue) -> bool {
        match value.value() {
            FlowValueKind::String(text) => self.contains(text),
            FlowValueKind::Array(items) => items.iter().any(|v| self.contains_unescaped_text(v)),
            FlowValueKind::Object(fields) => fields
                .iter()
                .any(|(key, v)| self.contains(key) || self.contains_unescaped_text(v)),
            _ => false,
        }
    }
    fn protect(&self, value: FlowValue) -> FlowValue {
        if self.exhausted || self.secrets.is_empty() {
            return value.taint(self.exhausted);
        }
        // Keep whole-value matches. JSON escaping can split a secret embedded
        // in a longer string, so also check the original strings in that case.
        let sensitive = match value.value() {
            FlowValueKind::String(text) => self.contains(text),
            _ => {
                let text = value.as_text();
                self.contains(&text)
                    || (text.contains('\\') && self.contains_unescaped_text(&value))
            }
        };
        value.taint(sensitive)
    }
    fn text(&self, text: &str) -> String {
        if self.exhausted {
            return "[REDACTED]".into();
        }
        let mut result = text.to_owned();
        // Longest first avoids partially revealing a longer credential with a shared prefix.
        let mut secrets = self.secrets.iter().collect::<Vec<_>>();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for secret in secrets {
            result = result.replace(secret, "[REDACTED]");
        }
        result
    }
}
struct Runner {
    observations: Observations,
    hooks: Arc<dyn RunHooks>,
    context: Bindings,
    cancellation: CancellationToken,
    resources: ResourceBag,
    sender: mpsc::Sender<FlowEvent>,
    failures: Vec<IterationFailure>,
    path: Vec<IterationLocation>,
    redactor: Redactor,
}
struct ExecutionError {
    // A deadline race inside a domain step belongs to the nearest repeat.
    // Once that repeat handles it, outer loops only propagate the failure.
    pending_deadline: bool,
    error: Option<StepError>,
    reason: LoopFinishReason,
}
impl ExecutionError {
    fn new(code: &str, message: &str, reason: LoopFinishReason) -> Self {
        Self {
            pending_deadline: reason == LoopFinishReason::Timeout,
            error: Some(StepError::new(code, message)),
            reason,
        }
    }
    fn failed() -> Self {
        Self {
            pending_deadline: false,
            error: None,
            reason: LoopFinishReason::StepFailed,
        }
    }
    fn timeout() -> Self {
        Self::new(
            "Timeout",
            "repeat_until timed out",
            LoopFinishReason::Timeout,
        )
    }
}
async fn drive(
    observer: ObserverHandle,
    plan: FlowPlan,
    environment: FlowSessionEnvironment,
    mut context: Bindings,
    sender: mpsc::Sender<FlowEvent>,
    cancel: CancellationToken,
) -> RunReport {
    let started = environment.clock.monotonic_ms();
    let mut observations = Observations::new(observer, &environment, started);
    let root = observations.start(None, Operation::Flow);
    if root.is_some() {
        context.origins = Some(Origins::new(&plan));
    }
    let mut runner = Runner {
        observations,
        hooks: environment.hooks.clone(),
        context,
        cancellation: cancel.clone(),
        resources: ResourceBag::default(),
        sender,
        failures: vec![],
        path: vec![],
        redactor: Redactor::default(),
    };
    for value in runner.context.inputs.values() {
        runner.redactor.remember(value);
    }
    let result = {
        let run = async {
            runner
                .emit(FlowEvent::FlowStarted {
                    name: plan.name.clone(),
                })
                .await;
            if let Err(error) = environment.hooks.on_run_start(&mut runner.resources).await {
                runner.failure(FailureOrigin::RunStart, "$run_start", error, true);
                return Err(ExecutionError::failed());
            }
            runner
                .sequence(&plan.steps, LoopErrorPolicy::FailFast, None, root)
                .await
        };
        if cancel.is_cancelled() {
            None
        } else {
            // Poll cancellation first on every resume, including after an event
            // send yielded to the consumer. Finish hooks remain outside this race.
            match select(Box::pin(cancel.cancelled()), Box::pin(run)).await {
                Either::Left(_) => None,
                Either::Right((result, _)) => Some(result),
            }
        }
    };
    let mut outcome = match result {
        None => RunOutcome::Cancelled,
        Some(Err(error)) if error.reason == LoopFinishReason::Cancelled => RunOutcome::Cancelled,
        Some(Err(_)) => RunOutcome::Failed,
        Some(Ok(())) if runner.context.legacy || runner.failures.is_empty() => {
            RunOutcome::Succeeded
        }
        Some(Ok(())) => RunOutcome::CompletedWithErrors,
    };
    if outcome == RunOutcome::Cancelled {
        runner.observations.cancel();
    }
    let mut outputs = BTreeMap::new();
    if matches!(
        outcome,
        RunOutcome::Succeeded | RunOutcome::CompletedWithErrors
    ) {
        for (index, (output, sensitive)) in plan.outputs.iter().enumerate() {
            match runner.observations.value(
                root.filter(|_| !sensitive),
                &runner.context,
                Field::FlowOutput(index),
                &output.value,
            ) {
                Ok(value) => {
                    outputs.insert(
                        output.name.clone(),
                        if runner.context.legacy {
                            value.taint_inspection(sensitive_name(&output.name))
                        } else {
                            runner.redactor.protect(value.taint(*sensitive))
                        },
                    );
                }
                Err(message) => {
                    // A failed expression has no result value to carry runtime taint.
                    let private = *sensitive
                        || (!runner.context.legacy
                            && runner.context.value_sensitive(&output.value));
                    runner.failure(
                        FailureOrigin::FlowOutput,
                        "$outputs",
                        StepError::new(
                            "UnavailableOutput",
                            if runner.context.legacy {
                                format!("compiled flow output '{}' is unavailable", output.name)
                            } else {
                                format!("outputs.{}: {message}", output.name)
                            },
                        ),
                        private,
                    );
                    outcome = RunOutcome::Failed;
                }
            }
        }
    }
    if let Err(error) = environment
        .hooks
        .on_run_finish(outcome, &mut runner.resources)
        .await
    {
        runner.failure(FailureOrigin::RunFinish, "$run_finish", error, true);
        if outcome != RunOutcome::Cancelled {
            outcome = RunOutcome::Failed;
        }
    }
    // Final events are emitted only after hook completion and synchronous cleanup.
    drop(std::mem::take(&mut runner.resources));
    let report = RunReport {
        outcome,
        outputs,
        failures: runner.failures.clone(),
        elapsed_ms: if environment.normalize_durations {
            0
        } else {
            environment.clock.monotonic_ms().saturating_sub(started)
        },
    };
    runner.observations.complete(root, report.elapsed_ms);
    runner
        .emit(FlowEvent::FlowFinished {
            report: report.clone(),
        })
        .await;
    report
}
impl Runner {
    fn check_cancelled(&self) -> Result<(), ExecutionError> {
        if self.cancellation.is_cancelled() {
            Err(ExecutionError {
                pending_deadline: false,
                error: None,
                reason: LoopFinishReason::Cancelled,
            })
        } else {
            Ok(())
        }
    }
    async fn emit(&mut self, event: FlowEvent) {
        if matches!(
            event,
            FlowEvent::OutputExported { .. } | FlowEvent::FlowFinished { .. }
        ) {
            self.refresh_inspection_context();
        }
        let _ = self.sender.send(event).await;
    }
    fn refresh_inspection_context(&self) {
        self.hooks
            .on_inspection_context(&self.context.inputs, &self.context.outputs);
    }
    fn failure(&mut self, origin: FailureOrigin, step: &str, error: StepError, sensitive: bool) {
        let code = if error.code.len() <= 128
            && error
                .code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            self.redactor.text(&error.code)
        } else {
            "DomainError".into()
        };
        let message = if self.context.legacy {
            self.context.legacy_redact(&error.message.legacy_text())
        } else if sensitive || error.message.is_sensitive() {
            "[REDACTED]".into()
        } else {
            self.redactor.text(&error.message.as_text())
        };
        let failure = IterationFailure {
            origin,
            iteration: self.path.clone(),
            failed_step: step.into(),
            code,
            message,
        };
        if !self.path.is_empty() {
            self.context.failures.push(failure.clone());
        }
        self.failures.push(failure);
    }
    fn sequence<'a>(
        &'a mut self,
        steps: &'a [Arc<StepPlan>],
        policy: LoopErrorPolicy,
        deadline: Option<u64>,
        parent: Option<Invocation>,
    ) -> BoxFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            for step in steps {
                // A hook or executor can signal cancellation within the current
                // poll, before the outer select gets another chance to observe it.
                self.check_cancelled()?;
                if let Err(error) = self.step(step, deadline, parent).await {
                    if policy == LoopErrorPolicy::FailFast
                        || matches!(
                            error.reason,
                            LoopFinishReason::Timeout | LoopFinishReason::Cancelled
                        )
                    {
                        return Err(error);
                    }
                }
            }
            Ok(())
        })
    }
    async fn step(
        &mut self,
        step: &Arc<StepPlan>,
        deadline: Option<u64>,
        parent: Option<Invocation>,
    ) -> Result<(), ExecutionError> {
        let operation = match step.action {
            ActionPlan::Domain { .. } => Operation::Step(step.ordinal),
            ActionPlan::ForEach { .. } => Operation::Loop(step.ordinal, LoopKind::ForEach),
            ActionPlan::RepeatUntil { .. } => Operation::Loop(step.ordinal, LoopKind::RepeatUntil),
        };
        let invocation = self.observations.start(parent, operation);
        let mut sensitive =
            !self.context.legacy && (step.sensitive || self.context.control_sensitive);
        if let Some(when) = &step.when {
            sensitive |= !self.context.legacy && self.context.condition_sensitive(when);
        }
        sensitive |= !self.context.legacy
            && match &step.action {
                ActionPlan::Domain { reads, .. } => reads
                    .values()
                    .any(|value| self.context.value_sensitive(value)),
                ActionPlan::ForEach { items, .. } => self.context.value_sensitive(items),
                ActionPlan::RepeatUntil { carry, .. } => carry
                    .iter()
                    .any(|c| self.context.value_sensitive(&c.initial)),
            };
        if sensitive {
            self.context.sensitive_steps.insert(step.id.clone());
        }
        if let Some(guard) = self
            .observations
            .step_guard(invocation, &mut self.context, step)
        {
            match guard {
                Ok(false) => {
                    self.observations.finish(invocation);
                    self.emit(FlowEvent::StepSkipped {
                        step_id: step.id.clone(),
                    })
                    .await;
                    return Ok(());
                }
                Ok(true) => {}
                Err(message) => {
                    self.observations.finish(invocation);
                    if self.context.legacy {
                        self.emit(FlowEvent::StepStarted {
                            step_id: step.id.clone(),
                        })
                        .await;
                    }
                    let message = if self.context.legacy {
                        format!("failed to evaluate condition: {message}")
                    } else {
                        message
                    };
                    self.failure(
                        FailureOrigin::Step,
                        &step.id,
                        StepError::new("ConditionFailed", message),
                        sensitive,
                    );
                    self.emit(FlowEvent::StepFailed {
                        failure: self.failures.last().expect("recorded failure").clone(),
                    })
                    .await;
                    self.emit(FlowEvent::StepFinished {
                        step_id: step.id.clone(),
                        success: false,
                    })
                    .await;
                    return Err(ExecutionError::failed());
                }
            }
        }
        self.emit(FlowEvent::StepStarted {
            step_id: step.id.clone(),
        })
        .await;
        self.check_cancelled()?;
        let result = if deadline.is_some_and(|d| self.context.clock.monotonic_ms() >= d) {
            Err(ExecutionError::timeout())
        } else {
            self.action(step, sensitive, deadline, invocation).await
        };
        self.observations.finish(invocation);
        if let Err(error) = &result {
            if let Some(error) = &error.error {
                self.failure(FailureOrigin::Step, &step.id, error.clone(), sensitive);
            }
        }
        if result.is_err() {
            if let Some(failure) = self
                .failures
                .iter()
                .rev()
                .find(|f| f.failed_step == step.id)
                .cloned()
            {
                self.emit(FlowEvent::StepFailed { failure }).await;
            }
        }
        self.emit(FlowEvent::StepFinished {
            step_id: step.id.clone(),
            success: result.is_ok(),
        })
        .await;
        result
    }
    async fn action(
        &mut self,
        step: &StepPlan,
        sensitive: bool,
        deadline: Option<u64>,
        invocation: Option<Invocation>,
    ) -> Result<(), ExecutionError> {
        match &step.action {
            ActionPlan::Domain {
                reads,
                writes,
                executor,
            } => {
                let mut bindings = BTreeMap::new();
                let mut taint = sensitive;
                for (ordinal, (name, value)) in reads.iter().enumerate() {
                    if executor.lazy_reads() {
                        break;
                    }
                    let value = self
                        .observations
                        .value(invocation, &self.context, Field::Read(ordinal), value)
                        .map_err(|message| ExecutionError {
                            pending_deadline: false,
                            error: Some(StepError::new(
                                "UnavailableInput",
                                crate::expression::at_expression(
                                    &self.context,
                                    &format!("reads.{name}"),
                                    message,
                                ),
                            )),
                            reason: LoopFinishReason::StepFailed,
                        })?;
                    taint |= value.is_sensitive();
                    bindings.insert(name.clone(), value);
                }
                let resolve = |name: &str| {
                    let value = reads
                        .get(name)
                        .ok_or_else(|| "undeclared read binding".to_owned())?;
                    self.observations
                        .lazy_read(invocation, &self.context, reads, name, value)
                        .map_err(|message| {
                            crate::expression::at_expression(
                                &self.context,
                                &format!("reads.{name}"),
                                message,
                            )
                        })
                };
                let redact = |text: &str| {
                    if self.context.legacy {
                        self.context.legacy_redact(text)
                    } else {
                        self.redactor.text(text)
                    }
                };
                let mut logs = Vec::new();
                self.refresh_inspection_context();
                let future = executor.execute(StepContext {
                    inputs: &bindings,
                    resolve: &resolve,
                    redact: &redact,
                    remaining_ms: deadline
                        .map(|d| d.saturating_sub(self.context.clock.monotonic_ms())),
                    resources: &mut self.resources,
                    failures: &self.context.failures,
                    run_failure_count: self.failures.len(),
                    logs: &mut logs,
                });
                let mut deadline_expired = false;
                let result = if let Some(deadline) = deadline {
                    let sleep = self
                        .context
                        .clock
                        .sleep(deadline.saturating_sub(self.context.clock.monotonic_ms()));
                    match select(future, sleep).await {
                        Either::Left((result, _)) => {
                            deadline_expired = result.as_ref().is_err_and(|error| {
                                error.kind == StepErrorKind::Timeout
                                    && self.context.clock.monotonic_ms() >= deadline
                            });
                            result
                        }
                        Either::Right(_) => {
                            deadline_expired = true;
                            Err(StepError::new(
                                "Timeout",
                                "step exceeded the repeat_until deadline",
                            ))
                        }
                    }
                } else {
                    future.await
                };
                self.observations.finish(invocation);
                let declared_sensitive = writes.values().any(|w| w.sensitive);
                let error_sensitive = result
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.message.is_sensitive());
                // Register every sensitive sibling before projecting any output/log.
                if let Ok(outputs) = &result {
                    for (name, value) in outputs {
                        self.redactor.remember(
                            &value
                                .clone()
                                .taint(taint || writes.get(name).is_some_and(|w| w.sensitive)),
                        );
                    }
                } else if let Err(error) = &result {
                    self.redactor
                        .remember(&error.message.clone().taint(taint || declared_sensitive));
                    if !self.context.legacy && error_sensitive {
                        self.context.sensitive_steps.insert(step.id.clone());
                    }
                }
                for value in logs {
                    let value = self
                        .redactor
                        .protect(value.taint(taint || declared_sensitive || error_sensitive));
                    self.emit(FlowEvent::Log {
                        step_id: step.id.clone(),
                        value,
                    })
                    .await;
                }
                let outputs = match result {
                    Ok(outputs) => outputs,
                    Err(error) => {
                        let cancelled = error.kind == StepErrorKind::Cancelled;
                        self.failure(
                            FailureOrigin::Step,
                            &step.id,
                            error,
                            taint || declared_sensitive,
                        );
                        return Err(ExecutionError {
                            pending_deadline: deadline_expired,
                            error: None,
                            reason: if cancelled {
                                LoopFinishReason::Cancelled
                            } else if deadline_expired {
                                LoopFinishReason::Timeout
                            } else {
                                LoopFinishReason::StepFailed
                            },
                        });
                    }
                };
                if outputs.len() != writes.len()
                    || outputs.keys().any(|name| !writes.contains_key(name))
                {
                    return Err(ExecutionError::new(
                        "OutputContractViolation",
                        "domain must return exactly its declared outputs",
                        LoopFinishReason::StepFailed,
                    ));
                }
                for (name, value) in outputs {
                    let value = if self.context.legacy {
                        value
                            .taint(writes[&name].sensitive)
                            .taint_inspection(step.sensitive || sensitive_name(&name))
                    } else {
                        self.redactor
                            .protect(value.taint(taint || writes[&name].sensitive))
                    };
                    self.redactor.remember(&value);
                    self.context
                        .outputs
                        .insert((step.id.clone(), name.clone()), value.clone());
                    self.emit(FlowEvent::OutputExported {
                        step_id: step.id.clone(),
                        name,
                        value,
                    })
                    .await;
                }
                Ok(())
            }
            ActionPlan::ForEach {
                items,
                item_name,
                index_name,
                max_iterations,
                on_error,
                steps,
                collect,
                sensitivity,
            } => {
                let legacy_item_sensitive =
                    self.context.legacy && self.context.legacy_expression_sensitive(items);
                let items =
                    match self
                        .observations
                        .value(invocation, &self.context, Field::Items, items)
                    {
                        Ok(items) if matches!(items.value(), FlowValueKind::Array(_)) => items,
                        result => {
                            let message = match result {
                                Ok(_) => "for_each items must resolve to a JSON array".into(),
                                Err(error) => format!("failed to resolve for_each items: {error}"),
                            };
                            self.observations.finish(invocation);
                            self.emit(FlowEvent::LoopFinished {
                                step_id: step.id.clone(),
                                total_executed: 0,
                                reason: LoopFinishReason::StepFailed,
                            })
                            .await;
                            return Err(ExecutionError::new(
                                "InvalidItems",
                                &message,
                                LoopFinishReason::StepFailed,
                            ));
                        }
                    };
                let FlowValueKind::Array(values) = items.value() else {
                    unreachable!()
                };
                self.emit(FlowEvent::LoopStarted {
                    step_id: step.id.clone(),
                    kind: LoopKind::ForEach,
                    limit: *max_iterations,
                })
                .await;
                let outer = self.context.clone();
                let failure_start = self.failures.len();
                let mut collected: BTreeMap<String, Vec<FlowValue>> =
                    collect.iter().map(|c| (c.name.clone(), vec![])).collect();
                let mut collected_sensitive = BTreeSet::new();
                let mut result = Ok(());
                let mut executed = 0;
                for (index, item) in values.iter().take(*max_iterations).enumerate() {
                    self.context = outer.clone();
                    self.context.failures.clear();
                    self.context.control_sensitive |=
                        !self.context.legacy && (sensitive || items.is_sensitive());
                    self.context.inputs.insert(
                        item_name.clone(),
                        item.clone().taint(if self.context.legacy {
                            legacy_item_sensitive
                        } else {
                            items.is_sensitive()
                        }),
                    );
                    if let Some(name) = index_name {
                        self.context.inputs.insert(
                            name.clone(),
                            FlowValue::from(index as i128)
                                .taint(!self.context.legacy && items.is_sensitive()),
                        );
                    }
                    let iteration = self
                        .observations
                        .start(invocation, Operation::Iteration(index));
                    if let (Some(origins), Some(body)) = (&mut self.context.origins, iteration) {
                        origins.enter_loop(&step.id);
                        origins.private |= items.is_sensitive();
                        for (name, kind, field) in [
                            (Some(item_name), BindingKind::Item, Field::Item),
                            (index_name.as_ref(), BindingKind::Index, Field::Index),
                        ] {
                            if let Some(name) = name {
                                origins.input(
                                    name,
                                    Binding {
                                        kind,
                                        producer: Some(body.site.invocation),
                                        ordinal: None,
                                    },
                                );
                                self.observations.decision(
                                    iteration,
                                    field,
                                    Operator::Bind,
                                    DecisionResult::Bound,
                                );
                            }
                        }
                    }
                    self.path.push(IterationLocation {
                        step_id: step.id.clone(),
                        index,
                    });
                    self.emit(FlowEvent::IterationStarted {
                        step_id: step.id.clone(),
                        index,
                    })
                    .await;
                    result = self
                        .sequence(
                            steps,
                            if self.context.legacy {
                                LoopErrorPolicy::FailFast
                            } else {
                                *on_error
                            },
                            deadline,
                            iteration,
                        )
                        .await;
                    self.observations.finish(iteration);
                    let site = invocation
                        .zip(iteration)
                        .map(|(owner, body)| owner.in_iteration(body));
                    executed += 1;
                    // As in v1, unavailable/skipped outputs do not add collection items.
                    // Continue can collect successful recovery steps; summary paths retain
                    // original iteration indices independently of compact collections.
                    for (ordinal, c) in collect.iter().enumerate() {
                        if self.context.legacy && result.is_err() {
                            break;
                        }
                        let value = self
                            .context
                            .outputs
                            .get(&(c.step_id.clone(), c.output.clone()));
                        if site.is_some() {
                            let private = sensitivity[&c.name]
                                || self.context.protected_output(&c.step_id, &c.output, value);
                            self.observations.read(
                                site,
                                Field::Collect(ordinal),
                                self.context.source_output(&c.step_id, &c.output),
                                (!private).then_some(value.is_some()),
                            );
                            let decision = if private {
                                DecisionResult::Redacted
                            } else if value.is_none() {
                                DecisionResult::Missing
                            } else {
                                DecisionResult::Collected
                            };
                            self.observations.decision(
                                site,
                                Field::Collect(ordinal),
                                Operator::Collect,
                                decision,
                            );
                        }
                        if !self.context.legacy
                            && self
                                .context
                                .sensitive(&Reference::Output(c.step_id.clone(), c.output.clone()))
                        {
                            collected_sensitive.insert(c.name.clone());
                        }
                        if let Some(value) = value.cloned() {
                            collected
                                .get_mut(&c.name)
                                .expect("compiled collection")
                                .push(value);
                        }
                    }
                    self.emit(FlowEvent::IterationFinished {
                        step_id: step.id.clone(),
                        index,
                        failures: if self.context.legacy && result.is_ok() {
                            vec![]
                        } else {
                            self.context.failures.clone()
                        },
                    })
                    .await;
                    self.path.pop();
                    if result.is_err() {
                        if self.context.legacy
                            && *on_error == LoopErrorPolicy::Continue
                            && result
                                .as_ref()
                                .is_err_and(|e| e.reason != LoopFinishReason::Cancelled)
                        {
                            result = Ok(());
                        } else {
                            break;
                        }
                    }
                }
                self.context = outer;
                if !self.path.is_empty() {
                    self.context
                        .failures
                        .extend_from_slice(&self.failures[failure_start..]);
                }
                if result.is_ok() && values.len() > *max_iterations {
                    self.observations
                        .termination(invocation, LoopFinishReason::MaxIterations);
                    result = Err(ExecutionError::new(
                        "MaxIterations",
                        "for_each reached max_iterations before consuming all items",
                        LoopFinishReason::MaxIterations,
                    ));
                }
                let reason = result
                    .as_ref()
                    .map_or_else(|e| e.reason, |_| LoopFinishReason::Completed);
                if result.is_ok() {
                    for collection in collect {
                        let name = collection.name.clone();
                        let values = collected.remove(&name).expect("compiled collection");
                        let value = if self.context.legacy {
                            FlowValue::legacy(FlowValueKind::Array(values))
                        } else {
                            FlowValue::new(FlowValueKind::Array(values)).taint(
                                sensitivity[&name]
                                    || sensitive
                                    || items.is_sensitive()
                                    || collected_sensitive.contains(&name),
                            )
                        };
                        self.context
                            .outputs
                            .insert((step.id.clone(), name.clone()), value.clone());
                        self.emit(FlowEvent::OutputExported {
                            step_id: step.id.clone(),
                            name,
                            value,
                        })
                        .await;
                    }
                }
                self.observations.finish(invocation);
                self.emit(FlowEvent::LoopFinished {
                    step_id: step.id.clone(),
                    total_executed: executed,
                    reason,
                })
                .await;
                if self.context.legacy {
                    if let Err(error) = &mut result {
                        if error.reason != LoopFinishReason::MaxIterations {
                            error.error = Some(StepError::new(
                                "IterationFailed",
                                "for_each iteration failed",
                            ));
                        }
                    }
                }
                result
            }
            ActionPlan::RepeatUntil {
                max_iterations,
                interval_ms,
                timeout_ms,
                until,
                fail_when,
                carry,
                steps,
            } => {
                self.emit(FlowEvent::LoopStarted {
                    step_id: step.id.clone(),
                    kind: LoopKind::RepeatUntil,
                    limit: *max_iterations,
                })
                .await;
                let deadline = self
                    .context
                    .clock
                    .monotonic_ms()
                    .saturating_add(*timeout_ms)
                    .min(deadline.unwrap_or(u64::MAX));
                let outer = self.context.clone();
                let failure_start = self.failures.len();
                let mut locals = BTreeMap::new();
                for (ordinal, c) in carry.iter().enumerate() {
                    let value = match self.observations.value(
                        invocation,
                        &self.context,
                        Field::CarryInitial(ordinal),
                        &c.initial,
                    ) {
                        Ok(value) => value,
                        Err(message) => {
                            self.observations.finish(invocation);
                            self.emit(FlowEvent::LoopFinished {
                                step_id: step.id.clone(),
                                total_executed: 0,
                                reason: LoopFinishReason::StepFailed,
                            })
                            .await;
                            return Err(ExecutionError::new(
                                "UnavailableCarry",
                                &if self.context.legacy {
                                    format!("failed to initialize carry '{}': {message}", c.name)
                                } else {
                                    "initial carry unavailable".into()
                                },
                                LoopFinishReason::StepFailed,
                            ));
                        }
                    };
                    let sensitive =
                        self.context.legacy && self.context.legacy_expression_sensitive(&c.initial);
                    locals.insert(c.name.clone(), value.taint(sensitive));
                }
                let mut result = Err(ExecutionError::new(
                    "MaxIterations",
                    "repeat_until reached max_iterations",
                    LoopFinishReason::MaxIterations,
                ));
                let mut executed = 0;
                let mut site = invocation;
                for index in 0..*max_iterations {
                    if self.context.clock.monotonic_ms() >= deadline {
                        result = Err(ExecutionError::timeout());
                        break;
                    }
                    let mut next = outer.clone();
                    if let (Some(origins), Some(owner)) = (&mut next.origins, invocation) {
                        origins.enter_loop(&step.id);
                        for (ordinal, c) in carry.iter().enumerate() {
                            let producer = if index == 0 {
                                Some(owner.site.invocation)
                            } else {
                                self.context
                                    .source_output(&c.step_id, &c.output)
                                    .and_then(|b| b.producer)
                            };
                            origins.input(
                                &c.name,
                                Binding {
                                    kind: BindingKind::Carry,
                                    producer,
                                    ordinal: Some(ordinal),
                                },
                            );
                        }
                    }
                    self.context = next;
                    self.context.failures.clear();
                    self.context.control_sensitive |= sensitive;
                    self.context.inputs.extend(locals.clone());
                    let iteration = self
                        .observations
                        .start(invocation, Operation::Iteration(index));
                    // Keep this site after the lexical path is popped. Fail-when,
                    // until, carry updates and the wait belong to this iteration.
                    site = invocation
                        .zip(iteration)
                        .map(|(owner, body)| owner.in_iteration(body));
                    self.path.push(IterationLocation {
                        step_id: step.id.clone(),
                        index,
                    });
                    self.emit(FlowEvent::IterationStarted {
                        step_id: step.id.clone(),
                        index,
                    })
                    .await;
                    let body = self
                        .sequence(steps, LoopErrorPolicy::FailFast, Some(deadline), iteration)
                        .await;
                    self.observations.finish(iteration);
                    executed += 1;
                    if !self.context.legacy || body.is_err() {
                        self.emit(FlowEvent::IterationFinished {
                            step_id: step.id.clone(),
                            index,
                            failures: self.context.failures.clone(),
                        })
                        .await;
                    }
                    self.path.pop();
                    if let Err(error) = body {
                        let mut error = error;
                        if self.context.legacy {
                            error.error = Some(StepError::new(
                                "IterationFailed",
                                "repeat_until body failed",
                            ));
                        }
                        result = Err(error);
                        break;
                    }
                    let condition = (|| {
                        if !self.context.legacy && self.context.clock.monotonic_ms() >= deadline {
                            return Err(ExecutionError::timeout());
                        }
                        if let Some(fail) = fail_when {
                            let failed = self.observations
                                .condition(site, &self.context, Field::FailWhen, fail)
                                .map_err(|message| {
                                    let message = if self.context.legacy {
                                        format!("failed to evaluate repeat_until failure condition: {message}")
                                    } else {
                                        "repeat failure condition unavailable".into()
                                    };
                                    ExecutionError::new("ConditionFailed", &message, LoopFinishReason::StepFailed)
                                })?;
                            if failed {
                                return Err(ExecutionError::new(
                                    "FailureCondition",
                                    "repeat_until failure condition matched",
                                    LoopFinishReason::FailureCondition,
                                ));
                            }
                        }
                        self.observations
                            .condition(site, &self.context, Field::Until, until)
                            .map_err(|message| {
                                ExecutionError::new(
                                    "ConditionFailed",
                                    &if self.context.legacy {
                                        format!(
                                            "failed to evaluate repeat_until condition: {message}"
                                        )
                                    } else {
                                        "repeat condition unavailable".into()
                                    },
                                    LoopFinishReason::StepFailed,
                                )
                            })
                    })();
                    if self.context.legacy {
                        let failures = if condition.as_ref().is_err_and(|e| {
                            e.error
                                .as_ref()
                                .is_some_and(|e| e.code == "ConditionFailed")
                        }) {
                            vec![IterationFailure {
                                origin: FailureOrigin::Step,
                                iteration: self.path.clone(),
                                failed_step: step.id.clone(),
                                code: "ConditionFailed".into(),
                                message: "condition evaluation failed".into(),
                            }]
                        } else {
                            vec![]
                        };
                        self.emit(FlowEvent::IterationFinished {
                            step_id: step.id.clone(),
                            index,
                            failures,
                        })
                        .await;
                    }
                    match condition {
                        Ok(true) => {
                            result = Ok(());
                            break;
                        }
                        Err(error) => {
                            result = Err(error);
                            break;
                        }
                        Ok(false) => {}
                    }
                    if index + 1 == *max_iterations {
                        self.observations
                            .termination(site, LoopFinishReason::MaxIterations);
                        break;
                    }
                    for (ordinal, c) in carry.iter().enumerate() {
                        let value = self
                            .context
                            .outputs
                            .get(&(c.step_id.clone(), c.output.clone()));
                        if site.is_some() {
                            let private =
                                self.context.protected_output(&c.step_id, &c.output, value);
                            self.observations.read(
                                site,
                                Field::CarryUpdate(ordinal),
                                self.context.source_output(&c.step_id, &c.output),
                                (!private).then_some(value.is_some()),
                            );
                            let decision = match value {
                                _ if private => DecisionResult::Redacted,
                                Some(_) => DecisionResult::Bound,
                                None => DecisionResult::Error(DecisionError::Unavailable),
                            };
                            self.observations.decision(
                                site,
                                Field::CarryUpdate(ordinal),
                                Operator::Carry,
                                decision,
                            );
                        }
                        if let Some(value) = value {
                            locals.insert(c.name.clone(), value.clone());
                        } else {
                            result = Err(ExecutionError::new(
                                "UnavailableCarry",
                                &if self.context.legacy {
                                    format!(
                                        "carry '{}' source '{}.{}' is unavailable",
                                        c.name, c.step_id, c.output
                                    )
                                } else {
                                    "carry source unavailable".into()
                                },
                                LoopFinishReason::StepFailed,
                            ));
                            break;
                        }
                    }
                    if result
                        .as_ref()
                        .is_err_and(|e| e.reason != LoopFinishReason::MaxIterations)
                    {
                        break;
                    }
                    self.emit(FlowEvent::LoopWaiting {
                        step_id: step.id.clone(),
                        index,
                        interval_ms: *interval_ms,
                    })
                    .await;
                    let wait_start = self.context.clock.monotonic_ms();
                    let remaining = deadline.saturating_sub(wait_start);
                    self.observations.begin_wait(site, wait_start, *interval_ms);
                    self.context
                        .clock
                        .sleep((*interval_ms).min(remaining))
                        .await;
                    self.observations.finish_wait();
                }
                self.context = outer;
                if !self.path.is_empty() {
                    self.context
                        .failures
                        .extend_from_slice(&self.failures[failure_start..]);
                }
                let reason = result
                    .as_ref()
                    .map_or_else(|e| e.reason, |_| LoopFinishReason::ConditionMet);
                if let Err(error) = &mut result {
                    if std::mem::take(&mut error.pending_deadline) {
                        self.observations
                            .termination(site, LoopFinishReason::Timeout);
                    }
                }
                self.observations.finish(invocation);
                self.emit(FlowEvent::LoopFinished {
                    step_id: step.id.clone(),
                    total_executed: executed,
                    reason,
                })
                .await;
                result
            }
        }
    }
}
