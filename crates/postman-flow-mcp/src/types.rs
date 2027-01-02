use super::*;
#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaArguments {
    #[serde(default)]
    #[schemars(schema_with = "schema_version_input")]
    /// Flow v2 only. Defaults to 2.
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
            { "type": "integer", "enum": [2] },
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
    /// Structured JSON representation of a complete v2 document.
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

/// One runtime failure. Authoring diagnostics keep their existing shape.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RunDiagnostic {
    /// Original kernel or host failure code.
    pub code: String,
    /// Field in the original source when known, otherwise in the expanded flow.
    pub location: multi::FlowDiagnosticLocation,
    /// Categorical summary without service or driver text.
    pub message: String,
    /// Suggested correction for this category.
    pub hint: String,
    /// Invocation and safe evidence for this failure.
    pub execution: ExecutionDiagnostic,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ExecutionDiagnostic {
    /// Classification for deciding what to inspect next.
    pub category: FailureCategory,
    /// Stage that produced the failure.
    pub origin: FailureOrigin,
    /// Zero-based step position in its expanded enclosing list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// Zero-based failed HTTP check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_index: Option<usize>,
    /// Zero-based failed SQL assertion, when observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assertion_index: Option<usize>,
    /// Enclosing loop invocations, outermost first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub iteration: Vec<RunIteration>,
    /// Allowlisted status codes, transport kind or SQL assertion metadata.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<&'static str, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunIteration {
    /// Loop step ID, masked if sensitive.
    pub step_id: String,
    /// Zero-based item or repetition number, omitted if sensitive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailureOrigin {
    Step,
    RunStart,
    RunFinish,
    FlowOutput,
    Run,
    #[serde(rename = "[REDACTED]")]
    Redacted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    HostPolicy,
    HttpCheck,
    HttpRequest,
    HttpTransport,
    HttpTimeout,
    HttpExport,
    SqlAssertion,
    SqlProjection,
    SqlDriver,
    SqlResultLimit,
    SqlParameters,
    SqlType,
    SqlTransaction,
    SqlLifecycle,
    Expression,
    UnavailableInput,
    UnavailableOutput,
    UnavailableCarry,
    InvalidItems,
    FailureCondition,
    MaxIterations,
    Timeout,
    Cancelled,
    RunTimeout,
    Other,
    #[serde(rename = "[REDACTED]")]
    Redacted,
}
