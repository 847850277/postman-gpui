use super::*;
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaArguments {
    #[serde(default)]
    /// Defaults to 2. Version 1 requires HTTP.
    pub schema_version: Option<u64>,
    #[serde(default)]
    /// Optional subset of http and sql. Use [] for kernel steps only.
    pub domains: Option<Vec<String>>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunFlowArguments {
    #[serde(flatten)]
    pub source: FlowSource,
    #[serde(default)]
    /// JSON values keyed by declared flow input names.
    pub inputs: BTreeMap<String, Value>,
}
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowSource {
    /// Flow path under --root ending in .http.yml, .http.yaml, .flow.yml or .flow.yaml.
    #[serde(default)]
    pub path: Option<String>,
    /// Structured JSON representation of a complete v1 or v2 document.
    #[serde(default)]
    pub document: Option<BTreeMap<String, Value>>,
    /// Complete YAML source for an inline flow.
    #[serde(default)]
    pub yaml: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DslSchemaOutput {
    pub schema_version: u64,
    pub domains: Vec<String>,
    pub schema: Value,
    pub rules: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CheckOutput {
    pub valid: bool,
    pub summary: Option<CheckSummary>,
    pub diagnostics: Vec<FlowDiagnostic>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CheckSummary {
    pub schema_version: u64,
    pub name: String,
    pub step_count: usize,
}
