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
pub use run::{RunCleanup, RunFlowOutput, RunStep};
pub use transport::PolicyHttpTransport;
pub use types::*;

use rmcp::{
    handler::server::wrapper::{Json, Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DSL_REFERENCE: &str = concat!(
    include_str!("../../postman-flow/README.md"),
    "\n",
    include_str!("../../postman-flow/DSL_EXTENSIONS.md")
);

#[derive(Clone)]
pub struct FlowMcpServer {
    workspace: Arc<workspace::Workspace>,
    options: CompileOptions,
    policy: Option<Arc<HostSecurityPolicy>>,
    #[cfg(feature = "http-client")]
    client: Option<postman_request::LazyRequestClient>,
}
fn details(problem: &FlowProblem) -> String {
    serde_json::to_string(&problem.diagnostics()).expect("serializable flow diagnostics")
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
            .map(|_| postman_request::LazyRequestClient::stateless("postman-flow-mcp"));
        Ok(Self {
            #[cfg(feature = "http-client")]
            client,
            workspace,
            options,
            policy,
        })
    }

    fn source(&self, source: FlowSource) -> Result<String, String> {
        match (source.path, source.document, source.yaml) {
            (Some(path), None, None) => self.workspace.read(&path),
            (None, Some(doc), None) => {
                serde_json::to_string(&doc).map_err(|_| "invalid JSON document".into())
            }
            (None, None, Some(yaml)) => Ok(yaml),
            _ => Err("provide exactly one of path, document or yaml".into()),
        }
    }

    fn compile(
        &self,
        doc: Document,
        file: Option<&str>,
    ) -> Result<multi::CompiledFlow, FlowProblem> {
        doc.compile_with_resolver(
            &self.options,
            self.workspace.as_ref(),
            file,
            Default::default(),
        )
    }

    fn canonical(
        &self,
        doc: Document,
        file: Option<&str>,
    ) -> Result<(FlowSummary, String), FlowProblem> {
        let summary = doc.summary();
        let yaml = multi::write_document_yaml(&doc)?;
        self.compile(doc, file)?;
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
        self.compile(saved, file)?;
        Ok((summary, yaml))
    }
}

#[tool_router]
impl FlowMcpServer {
    #[tool(
        name = "get_dsl_schema",
        description = "Get the selected version and domain subset of the flow JSON Schema. Defaults to v2 and the host's enabled domains."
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
        name = "list_flow_examples",
        description = "List built-in examples that compile with this server's domains, catalog and step budget."
    )]
    pub fn list_flow_examples(&self) -> Result<Json<ExamplesOutput>, String> {
        examples::list(self).map(Json)
    }

    #[tool(
        name = "validate_flow",
        description = "Validate one relative flow path, structured document or YAML draft. Inspect diagnostics on valid=false and revise the draft."
    )]
    pub fn validate_flow(
        &self,
        Parameters(args): Parameters<FlowSource>,
    ) -> Result<Json<ValidateFlowOutput>, String> {
        let file = args.path.clone();
        let source = self.source(args)?;
        let (schema_version, doc) = multi::parse_versioned_document(&source);
        let result = match doc.and_then(|d| self.canonical(d, file.as_deref())) {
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
                diagnostics: problem.diagnostics(),
            },
        };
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
        let file = args.path.clone();
        let doc = multi::parse_document(&self.source(args)?)
            .map_err(|p| details(&p))?
            .assemble(self.workspace.as_ref(), file.as_deref(), Default::default())
            .map_err(|p| details(&p))?;
        let summary = doc.summary();
        doc.compile(&self.options).map_err(|p| details(&p))?;
        Ok(Json(summary))
    }
    #[tool(
        name = "create_flow",
        description = "Compile a structured document, verify its canonical YAML, and save it under the host's workspace root."
    )]
    pub fn create_flow(
        &self,
        Parameters(args): Parameters<CreateFlowArguments>,
    ) -> Result<Json<CreateFlowOutput>, String> {
        let source = self.source(FlowSource {
            document: Some(args.document),
            ..Default::default()
        })?;
        let (summary, canonical_yaml) = multi::parse_document(&source)
            .and_then(|d| self.canonical(d, Some(&args.path)))
            .map_err(|p| details(&p))?;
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
        description = "Execute a compiled flow only when the host has enabled execution with a security policy. Accepts declared inputs and returns sanitized results."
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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("postman-flow-mcp",env!("CARGO_PKG_VERSION")))
            .with_instructions("Use get_dsl_schema to draft a flow. Correct validate_flow diagnostics before create_flow. Execution requires a host policy.")
    }
}

#[cfg(test)]
mod tests;
