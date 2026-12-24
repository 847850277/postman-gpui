//! Stdio MCP authoring tools and host-controlled execution of compiled flows.
mod examples;
mod policy;
mod run;
mod transport;
mod types;
mod workspace;

use std::{collections::BTreeMap, path::Path, sync::Arc};

pub use policy::{parse_domains, FlowMcpConfig, HostSecurityPolicy};
use postman_flow::multi::{self, CompileOptions, Document, DomainSet, FlowDiagnostic, FlowProblem};
pub use postman_flow::multi::{FlowSummary, InputSummary, StepSummary};
pub use run::{RunFlowOutput, RunStep};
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
const PROTOCOL_URI: &str = "flow://protocol";
const WORKFLOW: &str = r#"For existing flows, call validate_flow with {"path":"account.flow.yml"} relative to --root. Use inspect_flow if you only need a summary. Both accept exactly one of path, yaml or document (complete JSON).

For new flows, call get_dsl_schema with {} for v2 or {"schema_version":1} for legacy HTTP. Use list_flow_examples for working documents and get_dsl_reference for syntax as needed.

Call validate_flow after edits. If valid=false, use each diagnostic's location, code and hint to fix the source and validate again. Success already includes summary and canonical_yaml.

To save a new file, pass path and document to create_flow. This flattens includes. To preserve a split flow, edit the source files and validate the entry path.

Only run when enabled and requested. Give run_flow one source and optional declared inputs, e.g. {"path":"account.flow.yml","inputs":{"customer":"Ada"}}. Keep secrets in sensitive inputs. Check outcome, steps and diagnostics before reporting success or retrying."#;

#[derive(Clone)]
pub struct FlowMcpServer {
    workspace: Arc<workspace::Workspace>,
    options: CompileOptions,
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
        let workspace = Arc::new(workspace::Workspace::new(&config.root)?);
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
            if let Some(catalog) = &options.catalog {
                multi::validate_datasource_catalog(catalog, &runtime).map_err(|p| details(&p))?;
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
        Ok(Self {
            #[cfg(feature = "http-client")]
            client,
            workspace,
            options,
            policy,
        })
    }

    fn active_domains(&self) -> String {
        let domains = policy::names(self.options.domains);
        if domains.is_empty() {
            "none".into()
        } else {
            domains.join(", ")
        }
    }

    fn instructions(&self) -> String {
        let domains = self.active_domains();
        let max_steps = self.options.max_steps.expect("configured step limit");
        let execution = match &self.policy {
            None => "run_flow is disabled. Stop after authoring or validation.".to_owned(),
            Some(policy) => {
                let budgets = &policy.budgets;
                let mut status = format!(
                    "run_flow is enabled under host policy. Run timeout {} ms.",
                    budgets.run_timeout_ms
                );
                if self.options.domains.http {
                    if cfg!(feature = "http-client") && !policy.http_allowlist.is_empty() {
                        status.push_str(&format!(
                            " HTTP requests are limited to allowed targets and {} ms each.",
                            budgets.max_request_timeout_ms
                        ));
                    } else {
                        status.push_str(" HTTP execution is unavailable.");
                    }
                }
                status
            }
        };
        format!(
            "Postman Flow ({PROTOCOL_URI}). Active domains: {domains}. \
             At most {max_steps} step definitions including nested steps. {execution}\n\n{WORKFLOW}"
        )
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
        name = "get_dsl_schema",
        description = "Start a new flow with {} for the v2 JSON Schema and active domains. Set schema_version to 1 for legacy HTTP or restrict domains to an enabled subset."
    )]
    pub fn get_dsl_schema(
        &self,
        Parameters(args): Parameters<SchemaArguments>,
    ) -> Result<Json<DslSchemaOutput>, String> {
        let version = args.schema_version.unwrap_or(2);
        let enabled = self.options.domains;
        let domains = match args.domains {
            Some(names) => parse_domains(names.iter().map(String::as_str))?,
            None if version == 1 => DomainSet::HTTP,
            None => enabled,
        };
        if !enabled.contains(domains) {
            return Err("requested domain is disabled on this server".into());
        }
        let schema = match version {
            1 if domains == DomainSet::HTTP => {
                serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON)
                    .expect("embedded v1 schema")
            }
            1 => return Err("schema_version 1 requires the HTTP domain alone".into()),
            2 => multi::multi_flow_schema_json(domains),
            _ => return Err("unsupported schema_version (expected 1 or 2)".into()),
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
        description = "Look up DSL syntax and semantics in the full v2 and legacy HTTP v1 reference. Includes the host's active domains."
    )]
    pub fn get_dsl_reference(&self) -> String {
        format!(
            "Active domains: {}\n\n{DSL_REFERENCE}",
            self.active_domains()
        )
    }
    #[tool(
        name = "list_flow_examples",
        description = "Get complete example documents that compile on this host. Adapt one and pass it to validate_flow as document."
    )]
    pub fn list_flow_examples(&self) -> Result<Json<ExamplesOutput>, String> {
        examples::list(self).map(Json)
    }

    #[tool(
        name = "validate_flow",
        description = "Check exactly one of path, yaml or document without execution. On valid=false fix diagnostics and revalidate. Success includes summary and flattened canonical_yaml."
    )]
    pub fn validate_flow(
        &self,
        Parameters(args): Parameters<FlowSource>,
    ) -> Result<Json<ValidateFlowOutput>, String> {
        let (source, name) = self.source(args)?;
        let (schema_version, result) = match self.workspace.loader.merge(&source, &name) {
            Ok(merged) => {
                let (version, doc) = multi::parse_versioned_document(&merged.yaml);
                (
                    version,
                    doc.and_then(|d| self.canonical(d))
                        .map_err(|p| merged.diagnostics(&p)),
                )
            }
            Err(problem) => (
                multi::parse_versioned_document(&source).0,
                Err(problem.diagnostics()),
            ),
        };
        let result = match result {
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
        };
        Ok(Json(result))
    }
    #[tool(
        name = "inspect_flow",
        description = "Get only the compiled summary of steps, loops, checks, exports and inputs without running. Supply exactly one of path, yaml or document."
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
        name = "create_flow",
        description = "Save a complete JSON document at a relative path as validated YAML. Includes are flattened. Set overwrite=true only for an intended replacement."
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
            canonical_yaml,
        }))
    }
    #[tool(
        name = "run_flow",
        description = "Run only when requested and enabled by host policy. Supply exactly one of path, yaml or document plus optional declared inputs. Check outcome, steps and diagnostics."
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
        .with_instructions(self.instructions())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let guide = Resource::new(PROTOCOL_URI, "Postman Flow quick start")
            .with_description("How to use the flow tools with this host's current limits")
            .with_mime_type("text/plain");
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
            ResourceContents::text(self.instructions(), PROTOCOL_URI).with_mime_type("text/plain");
        Ok(ReadResourceResult::new(vec![guide]).into())
    }
}

#[cfg(test)]
mod tests;
