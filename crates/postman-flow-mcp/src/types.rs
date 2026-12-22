use super::*;

#[derive(Debug, Serialize, JsonSchema)]
pub struct CapabilitiesOutput {
    pub schema_versions: Vec<u64>,
    /// Domains available for authoring, independent of live transport support.
    pub domains: Vec<String>,
    /// Whether the host has enabled run_flow. Individual steps remain subject to policy.
    pub execution_enabled: bool,
    pub budgets: CapabilityBudgets,
    pub file_suffixes: &'static [&'static str],
    pub http_execution: HttpExecution,
    pub datasources: DatasourceCapabilities,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CapabilityBudgets {
    pub max_steps: usize,
    pub run_timeout_ms: Option<u64>,
    pub max_request_timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HttpExecution {
    Disabled,
    ClientUnavailable,
    DenyAll,
    AllowlistOnly,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DatasourceCapabilities {
    Disabled,
    FlowDeclared,
    Restricted {
        profiles: BTreeMap<String, DatasourceCapability>,
    },
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DatasourceCapability {
    pub dialect: &'static str,
    pub sensitive: bool,
    /// Compile-time permissions. Writes still require an approved target table.
    pub allowed_operations: Vec<&'static str>,
}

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
