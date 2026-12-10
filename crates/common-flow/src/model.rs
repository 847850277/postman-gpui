use crate::{
    ConditionExpr, Diagnostic, DiagnosticLocation, FlowValue, JsonTemplate, ResourceBag,
    ValueReference,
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
    /// Stable assertion ID -> failure code. Only declared assertion failures can
    /// satisfy an expected-failure annotation; operational errors remain failures.
    fn assertion_contracts(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    /// Defer declared expression resolution until `StepContext::resolve` is called.
    /// Useful for checks and protocol parameters whose evaluation is conditional.
    fn lazy_reads(&self) -> bool {
        false
    }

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
    pub(crate) redact: &'a (dyn Fn(&str) -> String + Sync),
    pub(crate) resolve: &'a (dyn Fn(&str) -> Result<FlowValue, String> + Sync),
    pub(crate) logs: &'a mut Vec<FlowValue>,
}
impl StepContext<'_> {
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
    Assertion,
    /// A domain timeout. It ends the loop only if its deadline has elapsed.
    Timeout,
    Cancelled,
}
#[derive(Clone)]
pub struct StepError {
    pub kind: StepErrorKind,
    pub assertions: Box<[String]>,
    pub code: String,
    pub message: FlowValue,
}
impl StepError {
    pub fn new(code: impl Into<String>, message: impl Into<FlowValue>) -> Self {
        Self {
            kind: StepErrorKind::Failure,
            assertions: Box::default(),
            code: code.into(),
            message: message.into(),
        }
    }
}
impl StepError {
    pub fn assertion(
        code: impl Into<String>,
        assertions: Vec<String>,
        message: impl Into<FlowValue>,
    ) -> Self {
        Self {
            kind: StepErrorKind::Assertion,
            assertions: assertions.into_boxed_slice(),
            code: code.into(),
            message: message.into(),
        }
    }
    /// Domain-requested cancellation unwinds all loops, including Continue bodies.
    pub fn cancelled() -> Self {
        Self {
            kind: StepErrorKind::Cancelled,
            assertions: Box::default(),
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
    pub finally: Option<CleanupDefinition>,
}
impl FlowDefinition {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            inputs: vec![],
            steps: vec![],
            outputs: vec![],
            finally: None,
        }
    }
}
#[derive(Clone)]
pub struct StepDefinition {
    pub precondition: Option<crate::Precondition>,
    pub known_issue: Option<crate::KnownIssue>,
    pub id: String,
    pub name: String,
    pub when: Option<ConditionExpr>,
    pub action: StepAction,
    pub finally: Option<CleanupDefinition>,
}
impl StepDefinition {
    pub fn new(id: impl Into<String>, action: StepAction) -> Self {
        let id = id.into();
        Self {
            precondition: None,
            known_issue: None,
            name: id.clone(),
            id,
            when: None,
            action,
            finally: None,
        }
    }
    pub fn when(mut self, condition: ConditionExpr) -> Self {
        self.when = Some(condition);
        self
    }
}
#[derive(Clone)]
pub enum StepAction {
    Assert(ConditionExpr),
    Domain(Arc<dyn DomainStep>),
    Group(GroupDefinition),
    Subflow(crate::SubflowDefinition),
    ForEach(ForEachDefinition),
    RepeatUntil(RepeatUntilDefinition),
}
/// A lexical sequence. Only declared exports escape; groups do not consume loop depth.
#[derive(Clone)]
pub struct GroupDefinition {
    pub steps: Vec<StepDefinition>,
    pub outputs: Vec<FlowOutputSpec>,
}
/// Cooperative cleanup. Direct stream drop still relies on synchronous resource guards.
#[derive(Clone)]
pub struct CleanupDefinition {
    pub steps: Vec<StepDefinition>,
    pub timeout_ms: u64,
    pub max_steps: usize,
}
impl CleanupDefinition {
    pub fn new(steps: Vec<StepDefinition>) -> Self {
        Self {
            steps,
            timeout_ms: 5_000,
            max_steps: 1_000,
        }
    }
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
    Blocked,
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
    Blocked,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureOrigin {
    Step,
    Cleanup,
    RunStart,
    RunFinish,
    FlowOutput,
}
impl FailureOrigin {
    fn ordinary(&self) -> bool {
        *self != Self::Cleanup
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IterationFailure {
    /// Typed provenance for adapters. Keep the existing failure JSON shape.
    #[serde(rename = "phase", skip_serializing_if = "FailureOrigin::ordinary")]
    pub origin: FailureOrigin,
    pub iteration: Vec<IterationLocation>,
    pub failed_step: String,
    pub code: String,
    pub message: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<crate::OutcomeReport>,
    pub outcome: RunOutcome,
    pub outputs: FlowOutputs,
    /// Includes all failures, including ones handled by on_error: continue.
    pub failures: Vec<IterationFailure>,
    pub elapsed_ms: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FlowEvent {
    StepClassified {
        classification: Box<crate::StepClassification>,
    },
    AssertionEvaluated {
        step_id: String,
        success: bool,
    },
    GroupStarted {
        step_id: String,
    },
    GroupFinished {
        step_id: String,
    },
    CleanupStarted {
        step_id: String,
        timeout_ms: u64,
        max_steps: usize,
    },
    CleanupFinished {
        step_id: String,
        success: bool,
        failure_count: usize,
    },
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
