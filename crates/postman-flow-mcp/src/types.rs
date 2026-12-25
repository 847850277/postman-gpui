use super::*;
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaArguments {
    #[serde(default)]
    #[schemars(schema_with = "schema_version_input")]
    /// Defaults to 2. Version 1 requires HTTP.
    pub schema_version: Option<u64>,
    #[serde(default)]
    #[schemars(schema_with = "domains_input")]
    /// Optional subset of http and sql. Use [] for kernel steps only.
    pub domains: Option<Vec<String>>,
}

// Advertise the supported choices without changing direct-call deserialization,
// including the existing ["none"] domain alias.
fn schema_version_input(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "anyOf": [
            { "type": "integer", "enum": [1, 2] },
            { "type": "null" }
        ]
    })
}

fn domains_input(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "anyOf": [
            { "type": "array", "items": { "type": "string", "enum": ["http", "sql"] } },
            { "type": "null" }
        ]
    })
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
/// Schema and guidance for authoring a Flow document.
pub struct DslSchemaOutput {
    /// Version of the returned Flow schema.
    pub schema_version: u64,
    /// Enabled domains included in this schema.
    pub domains: Vec<String>,
    /// JSON Schema for a complete Flow document.
    pub schema: Value,
    /// Authoring rules for the selected schema.
    pub rules: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
/// Validation result for a Flow document.
pub struct CheckOutput {
    /// Whether the flow compiled successfully.
    pub valid: bool,
    /// Compiled flow details, or null when validation fails.
    pub summary: Option<CheckSummary>,
    /// Diagnostics for fields that need correction.
    pub diagnostics: Vec<FlowDiagnostic>,
}

#[derive(Debug, Serialize, JsonSchema)]
/// Details of a successfully compiled flow.
pub struct CheckSummary {
    /// Schema version of the compiled flow.
    pub schema_version: u64,
    /// Name declared by the flow.
    pub name: String,
    /// Number of top-level steps in the compiled flow.
    pub step_count: usize,
}
