//! Stdio MCP authoring tools and host-controlled execution of compiled flows.
mod analysis;
mod discovery;
mod examples;
mod help;
mod patch;
mod policy;
mod run;
mod transport;
mod types;
mod workspace;

use std::{collections::BTreeMap, path::Path, sync::Arc};

pub use analysis::types::*;
pub use policy::{parse_domains, FlowMcpConfig, HostSecurityPolicy};
use postman_flow::multi::{self, CompileOptions, Document, DomainSet, FlowDiagnostic, FlowProblem};
pub use postman_flow::multi::{FlowSummary, InputSummary, StepSummary};
pub use run::{FailureCategory, RunDiagnostic, RunFlowOutput, RunStep};
pub use transport::PolicyHttpTransport;
pub use types::*;

use rmcp::{
    handler::server::wrapper::{Json, Parameters},
    model::{
        Implementation, ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
        ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router, ErrorData, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DSL_REFERENCE: &str = include_str!("../../postman-flow/README.md");
const FLOW_PROTOCOL: &str = include_str!("../FLOW_PROTOCOL.md");
const PROTOCOL_URI: &str = "flow://protocol";
const PROTOCOL_MIME: &str = "text/markdown";

#[derive(Clone)]
pub struct FlowMcpServer {
    workspace: Arc<workspace::Workspace>,
    allow_source_read: bool,
    options: CompileOptions,
    examples: Arc<examples::Catalog>,
    policy: Option<Arc<HostSecurityPolicy>>,
    #[cfg(feature = "http-client")]
    client: Option<postman_request::RequestClient>,
}
fn details(problem: &FlowProblem) -> String {
    serde_json::to_string(&problem.diagnostics()).expect("serializable flow diagnostics")
}
fn source_details(source: &postman_flow::files::MergedDocument, problem: &FlowProblem) -> String {
    serde_json::to_string(&source.diagnostics(problem)).expect("serializable flow diagnostics")
}

impl FlowMcpServer {
    pub fn new(root: impl AsRef<Path>, max_steps: Option<usize>) -> Result<Self, String> {
        Self::with_config(FlowMcpConfig {
            root: root.as_ref().into(),
            max_steps: max_steps.unwrap_or(policy::DEFAULT_MAX_STEPS),
            ..Default::default()
        })
    }
    pub fn with_config(config: FlowMcpConfig) -> Result<Self, String> {
        if config.enable_run != config.policy.is_some() {
            return Err("--enable-run and --policy FILE must be supplied together".into());
        }
        if config.max_steps == 0 {
            return Err("max_steps must be greater than zero".into());
        }
        let mut workspace = workspace::Workspace::new(&config.root)?;
        let mut options = CompileOptions {
            domains: config.domains,
            max_steps: Some(config.max_steps),
            catalog: policy::static_catalog(&config.datasources)?,
        };
        let policy = config
            .policy
            .as_deref()
            .map(HostSecurityPolicy::load)
            .transpose()?
            .map(Arc::new);
        if let Some(policy) = &policy {
            options.domains = options.domains.intersection(policy.domains);
            options.max_steps = Some(config.max_steps.min(policy.budgets.max_steps));
            let runtime = policy.sql.catalog();
            if let Some(catalog) = &mut options.catalog {
                multi::apply_datasource_catalog(Arc::make_mut(catalog), &runtime)
                    .map_err(|p| details(&p))?;
            } else {
                options.catalog = Some(runtime);
            }
        }
        #[cfg(feature = "http-client")]
        let client = policy
            .as_ref()
            .map(|_| postman_request::RequestClient::try_new_stateless("postman-flow-mcp"))
            .transpose()
            .map_err(|_| "cannot initialize HTTP client")?;
        for file in config.datasources.iter().chain(config.policy.iter()) {
            workspace.loader.exclude_file(file)?;
        }
        Ok(Self {
            #[cfg(feature = "http-client")]
            client,
            workspace: Arc::new(workspace),
            allow_source_read: config.allow_source_read,
            options,
            examples: Arc::default(),
            policy,
        })
    }

    fn selected_domains(&self, args: &SchemaArguments) -> Result<DomainSet, String> {
        let enabled = self.options.domains;
        let domains = match &args.domains {
            Some(names) => parse_domains(names.iter().map(String::as_str))?,
            None if args.schema_version == Some(1) => DomainSet::HTTP,
            None => enabled,
        };
        if !enabled.contains(domains) {
            return Err("requested domain is disabled on this server".into());
        }
        match args.schema_version {
            Some(1) if domains != DomainSet::HTTP => {
                Err("schema_version 1 requires the HTTP domain alone".into())
            }
            None | Some(1 | 2) => Ok(domains),
            _ => Err("unsupported schema_version (expected 1 or 2)".into()),
        }
    }

    /// The original Rust API and no-argument MCP response both use the full list.
    pub fn list_flow_examples(&self) -> Result<Json<ExamplesOutput>, String> {
        examples::legacy(self).map(Json)
    }

    fn source(&self, source: FlowSource) -> Result<(String, String), String> {
        match (source.path, source.document, source.yaml) {
            (Some(path), None, None) => self.workspace.read(&path).map(|yaml| (yaml, path)),
            (None, Some(doc), None) => serde_json::to_string(&doc)
                .map(|yaml| (yaml, "<draft>".into()))
                .map_err(|_| "invalid JSON document".into()),
            (None, None, Some(yaml)) => Ok((yaml, "<draft>".into())),
            _ => Err("provide exactly one of path, document or yaml".into()),
        }
    }

    fn resolved(&self, args: FlowSource) -> Result<postman_flow::files::MergedDocument, String> {
        let (yaml, name) = self.source(args)?;
        self.workspace
            .loader
            .merge(&yaml, &name)
            .map_err(|p| details(&p))
    }

    fn validate_merged(
        &self,
        source: &str,
        merged: &Result<postman_flow::files::MergedDocument, FlowProblem>,
    ) -> ValidateFlowOutput {
        let (schema_version, result) = match merged {
            Ok(merged) => {
                let (version, doc) = multi::parse_versioned_document(&merged.yaml);
                (
                    version,
                    doc.and_then(|d| self.canonical(d))
                        .map_err(|p| merged.diagnostics(&p)),
                )
            }
            Err(problem) => (
                multi::parse_versioned_document(source).0,
                Err(problem.diagnostics()),
            ),
        };
        match result {
            Ok((summary, yaml)) => ValidateFlowOutput {
                valid: true,
                schema_version,
                summary: Some(summary),
                canonical_yaml: Some(yaml),
                diagnostics: vec![],
            },
            Err(problem) => ValidateFlowOutput {
                valid: false,
                schema_version,
                summary: None,
                canonical_yaml: None,
                diagnostics: problem,
            },
        }
    }

    /// Saving a composed document and returning its contents are separate decisions.
    fn canonical_preview(&self, yaml: String, workspace_source: bool) -> Option<String> {
        (!workspace_source || (self.allow_source_read && !self.protected_text(&yaml)))
            .then_some(yaml)
    }

    fn canonical(&self, doc: Document) -> Result<(FlowSummary, String), FlowProblem> {
        let summary = doc.summary();
        let yaml = multi::write_document_yaml(&doc)?;
        doc.compile(&self.options)?;
        let saved = multi::parse_document(&yaml)?;
        if saved.summary() != summary || multi::write_document_yaml(&saved)? != yaml {
            return Err(FlowDiagnostic {
                code: "Serialization".into(),
                location: multi::FlowDiagnosticLocation {
                    field: "$".into(),
                    ..Default::default()
                },
                message: "Canonical document did not round-trip".into(),
                hint: "Check document values and layout.".into(),
            }
            .into());
        }
        saved.compile(&self.options)?;
        Ok((summary, yaml))
    }
}

#[tool_router]
impl FlowMcpServer {
    #[tool(
        name = "get_capabilities",
        description = "Discover supported Flow versions, authoring domains, execution limits, HTTP access and datasource metadata before drafting a flow.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn get_capabilities(&self) -> Json<CapabilitiesOutput> {
        let domains = self.options.domains;
        let policy = self.policy.as_deref();
        let http = policy.filter(|_| domains.http);
        Json(CapabilitiesOutput {
            schema_versions: if domains.http { vec![1, 2] } else { vec![2] },
            domains: policy::names(domains),
            execution_enabled: policy.is_some(),
            source_read_enabled: self.allow_source_read,
            budgets: CapabilityBudgets {
                max_steps: self
                    .options
                    .max_steps
                    .expect("MCP always sets a step limit"),
                run_timeout_ms: policy.map(|p| p.budgets.run_timeout_ms),
                max_request_timeout_ms: http.map(|p| p.budgets.max_request_timeout_ms),
            },
            file_suffixes: workspace::FLOW_SUFFIXES,
            http_execution: match http {
                None => HttpExecution::Disabled,
                Some(_) if !cfg!(feature = "http-client") => HttpExecution::ClientUnavailable,
                Some(p) if p.http_allowlist.is_empty() => HttpExecution::DenyAll,
                Some(_) => HttpExecution::AllowlistOnly,
            },
            datasources: policy::datasource_capabilities(&self.options, policy),
        })
    }

    #[tool(
        name = "get_dsl_schema",
        description = "Get the selected version and domain subset of the flow JSON Schema. Defaults to v2 and the host's enabled domains."
    )]
    pub fn get_dsl_schema(
        &self,
        Parameters(args): Parameters<SchemaArguments>,
    ) -> Result<Json<DslSchemaOutput>, String> {
        let version = args.schema_version.unwrap_or(2);
        let domains = self.selected_domains(&args)?;
        let schema = if version == 1 {
            serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON)
                .expect("embedded v1 schema")
        } else {
            multi::multi_flow_schema_json(domains)
        };
        let mut rules=vec![
            "Use declared inputs, loop bindings and exports of earlier visible steps.".into(),
            "Bound for_each and repeat_until. Use collect exports and carry to share results across loop boundaries.".into(),
            "Validate the draft and correct diagnostics before calling create_flow.".into(),
        ];
        if domains.http {
            rules.push("Use inline HTTP requests or named API bindings. Supply credentials as sensitive runtime inputs.".into());
        }
        if domains.sql {
            rules.push("Declare credential-free datasources. Bind SQL parameters and use only writes and tables permitted by the host.".into());
        }
        Ok(Json(DslSchemaOutput {
            schema_version: version,
            domains: policy::names(domains),
            schema,
            rules,
        }))
    }

    #[tool(
        name = "get_dsl_reference",
        description = "Read the multi-domain v2 and legacy HTTP v1 authoring reference and active domain selection."
    )]
    pub fn get_dsl_reference(&self) -> String {
        let selected = policy::names(self.options.domains);
        format!(
            "Active domains: {}\n\n{DSL_REFERENCE}",
            if selected.is_empty() {
                "none".into()
            } else {
                selected.join(", ")
            }
        )
    }
    #[tool(
        name = "get_dsl_help",
        description = "List DSL topics or read one topic with a short example, common mistakes and compatible example IDs. Defaults to v2 and active domains.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn get_dsl_help(
        &self,
        Parameters(args): Parameters<DslHelpArguments>,
    ) -> Result<Json<DslHelpOutput>, String> {
        help::lookup(self, args).map(Json)
    }

    #[tool(
        name = "list_flow_examples",
        description = "Use index=true or a query to search compatible example metadata across versions. No arguments returns the original full documents.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn list_flow_examples_with_options(
        &self,
        Parameters(args): Parameters<ListExamplesArguments>,
    ) -> Result<Json<ExamplesOutput<ListedExample>>, String> {
        examples::list(self, args).map(Json)
    }

    #[tool(
        name = "get_flow_example",
        description = "Fetch one compatible built-in example by ID, including its document, related help topics and any split source files.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn get_flow_example(
        &self,
        Parameters(args): Parameters<GetExampleArguments>,
    ) -> Result<Json<GetExampleOutput>, String> {
        examples::get(self, args).map(Json)
    }

    #[tool(
        name = "list_flows",
        description = "Find workspace flow entries by relative directory, path or flow name. Follow next_offset for metadata-only pages, including invalid flows.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn list_flows(
        &self,
        Parameters(args): Parameters<ListFlowsArguments>,
    ) -> Result<Json<ListFlowsOutput>, String> {
        discovery::list(self, args).map(Json)
    }

    #[tool(
        name = "read_flow",
        description = "Read a workspace entry's revision, validation, include uses and original step locations. Request include_source only with source_read_enabled. Select a fragment through its owning entry.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn read_flow(
        &self,
        Parameters(args): Parameters<ReadFlowArguments>,
    ) -> Result<Json<ReadFlowOutput>, String> {
        discovery::read(self, args).map(Json)
    }

    #[tool(
        name = "patch_flow",
        description = "Preview edits to one original source using read_flow revisions. Review affected uses, then repeat with apply=true and preview_revision. Never fall back to create_flow on failure.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub fn patch_flow(
        &self,
        Parameters(args): Parameters<PatchFlowArguments>,
    ) -> Result<Json<PatchFlowOutput>, String> {
        patch::run(self, args).map(Json)
    }

    #[tool(
        name = "validate_flow",
        description = "Validate one relative flow path, structured document or YAML draft. Inspect diagnostics on valid=false and revise the draft."
    )]
    pub fn validate_flow(
        &self,
        Parameters(args): Parameters<FlowSource>,
    ) -> Result<Json<ValidateFlowOutput>, String> {
        let (source, name) = self.source(args)?;
        let merged = self.workspace.loader.merge(&source, &name);
        let workspace_source = name != "<draft>" || merged.as_ref().is_ok_and(|m| m.has_includes());
        let mut result = self.validate_merged(&source, &merged);
        result.canonical_yaml = result
            .canonical_yaml
            .and_then(|yaml| self.canonical_preview(yaml, workspace_source));
        Ok(Json(result))
    }
    #[tool(
        name = "inspect_flow",
        description = "Compile and inspect a flow's ordered steps, nested loops, checks, exports and inputs without execution."
    )]
    pub fn inspect_flow(
        &self,
        Parameters(args): Parameters<FlowSource>,
    ) -> Result<Json<FlowSummary>, String> {
        let source = self.resolved(args)?;
        let doc = multi::parse_document(&source.yaml).map_err(|p| source_details(&source, &p))?;
        let summary = doc.summary();
        doc.compile(&self.options)
            .map_err(|p| source_details(&source, &p))?;
        Ok(Json(summary))
    }
    #[tool(
        name = "resolve_scope",
        description = "Find visible references at an expanded expression field or step insertion position, including SQL built-ins. Returns safe suggestions and diagnostics even for unresolved references.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn resolve_scope(
        &self,
        Parameters(args): Parameters<ResolveScopeArguments>,
    ) -> Result<Json<ResolveScopeOutput>, String> {
        analysis::resolve(self, args).map(Json)
    }

    #[tool(
        name = "explain_flow",
        description = "Trace compiled producers, consumers, guards, loops and possible writes without running. Optionally focus on a step_id. Use resolve_scope to repair invalid references.",
        annotations(read_only_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    pub fn explain_flow(
        &self,
        Parameters(args): Parameters<ExplainFlowArguments>,
    ) -> Result<Json<ExplainFlowOutput>, String> {
        analysis::explain(self, args).map(Json)
    }

    #[tool(
        name = "create_flow",
        description = "Compile a structured document, verify its canonical YAML, and save it under the host's workspace root."
    )]
    pub fn create_flow(
        &self,
        Parameters(args): Parameters<CreateFlowArguments>,
    ) -> Result<Json<CreateFlowOutput>, String> {
        let source = self.resolved(FlowSource {
            document: Some(args.document),
            ..Default::default()
        })?;
        let (summary, canonical_yaml) = multi::parse_document(&source.yaml)
            .and_then(|d| self.canonical(d))
            .map_err(|p| source_details(&source, &p))?;
        self.workspace
            .write(&args.path, &canonical_yaml, args.overwrite)?;
        Ok(Json(CreateFlowOutput {
            created: true,
            path: args.path,
            summary,
            canonical_yaml: self.canonical_preview(canonical_yaml, source.has_includes()),
        }))
    }
    #[tool(
        name = "run_flow",
        description = "Execute a compiled flow only when the host has enabled execution with a security policy. Supply declared inputs. Inspect outcome, step kinds, loop paths and field-specific diagnostics in the sanitized result."
    )]
    pub async fn run_flow(
        &self,
        Parameters(args): Parameters<RunFlowArguments>,
    ) -> Result<Json<RunFlowOutput>, String> {
        // Check the gate before path resolution, client initialization or database access.
        self.execution_policy()?;
        #[cfg(feature = "http-client")]
        let transport = self
            .client
            .as_ref()
            .expect("execution policy initialized the client")
            .clone();
        #[cfg(not(feature = "http-client"))]
        let transport = run::UnavailableHttp;
        self.run_with_transport(args, transport).await.map(Json)
    }
}

#[tool_handler]
impl ServerHandler for FlowMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "postman-flow-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(FLOW_PROTOCOL)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let guide = Resource::new(PROTOCOL_URI, "FLOW_PROTOCOL")
            .with_description("Agent guide to authoring, validating and running Postman flows")
            .with_mime_type(PROTOCOL_MIME)
            .with_size(FLOW_PROTOCOL.len() as u64);
        Ok(ListResourcesResult::with_all_items(vec![guide]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if request.uri != PROTOCOL_URI {
            return Err(ErrorData::resource_not_found("Unknown Flow resource", None));
        }
        let guide =
            ResourceContents::text(FLOW_PROTOCOL, PROTOCOL_URI).with_mime_type(PROTOCOL_MIME);
        Ok(ReadResourceResult::new(vec![guide]).into())
    }
}

#[cfg(test)]
mod tests;
