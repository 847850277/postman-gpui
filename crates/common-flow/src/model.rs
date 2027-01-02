use crate::{
    observation::Field, ConditionExpr, Diagnostic, DiagnosticLocation, FlowValue, JsonTemplate,
    ResourceBag, ValueReference,
};
use futures::future::BoxFuture;
use serde::Serialize;
use std::{collections::BTreeMap, fmt, sync::Arc};

pub type FlowInputs = BTreeMap<String, FlowValue>;
pub type FlowOutputs = BTreeMap<String, FlowValue>;
/// Local binding name -> shared expression. The host validates and resolves all
/// bindings before calling the executor. Executors cannot access undeclared inputs.
pub type Reads = BTreeMap<String, ValueReference>;
pub type Writes = BTreeMap<String, OutputSpec>;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputSpec {
    pub sensitive: bool,
}

/// Pure domain compilation. Validate domain-specific syntax here and return an
/// owned executor snapshot. Do not perform I/O, mutate runtime state or capture
/// mutable definition/configuration shared with the editor in the executor.
pub trait DomainStep: Send + Sync {
    fn compile(&self, location: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>>;
}
pub struct StepContract {
    pub reads: Reads,
    pub writes: Writes,
    pub executor: Arc<dyn StepExecutor>,
}
pub trait StepExecutor: Send + Sync {
    /// Defer declared expression resolution until `StepContext::resolve` is called.
    /// Useful for checks and protocol parameters whose evaluation is conditional.
    fn lazy_reads(&self) -> bool {
        false
    }

    /// Register sensitive aliases from completed eager reads when a later
    /// read fails. Execution is skipped. Do not perform I/O or retry reads.
    fn on_binding_failure(&self, _resolved: &FlowInputs, _resources: &mut ResourceBag) {}

