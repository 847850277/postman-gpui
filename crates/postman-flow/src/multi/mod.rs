//! Versioned authoring, static domain selection and caller-polled execution.
pub(crate) mod diagnostic;
mod document;
mod expr;
#[cfg(feature = "http")]
mod http;
mod outcome;
mod runtime;
mod schema;
#[cfg(feature = "sql")]
mod sql;
pub mod trace;
pub(crate) mod yaml;

pub use diagnostic::{FlowDiagnostic, FlowDiagnosticLocation, FlowProblem};
pub use document::summary::{FlowSummary, InputSummary, StepSummary};
pub use document::{
    input_value, parse_document, parse_versioned_document, write_document_yaml, Document, Layout,
    MultiDocument, Position,
};
pub use runtime::{execute_document, MultiEvent, MultiRun, MultiSession};
pub use schema::multi_flow_schema_json;
#[cfg(feature = "sql")]
pub use sql::{validate_datasource_catalog, DatasourceConfig, DatasourceProfiles};

pub use trace::{
    ExecutionTrace, ExecutionTraceBuilder, TraceExporter, TraceLimits, TraceOptions, TraceSink,
    TraceUpdate,
};

use common_flow as core;
use serde::Serialize;
use std::collections::BTreeMap;

/// Available domain variants are always intersected with the Cargo features.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DomainSet {
    pub http: bool,
    pub sql: bool,
}
impl DomainSet {
    pub fn intersection(self, other: Self) -> Self {
        Self {
            http: self.http && other.http,
            sql: self.sql && other.sql,
        }
    }
    pub fn contains(self, other: Self) -> bool {
        self.intersection(other) == other
    }

    pub const ALL: Self = Self {
        http: true,
        sql: true,
    };
    pub const HTTP: Self = Self {
        http: true,
        sql: false,
    };
    pub const SQL: Self = Self {
        http: false,
        sql: true,
    };
    pub const NONE: Self = Self {
        http: false,
        sql: false,
    };
}
impl Default for DomainSet {
    fn default() -> Self {
        Self::ALL
    }
}

#[derive(Default, Clone)]
pub struct CompileOptions {
    pub domains: DomainSet,
    pub max_steps: Option<usize>,
    #[cfg(feature = "sql")]
    pub catalog: Option<std::sync::Arc<sql_flow::SqlCompileCatalog>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Http,
    Sql,
    SqlTransaction,
    ForEach,
    RepeatUntil,
    IterationOutcome,
}

#[derive(Clone, Debug)]
pub struct StepInfo {
    pub name: String,
    pub kind: StepKind,
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub struct CompiledFlow {
    plan: VersionedPlan,
    steps: BTreeMap<String, StepInfo>,
    // V1 events omit the error policy needed to distinguish a recovered
    // iteration from a failure propagated through the enclosing loop.
    #[cfg(feature = "http")]
    legacy_continue: std::collections::BTreeSet<String>,
}
#[derive(Clone)]
enum VersionedPlan {
    #[cfg(feature = "http")]
    Legacy(http_flow::FlowPlan),
    Multi {
        plan: core::FlowPlan,
        #[cfg(feature = "sql")]
        datasources: std::sync::Arc<sql_flow::SqlCompileCatalog>,
    },
}
impl CompiledFlow {
    pub fn schema_version(&self) -> u64 {
        match &self.plan {
            #[cfg(feature = "http")]
            VersionedPlan::Legacy(_) => 1,
            VersionedPlan::Multi { .. } => 2,
        }
    }

    pub fn name(&self) -> &str {
        match &self.plan {
            #[cfg(feature = "http")]
            VersionedPlan::Legacy(plan) => plan.name(),
            VersionedPlan::Multi { plan, .. } => plan.name(),
        }
    }
    pub fn step_count(&self) -> usize {
        match &self.plan {
            #[cfg(feature = "http")]
            VersionedPlan::Legacy(plan) => plan.step_count(),
            VersionedPlan::Multi { plan, .. } => plan.step_count(),
        }
    }
    pub fn steps(&self) -> &BTreeMap<String, StepInfo> {
        &self.steps
    }
    pub fn declares_input(&self, name: &str) -> bool {
        match &self.plan {
            #[cfg(feature = "http")]
            VersionedPlan::Legacy(plan) => plan.inputs().iter().any(|i| i.name == name),
            VersionedPlan::Multi { plan, .. } => plan.inputs().iter().any(|i| i.name == name),
        }
    }
    pub fn typed_plan(&self) -> Option<&core::FlowPlan> {
        match &self.plan {
            #[cfg(feature = "http")]
            VersionedPlan::Legacy(_) => None,
            VersionedPlan::Multi { plan, .. } => Some(plan),
        }
    }
}

/// Compile merged YAML, leaving source locations available for the caller's diagnostics.
pub fn compile_flow(source: &str, options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
    parse_document(source)?.compile(options)
}

/// Bind declared JSON inputs with the plan's schema rules and start the event stream.
/// Ignore unrelated names so callers can share inputs across a suite.
#[cfg(feature = "http")]
pub fn start_compiled_flow<'a, T: postman_http::HttpTransport + 'a>(
    transport: T,
    plan: CompiledFlow,
    inputs: impl IntoIterator<Item = (String, serde_json::Value)>,
    mut session: MultiSession,
) -> Result<MultiRun<'a>, String> {
    for (name, raw) in inputs {
        if !plan.declares_input(&name) {
            continue;
        }
        let value = if plan.schema_version() == 1 {
            core::FlowValue::from_legacy_json(raw)
        } else {
            input_value(raw)?
        };
        session.inputs.insert(name, value);
    }
    execute_document(plan, transport, session)
}
