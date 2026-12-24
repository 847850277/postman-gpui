use super::*;
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaArguments {
    #[serde(default)]
    pub schema_version: Option<u64>,
    #[serde(default)]
    pub domains: Option<Vec<String>>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunFlowArguments {
    #[serde(flatten)]
    pub source: FlowSource,
    #[serde(default)]
    pub inputs: BTreeMap<String, Value>,
}
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowSource {
    /// Relative flow path under the configured MCP workspace root.
    #[serde(default)]
    pub path: Option<String>,
    /// Structured JSON representation of a complete v1 or v2 document.
    #[serde(default)]
    pub document: Option<BTreeMap<String, Value>>,
    /// Complete YAML source. Prefer `document` for Agent-generated flows.
    #[serde(default)]
    pub yaml: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateFlowArguments {
    /// Relative destination ending in .http.yml, .http.yaml, .flow.yml, or .flow.yaml.
    pub path: String,
    /// Structured JSON representation of the complete Flow document.
    pub document: BTreeMap<String, Value>,
    /// Replace an existing regular file. Defaults to false.
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DslSchemaOutput {
    pub schema_version: u64,
    pub domains: Vec<String>,
    pub schema: Value,
    pub rules: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExamplesOutput {
    pub examples: Vec<FlowExample>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FlowExample {
    pub name: String,
    pub description: String,
    pub flow_name: String,
    pub document: Value,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ValidateFlowOutput {
    pub valid: bool,
    pub schema_version: Option<u64>,
    pub summary: Option<FlowSummary>,
    pub canonical_yaml: Option<String>,
    pub diagnostics: Vec<FlowDiagnostic>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CreateFlowOutput {
    pub created: bool,
    pub path: String,
    pub summary: FlowSummary,
    pub canonical_yaml: String,
}