    fn execute<'a>(
        &'a self,
        context: StepContext<'a>,
    ) -> BoxFuture<'a, Result<FlowOutputs, StepError>>;
}
pub struct StepContext<'a> {
    pub inputs: &'a FlowInputs,
    pub resources: &'a mut ResourceBag,
    /// Structured, already-redacted failures in the current iteration.
    pub failures: &'a [IterationFailure],
    /// Total failures recorded since the run started, including completed loop iterations.
    pub run_failure_count: usize,
    /// Remaining enclosing-loop deadline, independent of any domain timeout.
    pub remaining_ms: Option<u64>,
    pub(crate) sensitive: bool,
    pub(crate) contains_secret: &'a (dyn Fn(&str) -> bool + Sync),
    pub(crate) redact: &'a (dyn Fn(&str) -> String + Sync),
    pub(crate) resolve: &'a (dyn Fn(&str) -> Result<FlowValue, String> + Sync),
    pub(crate) logs: &'a mut Vec<FlowValue>,
}
impl StepContext<'_> {
    /// Whether this invocation depends on sensitive data or control flow,
    /// or declares a sensitive write. Includes compiled dependencies even
    /// when a lazy read returns a public value.
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    /// Test for a remembered secret without allocating a redacted copy.
    /// Returns true if the run's secret tracking budget was exhausted.
    pub fn contains_secret(&self, text: &str) -> bool {
        (self.contains_secret)(text)
    }

    /// Sanitize a diagnostic with the active execution scope.
    pub fn redact(&self, message: &str) -> String {
        (self.redact)(message)
    }
    /// Resolve only a binding declared in the compiled contract. No ambient scope access.
    pub fn resolve(&self, name: &str) -> Result<FlowValue, String> {
        (self.resolve)(name)
    }

    /// Logs are buffered until the step returns and sanitized with all sibling
    /// output sensitivities before emission. Direct domain logging is outside the kernel.
    pub fn log(&mut self, value: impl Into<FlowValue>) {
        self.logs.push(value.into());
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepErrorKind {
    Failure,
    /// A domain timeout. It ends the loop only if its deadline has elapsed.
    Timeout,
    Cancelled,
}
#[derive(Clone)]
pub struct StepError {
    pub kind: StepErrorKind,
    pub code: String,
    pub message: FlowValue,
}
impl StepError {
    pub fn new(code: impl Into<String>, message: impl Into<FlowValue>) -> Self {
        Self {
            kind: StepErrorKind::Failure,
            code: code.into(),
            message: message.into(),
        }
    }
}
impl StepError {
    /// Domain-requested cancellation unwinds all loops, including Continue bodies.
    pub fn cancelled() -> Self {
        Self {
            kind: StepErrorKind::Cancelled,
            code: "Cancelled".into(),
            message: "step cancelled".into(),
        }
    }
}
impl fmt::Debug for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepError")
            .field("message", &self.message)
            .finish_non_exhaustive()
    }
}
impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message.inspection())
    }
}
impl std::error::Error for StepError {}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowInputSpec {
    pub name: String,
    pub default: Option<FlowValue>,
    pub sensitive: bool,
}
impl FlowInputSpec {
    pub fn required(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            default: None,
            sensitive: false,
        }
    }
    pub fn with_default(name: impl Into<String>, default: impl Into<FlowValue>) -> Self {
        Self {
            name: name.into(),
            default: Some(default.into()),
            sensitive: false,
        }
    }
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct FlowOutputSpec {
    pub name: String,
    pub value: ValueReference,
}
#[derive(Clone)]
pub struct FlowDefinition {
    pub name: String,
    pub inputs: Vec<FlowInputSpec>,
    pub steps: Vec<StepDefinition>,
    pub outputs: Vec<FlowOutputSpec>,
}
impl FlowDefinition {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            inputs: vec![],
            steps: vec![],
            outputs: vec![],
        }
    }
}
#[derive(Clone)]
pub struct StepDefinition {
    pub id: String,
    pub name: String,
    pub when: Option<ConditionExpr>,
    pub action: StepAction,
}
impl StepDefinition {
    pub fn new(id: impl Into<String>, action: StepAction) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            when: None,
            action,
        }
    }
    pub fn when(mut self, condition: ConditionExpr) -> Self {
        self.when = Some(condition);
        self
    }
}
#[derive(Clone)]
pub enum StepAction {
    Domain(Arc<dyn DomainStep>),
    ForEach(ForEachDefinition),
    RepeatUntil(RepeatUntilDefinition),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopErrorPolicy {
    FailFast,
    Continue,
}
#[derive(Debug, Clone, PartialEq)]
pub struct LoopCollection {
    pub name: String,
    pub step_id: String,
    pub output: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct LoopCarry {
    pub name: String,
    pub initial: JsonTemplate,
    pub step_id: String,
    pub output: String,
}
#[derive(Clone)]
pub struct ForEachDefinition {
    pub items: JsonTemplate,
    pub item_name: String,
    pub index_name: Option<String>,
    pub max_iterations: usize,
    pub on_error: LoopErrorPolicy,
    pub steps: Vec<StepDefinition>,
    pub collect: Vec<LoopCollection>,
}
#[derive(Clone)]
pub struct RepeatUntilDefinition {
    pub max_iterations: usize,
    pub interval_ms: u64,
    pub timeout_ms: u64,
    pub until: ConditionExpr,
    pub fail_when: Option<ConditionExpr>,
    pub carry: Vec<LoopCarry>,
    pub steps: Vec<StepDefinition>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Succeeded,
    CompletedWithErrors,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopKind {
    ForEach,
    RepeatUntil,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopFinishReason {
    Completed,
    ConditionMet,
    FailureCondition,
    MaxIterations,
    Timeout,
    StepFailed,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IterationLocation {
    pub step_id: String,
    pub index: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOrigin {
    Step,
    RunStart,
    RunFinish,
    FlowOutput,
}
/// Control-flow provenance and an opaque discriminator for adapters.
/// A validated code can itself contain a secret, so never display the original.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FailureMetadata {
    pub field: Option<Field>,
    pub(crate) masked_code: Option<Arc<str>>,
}
impl fmt::Debug for FailureMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FailureMetadata")
            .field("field", &self.field)
            .finish_non_exhaustive()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IterationFailure {
    /// Typed provenance for adapters. Keep the existing failure JSON shape.
    #[serde(skip)]
    pub origin: FailureOrigin,
    #[serde(skip)]
    pub metadata: FailureMetadata,
    pub iteration: Vec<IterationLocation>,
    pub failed_step: String,
    pub code: String,
    pub message: String,
}
impl IterationFailure {
    /// Compare a known discriminator independently of display redaction.
    pub fn is_code(&self, code: &'static str) -> bool {
        self.metadata.masked_code.as_deref().unwrap_or(&self.code) == code
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunReport {
    pub outcome: RunOutcome,
    pub outputs: FlowOutputs,
    /// Includes all failures, including ones handled by on_error: continue.
    pub failures: Vec<IterationFailure>,
    pub elapsed_ms: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FlowEvent {
    StepFailed {
        failure: IterationFailure,
    },
    LoopStarted {
        step_id: String,
        kind: LoopKind,
        limit: usize,
    },
    LoopWaiting {
        step_id: String,
        index: usize,
        interval_ms: u64,
    },
    FlowStarted {
        name: String,
    },
    StepStarted {
        step_id: String,
    },
    StepSkipped {
        step_id: String,
    },
    OutputExported {
        step_id: String,
        name: String,
        value: FlowValue,
    },
    Log {
        step_id: String,
        value: FlowValue,
    },
    StepFinished {
        step_id: String,
        success: bool,
    },
    IterationStarted {
        step_id: String,
        index: usize,
    },
    IterationFinished {
        step_id: String,
        index: usize,
        failures: Vec<IterationFailure>,
    },
    LoopFinished {
        step_id: String,
        total_executed: usize,
        reason: LoopFinishReason,
    },
    FlowFinished {
        report: RunReport,
    },
}
