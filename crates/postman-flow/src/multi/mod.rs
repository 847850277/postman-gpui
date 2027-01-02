//! Flow v2 authoring, static domain selection and caller-polled execution.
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
#[cfg(feature = "http")]
pub use http::{HttpFileField, HttpFileStep, MAX_HTTP_FILE_BYTES};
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
    /// Whether this for_each recovers child failures with on_error: continue.
    pub continue_on_error: bool,
    /// Zero-based position in the enclosing list after include expansion.
    pub step_index: usize,
    /// Path in the merged document, suitable for `MergedDocument::field_origin`.
    pub field: String,
    /// Expected status for each HTTP check, or None for a non-status check.
    pub http_status_checks: Vec<Option<u16>>,
    /// HTTP export names in declaration order, independent of kernel map order.
    pub http_exports: Vec<String>,
}

#[derive(Clone)]
pub struct CompiledFlow {
    plan: core::FlowPlan,
    #[cfg(feature = "sql")]
    datasources: std::sync::Arc<sql_flow::SqlCompileCatalog>,
    steps: BTreeMap<String, StepInfo>,
}
impl CompiledFlow {
    pub fn schema_version(&self) -> u64 {
        2
    }

    pub fn name(&self) -> &str {
        self.plan.name()
    }
    pub fn step_count(&self) -> usize {
        self.plan.step_count()
    }
    pub fn steps(&self) -> &BTreeMap<String, StepInfo> {
        &self.steps
    }
    pub fn declares_input(&self, name: &str) -> bool {
        self.plan.inputs().iter().any(|i| i.name == name)
    }
    pub fn typed_plan(&self) -> &core::FlowPlan {
        &self.plan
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
        session.inputs.insert(name, input_value(raw)?);
    }
    execute_document(plan, transport, session)
}
