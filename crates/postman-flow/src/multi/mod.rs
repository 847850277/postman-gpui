//! Versioned authoring, static domain selection and caller-polled execution.
mod diagnostic;
mod document;
mod expr;
#[cfg(feature = "http")]
mod http;
mod outcome;
mod runtime;
mod schema;
#[cfg(feature = "sql")]
mod sql;
mod workspace;
mod yaml;
pub use workspace::{ModuleLimits, ModuleResolver, ModuleWorkspace};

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

use common_flow as core;
use serde::{Deserialize, Serialize};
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
    Assert,
    Group,
    Subflow,
    Http,
    Sql,
    SqlTransaction,
    ForEach,
    RepeatUntil,
    IterationOutcome,
}

/// Relative definition site and ordered import/call chain. Never an absolute host path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SourceLocation {
    pub file: String,
    pub field: String,
    pub chain: Vec<SourceFrame>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SourceFrame {
    pub file: String,
    pub field: String,
}

impl SourceLocation {
    pub fn redact_labels(&mut self, redact: impl Fn(&mut String)) {
        redact(&mut self.file);
        redact(&mut self.field);
        for frame in &mut self.chain {
            redact(&mut frame.file);
            redact(&mut frame.field);
        }
    }
}

#[derive(Clone, Debug)]
pub struct StepInfo {
    pub name: String,
    pub kind: StepKind,
    pub limit: Option<usize>,
    pub source: Option<SourceLocation>,
}

#[derive(Clone)]
pub struct CompiledFlow {
    plan: VersionedPlan,
    steps: BTreeMap<String, StepInfo>,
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
