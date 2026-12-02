//! Versioned authoring, static domain selection and caller-polled execution.
mod document;
mod expr;
#[cfg(feature = "http")]
mod http;
mod outcome;
mod runtime;
mod schema;
#[cfg(feature = "sql")]
mod sql;
mod yaml;

pub use document::{input_value, parse_document, Document, Layout, MultiDocument, Position};
pub use runtime::{execute_document, MultiEvent, MultiRun, MultiSession};
pub use schema::multi_flow_schema_json;
#[cfg(feature = "sql")]
pub use sql::DatasourceConfig;

use common_flow as core;
use serde::Serialize;
use std::{collections::BTreeMap, fmt};

/// Available domain variants are always intersected with the Cargo features.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DomainSet {
    pub http: bool,
    pub sql: bool,
}
impl DomainSet {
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
    #[cfg(feature = "sql")]
    pub catalog: Option<std::sync::Arc<sql_flow::SqlCompileCatalog>>,
}

#[derive(Debug)]
pub enum FlowProblem {
    Document(String),
    Compile(Vec<core::Diagnostic>),
    #[cfg(feature = "http")]
    LegacyDocument(http_flow::DocumentError),
    #[cfg(feature = "http")]
    LegacyCompile(Vec<http_flow::Diagnostic>),
}
impl fmt::Display for FlowProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn diagnostics<T: fmt::Display>(values: &[T]) -> String {
            values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        }
        match self {
            Self::Document(v) => f.write_str(v),
            Self::Compile(v) => f.write_str(&diagnostics(v)),
            #[cfg(feature = "http")]
            Self::LegacyDocument(v) => v.fmt(f),
            #[cfg(feature = "http")]
            Self::LegacyCompile(v) => f.write_str(&diagnostics(v)),
        }
    }
}
impl std::error::Error for FlowProblem {}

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
