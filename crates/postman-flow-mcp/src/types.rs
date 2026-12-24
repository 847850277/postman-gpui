use super::*;

#[derive(Debug, Serialize, JsonSchema)]
pub struct CapabilitiesOutput {
    pub schema_versions: Vec<u64>,
    /// Domains available for authoring, independent of live transport support.
    pub domains: Vec<String>,
    /// Whether the host has enabled run_flow. Individual steps remain subject to policy.
    pub execution_enabled: bool,
    /// Whether read_flow may return original and merged YAML on explicit request.
    pub source_read_enabled: bool,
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
        /// One or more aliases were withheld.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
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

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DslHelpArguments {
    /// Omit for a topic index. Use a stable key such as "filter" for details.
    pub topic: Option<String>,
    #[serde(flatten)]
    pub scope: SchemaArguments,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListExamplesArguments {
    /// Request metadata only. Search and scope filters also select the index.
    #[serde(default)]
    pub index: bool,
    /// Case-insensitive substring in the example metadata.
    pub query: Option<String>,
    #[serde(flatten)]
    pub scope: SchemaArguments,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetExampleArguments {
    /// Stable ID from list_flow_examples or get_dsl_help.
    pub id: String,
    #[serde(flatten)]
    pub scope: SchemaArguments,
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
pub struct ExamplesOutput<T = FlowExample> {
    pub examples: Vec<T>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ListedExample {
    Full(FlowExample),
    Index(ExampleInfo),
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ExampleInfo {
    pub id: &'static str,
    pub description: &'static str,
    pub flow_name: String,
    pub schema_version: u64,
    pub domains: Vec<String>,
    pub features: &'static [&'static str],
    pub required_profiles: Vec<String>,
    pub required_inputs: Vec<String>,
    /// Prerequisites to check before running. Compilation never grants permission.
    pub run_requirements: Vec<&'static str>,
    pub topics: &'static [&'static str],
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GetExampleOutput {
    #[serde(flatten)]
    pub info: ExampleInfo,
    /// Complete, flattened document suitable for validate_flow.
    pub document: Value,
    /// Split examples also include the unmodified entry and its companion files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_path: Option<&'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<&'static str, &'static str>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DslHelpOutput {
    pub schema_version: u64,
    pub domains: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<TopicHelp>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TopicSummary {
    pub key: &'static str,
    pub summary: &'static str,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TopicHelp {
    #[serde(flatten)]
    pub info: TopicSummary,
    /// Unconditional requirements for the syntax variant in the example.
    pub required_fields: &'static [&'static str],
    /// Field paths and the conditions that make them required.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub conditional_fields: BTreeMap<&'static str, &'static str>,
    pub example: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_note: Option<&'static str>,
    pub common_mistakes: &'static [&'static str],
    pub related_topics: Vec<&'static str>,
    pub example_ids: Vec<&'static str>,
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
    /// The saved YAML, or null when workspace source disclosure is disabled.
    pub canonical_yaml: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListFlowsArguments {
    /// Search this workspace-relative directory and its descendants.
    pub directory: Option<String>,
    /// Case-insensitive substring of the relative path or flow name.
    pub query: Option<String>,
    /// Resume with next_offset from the previous page with the same filters.
    #[serde(default)]
    pub offset: usize,
    /// 1 to 100 results per page. Defaults to 25.
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct WorkspaceFlow {
    pub path: String,
    pub flow_name: Option<String>,
    pub schema_version: Option<u64>,
    pub domains: Vec<String>,
    /// Null when the source was inaccessible or exceeded a discovery budget.
    pub valid: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ListFlowsOutput {
    pub flows: Vec<WorkspaceFlow>,
    pub next_offset: Option<usize>,
    pub truncated: bool,
    pub inaccessible: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFlowArguments {
    /// Owning entry, with a supported flow suffix.
    pub path: String,
    /// Select an included workspace-relative file through its owning entry.
    pub fragment: Option<String>,
    /// Request original and merged YAML. Requires source_read_enabled.
    #[serde(default)]
    pub include_source: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct FlowInclude {
    pub path: String,
    pub prefix: Option<String>,
    pub location: multi::FlowDiagnosticLocation,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ReadFlowOutput {
    #[serde(flatten)]
    pub info: WorkspaceFlow,
    /// Whole-graph revision, or null if source expansion did not finish.
    pub revision: Option<String>,
    pub source_path: String,
    /// Revision of the selected file alone.
    pub source_revision: String,
    pub includes: Vec<FlowInclude>,
    /// Expanded step fields and IDs mapped back to file and source_field.
    pub locations: Vec<Site>,
    pub diagnostics: Vec<FlowDiagnostic>,
    pub truncated: bool,
    /// Exact original text of source_path, including comments and line endings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_yaml: Option<String>,
    /// Canonical validation preview of the entire entry, only for valid flows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_yaml: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchFlowArguments {
    /// Owning entry, even for a fragment edit.
    pub path: String,
    /// Exact source_path selected with read_flow, never an expanded step ID.
    pub source_path: String,
    /// Complete graph revision returned by read_flow.
    pub revision: String,
    /// Revision of source_path from the same read.
    pub source_revision: String,
    /// One to 16 operations in source order. Each sees preceding edits.
    #[schemars(length(min = 1, max = 16))]
    pub operations: Vec<PatchOperation>,
    /// Default is a dry run. Only true publishes the verified edit.
    #[serde(default)]
    pub apply: bool,
    /// Required on apply. Copy from a preview of the same edit.
    pub preview_revision: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PatchOperation {
    /// An existing source field, e.g. flow.steps[0].params.n.literal.
    Replace { field: String, value: Value },
    /// Insert before the source step index. The list length appends.
    InsertStep { field: String, step: Value },
    /// Remove an existing concrete step, e.g. flow.steps[1].
    RemoveStep { field: String },
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PatchChange {
    pub op: &'static str,
    pub field: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PatchUse {
    #[serde(flatten)]
    pub site: FlowInclude,
    /// Outer include sites from the owning entry down to the immediate parent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<FlowInclude>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PatchFlowOutput {
    pub applied: bool,
    pub path: String,
    pub source_path: String,
    /// Current on-disk revisions. Unchanged during preview.
    pub revision: String,
    pub source_revision: String,
    /// Expected graph revision after applying this proposal.
    pub preview_revision: String,
    /// Source coordinates only. No old or new values.
    pub changes: Vec<PatchChange>,
    /// Each occurrence of the selected fragment within this entry.
    pub affected_uses: Vec<PatchUse>,
}
