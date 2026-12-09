use crate::{
    expression::{Analysis, Reference, Resolver},
    inspection::sensitive_name,
    plan::{ActionPlan, StepPlan},
    *,
};
use futures::{
    channel::mpsc,
    future::{select, BoxFuture, Either},
    task::AtomicWaker,
    SinkExt, Stream, StreamExt,
};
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
    receiver: mpsc::Receiver<FlowEvent>,
    driver: Option<BoxFuture<'static, RunReport>>,
    cancellation: CancellationToken,
    report: Option<RunReport>,
}
impl RunStream {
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
        legacy: plan.legacy,
        inputs,
        outputs: BTreeMap::new(),
        sensitive_steps: BTreeSet::new(),
        blocked_steps: BTreeSet::new(),
        failures: vec![],
        control_sensitive: false,
        clock: environment.clock.clone(),
        random: environment.random.clone(),
    };
    let (sender, receiver) = mpsc::channel(0);
    let cancellation = CancellationToken::default();
    let driver = Box::pin(drive(
        plan,
        environment,
        context,
        sender,
        cancellation.clone(),
    ));
    Ok(RunStream {
        receiver,
        driver: Some(driver),
        cancellation,
        report: None,
    })
}
#[derive(Clone)]
struct Bindings {
    legacy: bool,
    inputs: FlowInputs,
    outputs: BTreeMap<(String, String), FlowValue>,
    // Availability and sensitivity are independent: skipped/failed outputs can
    // still taint a coalesce fallback. Loops restore this with their outer scope
    // before each iteration, independently of run-wide redaction patterns.
    sensitive_steps: BTreeSet<String>,
    blocked_steps: BTreeSet<String>,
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
    fn protect(&self, value: FlowValue) -> FlowValue {
        let sensitive = self.contains(&value.as_text());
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
mod cleanup;
mod outcomes;

struct Runner {
    hooks: Arc<dyn RunHooks>,
    context: Bindings,
    cancellation: CancellationToken,
    resources: ResourceBag,
    sender: mpsc::Sender<FlowEvent>,
    failures: Vec<IterationFailure>,
    path: Vec<IterationLocation>,
    redactor: Redactor,
    cleanup_budgets: Vec<cleanup::Budget>,
    outcomes: Option<OutcomeReport>,
    blocked: usize,
    raw_failure_count: usize,
    failure_evidence: Vec<Option<ExpectedFailure>>,
}
struct ExecutionError {
    error: Option<Box<StepError>>,
    reason: LoopFinishReason,
}
impl ExecutionError {
    fn new(code: &str, message: &str, reason: LoopFinishReason) -> Self {
        Self {
            error: Some(Box::new(StepError::new(code, message))),
            reason,
        }
    }
    fn failed() -> Self {
        Self {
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
    plan: FlowPlan,
    environment: FlowSessionEnvironment,
    context: Bindings,
    sender: mpsc::Sender<FlowEvent>,
    cancel: CancellationToken,
) -> RunReport {
    let started = environment.clock.monotonic_ms();
    let mut runner = Runner {
        hooks: environment.hooks.clone(),
        context,
        cancellation: cancel.clone(),
        resources: ResourceBag::default(),
        sender,
        failures: vec![],
        path: vec![],
        redactor: Redactor::default(),
        cleanup_budgets: Vec::new(),
        outcomes: plan.classifications.then(OutcomeReport::default),
        blocked: 0,
        raw_failure_count: 0,
        failure_evidence: Vec::new(),
    };
    for value in runner.context.inputs.values() {
        runner.redactor.remember(value);
    }
    if plan.classifications {
        runner.remember_steps(&plan.steps);
        if let Some(cleanup) = &plan.finally {
            runner.remember_steps(&cleanup.steps);
        }
        for (output, _) in &plan.outputs {
            runner.remember_value(&output.value);
        }
    }
    let scope_started = !cancel.is_cancelled();
    let mut result = {
        let run = async {
            runner
                .emit(FlowEvent::FlowStarted {
                    name: plan.name.clone(),
                })
                .await;
            let start = environment.hooks.on_run_start(&mut runner.resources);
            let start = if plan.legacy {
                start.await
            } else {
                match select(Box::pin(cancel.cancelled()), start).await {
                    Either::Left(_) => {
                        return Err(ExecutionError {
                            error: None,
                            reason: LoopFinishReason::Cancelled,
                        })
                    }
                    Either::Right((result, _)) => result,
                }
            };
            if let Err(error) = start {
                runner.failure(FailureOrigin::RunStart, "$run_start", error, true);
                return Err(ExecutionError::failed());
            }
            runner
                .sequence(&plan.steps, LoopErrorPolicy::FailFast, None)
                .await
        };
        if !scope_started {
            None
        } else if !plan.legacy {
            Some(run.await)
        } else {
            // Poll cancellation first on every resume, including after an event
            // send yielded to the consumer. Finish hooks remain outside this race.
            match select(Box::pin(cancel.cancelled()), Box::pin(run)).await {
                Either::Left(_) => None,
                Either::Right((result, _)) => Some(result),
            }
        }
    };
    if scope_started
        && runner
            .cleanup("$flow", plan.finally.as_ref())
            .await
            .is_err()
        && result.as_ref().is_some_and(Result::is_ok)
    {
        result = Some(Err(ExecutionError::failed()));
    }
    let mut outcome = match result {
        _ if cancel.is_cancelled() => RunOutcome::Cancelled,
        None => RunOutcome::Cancelled,
        Some(Err(error)) if error.reason == LoopFinishReason::Cancelled => RunOutcome::Cancelled,
        Some(Err(_)) => RunOutcome::Failed,
        Some(Ok(())) if runner.failures.is_empty() && runner.blocked > 0 => RunOutcome::Blocked,
        Some(Ok(())) if runner.context.legacy || runner.failures.is_empty() => {
            RunOutcome::Succeeded
        }
        Some(Ok(())) => RunOutcome::CompletedWithErrors,
    };
    let mut outputs = BTreeMap::new();
    if matches!(
        outcome,
        RunOutcome::Succeeded | RunOutcome::CompletedWithErrors
    ) {
        for (output, sensitive) in &plan.outputs {
            match output.value.evaluate(&runner.context) {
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
                    runner.failure(
                        FailureOrigin::FlowOutput,
                        "$outputs",
                        StepError::new(
                            "UnavailableOutput",
                            if runner.context.legacy {
                                format!("compiled flow output '{}' is unavailable", output.name)
                            } else {
                                message
                            },
                        ),
                        *sensitive,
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
        outcomes: runner.outcomes.clone(),
        outcome,
        outputs,
        failures: runner.failures.clone(),
        elapsed_ms: if environment.normalize_durations {
            0
        } else {
            environment.clock.monotonic_ms().saturating_sub(started)
        },
    };
    runner
        .emit(FlowEvent::FlowFinished {
            report: report.clone(),
        })
        .await;
    report
}
impl Runner {
    fn check_cancelled(&self) -> Result<(), ExecutionError> {
        if self.cleanup_budgets.is_empty() && self.cancellation.is_cancelled() {
            Err(ExecutionError {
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
        self.raw_failure_count += 1;
        self.failure_evidence
            .push(
                (error.kind == StepErrorKind::Assertion).then(|| ExpectedFailure {
                    code: error.code.clone(),
                    assertions: error.assertions.to_vec(),
                }),
            );
        let origin = if self.cleanup_budgets.is_empty() {
            origin
        } else {
            FailureOrigin::Cleanup
        };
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
    ) -> BoxFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            for step in steps {
                // A hook or executor can signal cancellation within the current
                // poll, before the outer select gets another chance to observe it.
                self.check_cancelled()?;
                if let Err(error) = self.step(step, deadline).await {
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
    async fn step(&mut self, step: &StepPlan, deadline: Option<u64>) -> Result<(), ExecutionError> {
        self.cleanup_budget()?;
        let mut sensitive =
            !self.context.legacy && (step.sensitive || self.context.control_sensitive);
        if let Some(precondition) = &step.precondition {
            sensitive |= self.context.condition_sensitive(&precondition.condition);
        }
        if let Some(when) = &step.when {
            sensitive |= !self.context.legacy && self.context.condition_sensitive(when);
        }
        sensitive |= !self.context.legacy
            && match &step.action {
                ActionPlan::Assert(condition) => self.context.condition_sensitive(condition),
                ActionPlan::Group { inputs, .. } => inputs.as_ref().is_some_and(|v| {
                    v.iter()
                        .any(|i| i.sensitive || self.context.value_sensitive(&i.value))
                }),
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
        if self.blocked_dependency(step) {
            self.block(
                step,
                "Required output was blocked by a precondition",
                sensitive,
            )
            .await;
            return Ok(());
        }
        if let Some(when) = &step.when {
            match when.evaluate(&self.context) {
                Ok(false) => {
                    self.emit(FlowEvent::StepSkipped {
                        step_id: step.id.clone(),
                    })
                    .await;
                    self.classify(step, StepClassificationKind::Skipped, None, None)
                        .await;
                    return Ok(());
                }
                Ok(true) => {}
                Err(message) => {
                    if self.context.legacy || self.outcomes.is_some() {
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
                    self.classify(step, StepClassificationKind::Failed, None, None)
                        .await;
                    return Err(ExecutionError::failed());
                }
            }
        }
        if let Some(precondition) = &step.precondition {
            match precondition.condition.evaluate(&self.context) {
                Ok(false) => {
                    self.block(step, &precondition.reason, sensitive).await;
                    return Ok(());
                }
                Ok(true) => (),
                Err(_) => {
                    self.emit(FlowEvent::StepStarted {
                        step_id: step.id.clone(),
                    })
                    .await;
                    self.failure(
                        FailureOrigin::Step,
                        &step.id,
                        StepError::new(
                            "PreconditionEvaluation",
                            "precondition expression could not be evaluated",
                        ),
                        sensitive,
                    );
                    self.emit(FlowEvent::StepFailed {
                        failure: self.failures.last().unwrap().clone(),
                    })
                    .await;
                    self.emit(FlowEvent::StepFinished {
                        step_id: step.id.clone(),
                        success: false,
                    })
                    .await;
                    self.classify(step, StepClassificationKind::Failed, None, None)
                        .await;
                    return Err(ExecutionError::failed());
                }
            }
        }
        let failure_start = self.failures.len();
        let blocked_start = self.blocked;
        self.emit(FlowEvent::StepStarted {
            step_id: step.id.clone(),
        })
        .await;
        let mut action_started = false;
        let mut result = if let Err(error) = self.check_cancelled() {
            Err(error)
        } else if deadline.is_some_and(|d| self.context.clock.monotonic_ms() >= d) {
            Err(if self.cleanup_budgets.is_empty() {
                ExecutionError::timeout()
            } else {
                ExecutionError::new(
                    "CleanupTimeout",
                    "cleanup time budget exhausted",
                    LoopFinishReason::Timeout,
                )
            })
        } else {
            action_started = true;
            self.action(step, sensitive, deadline).await
        };
        if let Err(error) = &result {
            if let Some(error) = &error.error {
                self.failure(
                    FailureOrigin::Step,
                    &step.id,
                    error.as_ref().clone(),
                    sensitive,
                );
            }
        }
        let body_succeeded = result.is_ok();
        let body_end = self.failures.len();
        let cancelled = result
            .as_ref()
            .is_err_and(|e| e.reason == LoopFinishReason::Cancelled);
        let mut cleanup_failed = false;
        if !action_started || !matches!(step.action, ActionPlan::Group { .. }) {
            let cleanup = self.cleanup(&step.id, step.finally.as_ref()).await;
            cleanup_failed = cleanup.is_err();
            if result.is_ok() && cleanup.is_err() {
                result = cleanup;
            }
        }
        sensitive |= self.context.sensitive_steps.contains(&step.id)
            || self.failures[failure_start..]
                .iter()
                .any(|f| f.message == "[REDACTED]")
            || self
                .context
                .outputs
                .iter()
                .any(|((id, _), value)| id == &step.id && value.is_sensitive());
        let expectation = if action_started && !cancelled {
            self.expectation(step, failure_start, body_end, body_succeeded, sensitive)
        } else {
            None
        };
        if expectation
            .as_ref()
            .is_some_and(|e| e.outcome == ExpectationOutcome::Xfail)
            && !cleanup_failed
        {
            result = Ok(());
        }
        let blocked = self.blocked > blocked_start;
        if blocked {
            self.context.blocked_steps.insert(step.id.clone());
        }
        if (result.is_err()
            || blocked
            || expectation
                .as_ref()
                .is_some_and(|e| e.outcome == ExpectationOutcome::Xfail))
            && !self.context.legacy
        {
            self.context.outputs.retain(|(id, _), _| id != &step.id);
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
        let descendant_failure = self.failures.len() > failure_start;
        self.emit(FlowEvent::StepFinished {
            step_id: step.id.clone(),
            success: result.is_ok() && !blocked && (self.outcomes.is_none() || !descendant_failure),
        })
        .await;
        let outcome = if cancelled {
            StepClassificationKind::Cancelled
        } else if result.is_err() || descendant_failure {
            StepClassificationKind::Failed
        } else if blocked {
            StepClassificationKind::Blocked
        } else {
            match expectation.as_ref().map(|e| e.outcome) {
                Some(ExpectationOutcome::Xfail) => StepClassificationKind::Xfail,
                Some(ExpectationOutcome::Xpass) => StepClassificationKind::Xpass,
                Some(ExpectationOutcome::Unmatched) => StepClassificationKind::Failed,
                None => StepClassificationKind::Passed,
            }
        };
        self.classify(step, outcome, None, expectation).await;
        result
    }
    async fn action(
        &mut self,
        step: &StepPlan,
        sensitive: bool,
        deadline: Option<u64>,
    ) -> Result<(), ExecutionError> {
        match &step.action {
            ActionPlan::Assert(condition) => {
                let success = condition.evaluate(&self.context).map_err(|_| {
                    ExecutionError::new(
                        "AssertionEvaluation",
                        "assertion expression could not be evaluated",
                        LoopFinishReason::StepFailed,
                    )
                })?;
                self.emit(FlowEvent::AssertionEvaluated {
                    step_id: step.id.clone(),
                    success,
                })
                .await;
                if success {
                    Ok(())
                } else {
                    Err(ExecutionError {
                        error: Some(Box::new(StepError::assertion(
                            "AssertionFailed",
                            vec!["condition".into()],
                            "assertion was false",
                        ))),
                        reason: LoopFinishReason::StepFailed,
                    })
                }
            }
            ActionPlan::Group { .. } => self.group(step, sensitive, deadline).await,
            ActionPlan::Domain {
                reads,
                writes,
                executor,
            } => {
                let mut bindings = BTreeMap::new();
                let mut taint = sensitive;
                for (name, value) in reads {
                    if executor.lazy_reads() {
                        break;
                    }
                    let value =
                        value
                            .evaluate(&self.context)
                            .map_err(|message| ExecutionError {
                                error: Some(Box::new(StepError::new("UnavailableInput", message))),
                                reason: LoopFinishReason::StepFailed,
                            })?;
                    taint |= value.is_sensitive();
                    bindings.insert(name.clone(), value);
                }
                let resolve = |name: &str| {
                    reads
                        .get(name)
                        .ok_or_else(|| "undeclared read binding".to_owned())?
                        .evaluate(&self.context)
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
                    run_failure_count: self.raw_failure_count,
                    logs: &mut logs,
                });
                let cancellation = self.cancellation.clone();
                let mut externally_cancelled = false;
                let future: BoxFuture<'_, _> =
                    if self.context.legacy || !self.cleanup_budgets.is_empty() {
                        future
                    } else {
                        Box::pin(async {
                            match select(Box::pin(cancellation.cancelled()), future).await {
                                Either::Left(_) => {
                                    externally_cancelled = true;
                                    Err(StepError::cancelled())
                                }
                                Either::Right((result, _)) => result,
                            }
                        })
                    };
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
                                if self.cleanup_budgets.is_empty() {
                                    "Timeout"
                                } else {
                                    "CleanupTimeout"
                                },
                                if self.cleanup_budgets.is_empty() {
                                    "step exceeded the repeat_until deadline"
                                } else {
                                    "cleanup time budget exhausted"
                                },
                            ))
                        }
                    }
                } else {
                    future.await
                };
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
                        if externally_cancelled {
                            return Err(ExecutionError {
                                error: None,
                                reason: LoopFinishReason::Cancelled,
                            });
                        }
                        self.failure(
                            FailureOrigin::Step,
                            &step.id,
                            error,
                            taint || declared_sensitive,
                        );
                        return Err(ExecutionError {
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
                let items = match items.evaluate(&self.context) {
                    Ok(items) if matches!(items.value(), FlowValueKind::Array(_)) => items,
                    result => {
                        let message = match result {
                            Ok(_) => "for_each items must resolve to a JSON array".into(),
                            Err(error) => format!("failed to resolve for_each items: {error}"),
                        };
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
                let blocked_start = self.blocked;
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
                        )
                        .await;
                    executed += 1;
                    // As in v1, unavailable/skipped outputs do not add collection items.
                    // Continue can collect successful recovery steps; summary paths retain
                    // original iteration indices independently of compact collections.
                    for c in collect {
                        if self.context.legacy && result.is_err() {
                            break;
                        }
                        if !self.context.legacy
                            && self
                                .context
                                .sensitive(&Reference::Output(c.step_id.clone(), c.output.clone()))
                        {
                            collected_sensitive.insert(c.name.clone());
                        }
                        if let Some(value) = self
                            .context
                            .outputs
                            .get(&(c.step_id.clone(), c.output.clone()))
                            .cloned()
                        {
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
                    result = Err(ExecutionError::new(
                        "MaxIterations",
                        "for_each reached max_iterations before consuming all items",
                        LoopFinishReason::MaxIterations,
                    ));
                }
                let reason = result.as_ref().map_or_else(
                    |e| e.reason,
                    |_| {
                        if self.blocked > blocked_start {
                            LoopFinishReason::Blocked
                        } else {
                            LoopFinishReason::Completed
                        }
                    },
                );
                if result.is_ok() && self.blocked == blocked_start {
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
                self.emit(FlowEvent::LoopFinished {
                    step_id: step.id.clone(),
                    total_executed: executed,
                    reason,
                })
                .await;
                if self.context.legacy {
                    if let Err(error) = &mut result {
                        if error.reason != LoopFinishReason::MaxIterations {
                            error.error = Some(Box::new(StepError::new(
                                "IterationFailed",
                                "for_each iteration failed",
                            )));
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
                let blocked_start = self.blocked;
                let mut locals = BTreeMap::new();
                for c in carry {
                    let value = match c.initial.evaluate(&self.context) {
                        Ok(value) => value,
                        Err(message) => {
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
                for index in 0..*max_iterations {
                    if self.context.clock.monotonic_ms() >= deadline {
                        result = Err(ExecutionError::timeout());
                        break;
                    }
                    self.context = outer.clone();
                    self.context.failures.clear();
                    self.context.control_sensitive |= sensitive;
                    self.context.inputs.extend(locals.clone());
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
                        .sequence(steps, LoopErrorPolicy::FailFast, Some(deadline))
                        .await;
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
                            error.error = Some(Box::new(StepError::new(
                                "IterationFailed",
                                "repeat_until body failed",
                            )));
                        }
                        result = Err(error);
                        break;
                    }
                    if self.blocked > blocked_start {
                        result = Ok(());
                        break;
                    }
                    let condition = (|| {
                        if !self.context.legacy && self.context.clock.monotonic_ms() >= deadline {
                            return Err(ExecutionError::timeout());
                        }
                        if let Some(fail) = fail_when {
                            if fail.evaluate(&self.context).map_err(|message| {
                                ExecutionError::new(
                                    "ConditionFailed",
                                    &if self.context.legacy {format!("failed to evaluate repeat_until failure condition: {message}")} else {"repeat failure condition unavailable".into()},
                                    LoopFinishReason::StepFailed,
                                )
                            })? {
                                return Err(ExecutionError::new(
                                    "FailureCondition",
                                    "repeat_until failure condition matched",
                                    LoopFinishReason::FailureCondition,
                                ));
                            }
                        }
                        until.evaluate(&self.context).map_err(|message| {
                            ExecutionError::new(
                                "ConditionFailed",
                                &if self.context.legacy {
                                    format!("failed to evaluate repeat_until condition: {message}")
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
                        break;
                    }
                    for c in carry {
                        if let Some(value) = self
                            .context
                            .outputs
                            .get(&(c.step_id.clone(), c.output.clone()))
                        {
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
                    let remaining = deadline.saturating_sub(self.context.clock.monotonic_ms());
                    let sleep = self.context.clock.sleep((*interval_ms).min(remaining));
                    if self.context.legacy || !self.cleanup_budgets.is_empty() {
                        sleep.await;
                    } else {
                        let cancel = self.cancellation.clone();
                        if matches!(
                            select(Box::pin(cancel.cancelled()), sleep).await,
                            Either::Left(_)
                        ) {
                            result = Err(ExecutionError {
                                error: None,
                                reason: LoopFinishReason::Cancelled,
                            });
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
                let reason = result.as_ref().map_or_else(
                    |e| e.reason,
                    |_| {
                        if self.blocked > blocked_start {
                            LoopFinishReason::Blocked
                        } else {
                            LoopFinishReason::ConditionMet
                        }
                    },
                );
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
