//! MCP interface to the postman-g Flow compiler and runner.
mod cli;
mod policy;
mod run;
mod transport;
mod types;

use std::{collections::BTreeMap, path::Path, sync::Arc};

pub use cli::{init_cli_tracing, run_cli};
pub use policy::{parse_domains, FlowMcpConfig, HostSecurityPolicy};
use postman_flow::{
    files::{classify_file, FileKind, FileLoader},
    multi::{self, CompileOptions, CompiledFlow, DomainSet, FlowDiagnostic, FlowProblem},
};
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

const PROTOCOL_URI: &str = "flow://protocol";
const WORKFLOW: &str = r#"Use schema {} for the active v2 JSON Schema, or schema {"schema_version":1} for legacy HTTP. Edit files with your own editor. Keep includes intact.

Use check {"path":"account.flow.yml"} after edits. This compiles without executing or writing files. If valid=false, fix diagnostics at location.file and location.field using code and hint, then check again.
A minimal v2 draft to check is {"document":{"schema_version":2,"flow":{"name":"demo","steps":[{"id":"state","kind":"iteration_outcome"}]}}}.

Use run only when requested and enabled. For example, run {"path":"account.flow.yml","inputs":{"customer":"Ada"}}. Pass only declared inputs. Keep credentials in sensitive runtime inputs. Inspect outcome, steps, outputs and diagnostics before reporting success or retrying.

Both check and run take exactly one source. Use path relative to --root (.http.yml, .http.yaml, .flow.yml or .flow.yaml), yaml for full YAML text, or document for a complete JSON object."#;

#[derive(Clone)]
pub struct FlowMcpServer {
    loader: Arc<FileLoader>,
    options: CompileOptions,
    policy: Option<Arc<HostSecurityPolicy>>,
    #[cfg(feature = "http-client")]
    client: Option<postman_request::RequestClient>,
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
        if config.max_steps == 0 {
            return Err("max_steps must be greater than zero".into());
        }
        let loader = Arc::new(FileLoader::new(&config.root)?);
        let (host, catalog) = HostSecurityPolicy::for_server(&config)?;
        let options = CompileOptions {
            domains: config.domains.intersection(host.domains),
            max_steps: Some(config.max_steps.min(host.budgets.max_steps)),
            catalog,
        };
        let policy = config.enable_run.then(|| Arc::new(host));
        #[cfg(feature = "http-client")]
        let client = policy
            .as_ref()
            .map(|_| postman_request::RequestClient::try_new_stateless("postman-flow-mcp"))
            .transpose()
            .map_err(|_| "cannot initialize HTTP client")?;
        Ok(Self {
            #[cfg(feature = "http-client")]
            client,
            loader,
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
            None => "run is disabled. Stop after check.".to_owned(),
            Some(policy) => {
                let budgets = &policy.budgets;
                let mut status =
                    format!("run is enabled. Run timeout {} ms.", budgets.run_timeout_ms);
                if self.options.domains.http {
                    let targets = match policy.http_allowlist.as_deref() {
                        _ if !cfg!(feature = "http-client") => None,
                        Some([]) => None,
                        Some(_) => Some("allowlisted targets"),
                        None => Some("HTTP and HTTPS URLs"),
                    };
                    if let Some(targets) = targets {
                        status.push_str(&format!(
                            " Requests to {targets} time out after at most {} ms.",
                            budgets.max_request_timeout_ms
                        ));
                    } else {
                        status.push_str(" HTTP execution is unavailable.");
                    }
                }
                if self.options.domains.sql {
                    if policy.sql.catalog().profiles.is_empty() {
                        status.push_str(" SQL execution requires host datasource connections via --datasources or --policy.");
                    } else {
                        status.push_str(" SQL can run with configured datasources.");
                    }
                }
                status
            }
        };
        format!(
            "postman-g Flow tools ({PROTOCOL_URI}). Active domains: {domains}. \
             At most {max_steps} step definitions including nested steps. {execution}\n\n{WORKFLOW}"
        )
    }

    fn source(&self, source: FlowSource) -> Result<(String, String), String> {
        match (source.path, source.document, source.yaml) {
            (Some(path), None, None) => {
                if classify_file(Path::new(&path)) != Some(FileKind::Flow) {
                    return Err(
                        "path must end in .http.yml, .http.yaml, .flow.yml or .flow.yaml".into(),
                    );
                }
                self.loader.read(&path).map(|yaml| (yaml, path))
            }
            (None, Some(doc), None) => serde_json::to_string(&doc)
                .map(|yaml| (yaml, "<draft>".into()))
                .map_err(|_| "invalid JSON document".into()),
            (None, None, Some(yaml)) => Ok((yaml, "<draft>".into())),
            _ => Err("provide exactly one of path, document or yaml".into()),
        }
    }

    fn compile(
        &self,
        source: &str,
        name: &str,
        options: &CompileOptions,
    ) -> Result<CompiledFlow, Vec<FlowDiagnostic>> {
        let merged = self
            .loader
            .merge(source, name)
            .map_err(|p| p.diagnostics())?;
        multi::compile_flow(&merged.yaml, options).map_err(|p| merged.diagnostics(&p))
    }
}

#[tool_router]
impl FlowMcpServer {
    #[tool(
        name = "schema",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Get the Flow JSON Schema and authoring rules. Use {} for v2 with all active domains, schema_version=1 for legacy HTTP, or domains to select a subset."
    )]
    pub fn schema(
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
        let mut rules = vec![
            "Use declared inputs, loop bindings and exports of earlier visible steps.".into(),
            "Bound for_each and repeat_until. Use collect exports and carry to share results across loop boundaries.".into(),
            "Use check after edits. Fix diagnostics before requesting a run.".into(),
        ];
        if domains.http {
            rules.push("Use inline HTTP requests or named API bindings. Supply credentials as sensitive runtime inputs.".into());
        }
        if domains.sql {
            rules.push("Declare credential-free datasources. Bind SQL parameters using :name and a params map for postgres. Use only writes and tables permitted by the host.".into());
        }
        Ok(Json(DslSchemaOutput {
            schema_version: version,
            domains: policy::names(domains),
            schema,
            rules,
        }))
    }

    #[tool(
        name = "check",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Compile a flow with postman-g check without executing steps or writing files. Give exactly one of path, yaml or document. Check valid and use diagnostics to fix source fields."
    )]
    pub fn check(
        &self,
        Parameters(args): Parameters<FlowSource>,
    ) -> Result<Json<CheckOutput>, String> {
        let (source, name) = self.source(args)?;
        let result = match self.compile(&source, &name, &self.options) {
            Ok(plan) => CheckOutput {
                valid: true,
                summary: Some(CheckSummary {
                    schema_version: plan.schema_version(),
                    name: plan.name().to_owned(),
                    step_count: plan.step_count(),
                }),
                diagnostics: vec![],
            },
            Err(diagnostics) => CheckOutput {
                valid: false,
                summary: None,
                diagnostics,
            },
        };
        Ok(Json(result))
    }

    #[tool(
        name = "run",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        ),
        description = "Execute a requested flow with postman-g run. Supply exactly one of path, yaml or document and optional declared inputs. HTTP runs by default. SQL requires host connections. Inspect outcome, steps, outputs and diagnostics. May send HTTP requests or write to databases when host policy allows."
    )]
    pub async fn run(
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
