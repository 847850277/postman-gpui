use crate::{FlowDiagnostic, FlowSource};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Keep the flattened properties at the schema root for tools/list clients.
fn exactly_one_source(schema: &mut schemars::Schema) {
    schema.insert(
        "oneOf".into(),
        serde_json::json!([
            {"required": ["document"], "properties": {"document": {"type": "object"}}},
            {"required": ["yaml"], "properties": {"yaml": {"type": "string"}}},
            {"required": ["path"], "properties": {"path": {"type": "string"}}}
        ]),
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = exactly_one_source)]
pub struct ResolveScopeArguments {
    #[serde(flatten)]
    pub source: FlowSource,
    /// Expanded expression field, e.g. flow.steps[1].params.id. A step index means
    /// insertion before it (the length appends). Use flow.outputs at the end.
    pub field: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = exactly_one_source)]
pub struct ExplainFlowArguments {
    #[serde(flatten)]
    pub source: FlowSource,
    /// Expanded step ID. Omit for an overview, supply for direct dependencies in both directions.
    pub step_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Site {
    /// Unambiguous field in the expanded document.
    pub field: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_field: Option<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Candidate {
    pub name: String,
    pub kind: &'static str,
    pub origin: Site,
    /// Expression, quoted calc symbol, or step/name pair in collect and carry.from.
    pub reference: Value,
    /// Static shape, "unknown" when data-dependent.
    pub value_type: &'static str,
    pub sensitive: bool,
    pub conditional: bool,
}

#[derive(Default, Debug, Serialize, JsonSchema)]
pub struct ResolveScopeOutput {
    pub valid: bool,
    pub position: Option<Site>,
    pub candidates: Vec<Candidate>,
    pub diagnostics: Vec<FlowDiagnostic>,
    pub truncated: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExplainedStep {
    pub id: String,
    pub kind: String,
    pub origin: Site,
    pub conditional: bool,
    pub possible_write: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<Site>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub enclosing_loops: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Site>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_when: Option<Site>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transaction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    pub outputs: Vec<Candidate>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Dependency {
    pub producer: Candidate,
    pub consumer: Site,
    /// Includes guarded steps, loop bodies and lazy expression branches.
    pub conditional: bool,
}

#[derive(Default, Debug, Serialize, JsonSchema)]
pub struct ExplainFlowOutput {
    pub valid: bool,
    pub steps: Vec<ExplainedStep>,
    pub dependencies: Vec<Dependency>,
    pub diagnostics: Vec<FlowDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_tool: Option<&'static str>,
    /// Expanded positions for resolve_scope, even when diagnostics point into includes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scope_fields: Vec<String>,
    pub truncated: bool,
}
