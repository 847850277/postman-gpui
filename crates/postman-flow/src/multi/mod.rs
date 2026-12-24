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
pub(crate) mod yaml;

pub use diagnostic::{
    safe_path as safe_field_path, FlowDiagnostic, FlowDiagnosticLocation, FlowProblem,
};
pub use document::summary::{FlowSummary, InputSummary, StepSummary};
pub use document::{
    input_value, parse_document, parse_for_authoring, parse_versioned_document,
    write_document_yaml, Document, Layout, MultiDocument, Position,
};
pub use runtime::{execute_document, MultiEvent, MultiRun, MultiSession};
pub use schema::multi_flow_schema_json;
#[cfg(feature = "sql")]
pub use sql::{
    apply_datasource_catalog, validate_datasource_catalog, DatasourceConfig, DatasourceProfiles,
};
pub use yaml::read as read_document_tree;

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
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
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
    /// Step location in the expanded v1 or v2 source, including enclosing loops.
    pub field: String,
    pub name: String,
    pub kind: StepKind,
    pub limit: Option<usize>,
}

/// One-based iteration in a CLI or MCP report. Kernel event indices are zero-based.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LoopIteration {
    pub step_id: String,
    pub iteration: usize,
    pub limit: usize,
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
