use super::{
    expr::{Condition, Expr, StepRef},
    outcome::IterationOutcome,
    *,
};
use common_flow::{
    FlowDefinition, FlowInputSpec, FlowOutputSpec, FlowValue, StepAction, StepDefinition,
};
use serde::{de::Error, Deserialize, Deserializer};
use serde_json::Value;
use std::sync::Arc;

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    #[serde(default)]
    pub nodes: BTreeMap<String, Position>,
}
#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

pub enum Document {
    #[cfg(feature = "http")]
    V1(http_flow::FlowDocument),
    V2(MultiDocument),
}

/// Parse a draft. Cross-step validation occurs when the caller selects domains and compiles.
pub fn parse_document(source: &str) -> Result<Document, FlowProblem> {
    #[cfg(feature = "http")]
    {
        #[derive(Deserialize)]
        struct Version {
            schema_version: u64,
        }
        // Let the legacy codec own its drafts, size limits and diagnostic locations.
        if source.len() > yaml::LIMIT
            || !yaml_serde::from_str::<Version>(source).is_ok_and(|v| v.schema_version == 2)
        {
            return http_flow::parse_flow_yaml(source)
                .map(Document::V1)
                .map_err(FlowProblem::LegacyDocument);
        }
    }
    let tree = yaml::read(source).map_err(FlowProblem::Document)?;
    if tree.get("schema_version").and_then(Value::as_u64) != Some(2) {
        return Err(FlowProblem::Document(
            "unsupported flow schema_version for the selected features".into(),
        ));
    }
    serde_path_to_error::deserialize(tree)
        .map(Document::V2)
        .map_err(|e| {
            let path=e.path().to_string();
            if path=="datasources" || path.starts_with("datasources.") {
                // Serde may quote an accidentally supplied DSN as an invalid enum value.
                FlowProblem::Document(format!("{path}: invalid datasource metadata (expected dialect, write_policy and sensitive)"))
            } else {
                FlowProblem::Document(format!("{path}: {}", e.inner()))
            }
        })
}

impl Document {
    pub fn compile(self, options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
        match self {
            #[cfg(feature = "http")]
            Self::V1(d) => {
                if !options.domains.http {
                    return Err(FlowProblem::Document("HTTP domain is disabled".into()));
                }
                let plan = http_flow::compile_flow(&d.flow, &d.apis, &Default::default())
                    .map_err(FlowProblem::LegacyCompile)?;
                let mut steps = BTreeMap::new();
                legacy_steps(&d.flow.steps, &mut steps);
                Ok(CompiledFlow {
                    plan: VersionedPlan::Legacy(plan),
                    steps,
                })
            }
            Self::V2(d) => d.compile(options),
        }
    }
}
#[cfg(feature = "http")]
fn legacy_steps(source: &[http_flow::HttpStepDefinition], steps: &mut BTreeMap<String, StepInfo>) {
    for step in source {
        let (kind, limit) = match &step.request {
            http_flow::HttpRequestSource::ForEach(l) => {
                legacy_steps(&l.steps, steps);
                (StepKind::ForEach, Some(l.max_iterations))
            }
            http_flow::HttpRequestSource::RepeatUntil(l) => {
                legacy_steps(&l.steps, steps);
                (StepKind::RepeatUntil, Some(l.max_iterations))
            }
            _ => (StepKind::Http, None),
        };
        steps.insert(
            step.id.clone(),
            StepInfo {
                name: step.name.clone(),
                kind,
                limit,
            },
        );
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiDocument {
    schema_version: u8,
    flow: Flow,
    #[cfg(feature = "http")]
    #[serde(default, deserialize_with = "catalog_section")]
    apis: Option<BTreeMap<String, http::Api>>,
    #[cfg(feature = "sql")]
    #[serde(default, deserialize_with = "catalog_section")]
    datasources: Option<BTreeMap<String, sql_flow::DatasourceProfileSpec>>,
    #[serde(default)]
    pub editor: Layout,
}
#[cfg(any(feature = "sql", feature = "http"))]
fn catalog_section<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<BTreeMap<String, T>>, D::Error> {
    BTreeMap::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Flow {
    name: String,
    #[serde(default)]
    inputs: Vec<Input>,
    steps: Vec<Step>,
    #[serde(default)]
    outputs: Vec<Output>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    #[serde(default, deserialize_with = "input_default")]
    default: Option<FlowValue>,
    #[serde(default)]
    sensitive: bool,
}
fn input_default<'de, D: Deserializer<'de>>(d: D) -> Result<Option<FlowValue>, D::Error> {
    input_value(Value::deserialize(d)?)
        .map(Some)
        .map_err(D::Error::custom)
}
/// Decode a v2 input default or session override. Ordinary JSON stays literal;
/// a singleton typed wrapper uses the kernel's lossless representation.
pub fn input_value(mut value: Value) -> Result<FlowValue, String> {
    if let Some(map) = value.as_object_mut().filter(|m| m.len() == 1) {
        if let Some(typed) = map.remove("typed") {
            return FlowValue::from_typed_json(typed);
        }
        if let Some(literal) = map.remove("literal") {
            return Ok(FlowValue::from_json(literal));
        }
    }
    Ok(FlowValue::from_json(value))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    name: String,
    value: Expr,
}
#[derive(Deserialize)]
struct Step {
    id: String,
    name: Option<String>,
    when: Option<Condition>,
    #[serde(flatten)]
    action: Action,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    #[cfg(feature = "http")]
    Http(Box<http::Http>),
    #[cfg(feature = "sql")]
    Sql(Box<sql::Query>),
    #[cfg(feature = "sql")]
    SqlTransaction(sql_flow::TransactionStepDefinition),
    IterationOutcome {},
    ForEach {
        items: Expr,
        #[serde(rename = "as")]
        item: String,
        index_as: Option<String>,
        max_iterations: usize,
        #[serde(default)]
        on_error: Policy,
        steps: Vec<Step>,
        #[serde(default)]
        exports: Vec<Collection>,
    },
    RepeatUntil {
        max_iterations: usize,
        interval_ms: u64,
        timeout_ms: u64,
        until: Condition,
        fail_when: Option<Condition>,
        steps: Vec<Step>,
        #[serde(default)]
        carry: Vec<Carry>,
    },
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum Policy {
    #[default]
    FailFast,
    Continue,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Collection {
    name: String,
    collect: StepRef,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Carry {
    name: String,
    initial: Expr,
    from: StepRef,
}

struct Compiler {
    #[cfg(any(feature = "http", feature = "sql"))]
    domains: DomainSet,
    #[cfg(feature = "http")]
    apis: BTreeMap<String, http::Api>,
    #[cfg(feature = "sql")]
    catalog: Arc<sql_flow::SqlCompileCatalog>,
    info: BTreeMap<String, StepInfo>,
}
impl MultiDocument {
    fn compile(self, _options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
        if self.schema_version != 2 {
            return Err(FlowProblem::Document("expected schema_version 2".into()));
        }
        #[cfg(feature = "sql")]
        let catalog = {
            if self.datasources.is_some() && !_options.domains.sql {
                return Err(FlowProblem::Document("SQL catalog is disabled".into()));
            }
            let catalog = Arc::new(sql_flow::SqlCompileCatalog {
                profiles: self.datasources.unwrap_or_default(),
            });
            if let Some(runtime) = &_options.catalog {
                sql::validate_catalog(&catalog, runtime).map_err(FlowProblem::Document)?;
            }
            catalog
        };
        #[cfg(feature = "http")]
        if self.apis.is_some() && !_options.domains.http {
            return Err(FlowProblem::Document("HTTP catalog is disabled".into()));
        }
        let mut compiler = Compiler {
            #[cfg(any(feature = "http", feature = "sql"))]
            domains: _options.domains,
            #[cfg(feature = "http")]
            apis: self.apis.unwrap_or_default(),
            #[cfg(feature = "sql")]
            catalog: catalog.clone(),
            info: BTreeMap::new(),
        };
        #[cfg(feature = "http")]
        http::validate_apis(&compiler.apis).map_err(FlowProblem::Document)?;
        let definition = FlowDefinition {
            name: self.flow.name,
            inputs: self
                .flow
                .inputs
                .into_iter()
                .map(|v| FlowInputSpec {
                    name: v.name,
                    default: v.default,
                    sensitive: v.sensitive,
                })
                .collect(),
            steps: compiler
                .steps(self.flow.steps)
                .map_err(FlowProblem::Document)?,
            outputs: self
                .flow
                .outputs
                .into_iter()
                .map(|v| FlowOutputSpec {
                    name: v.name,
                    value: v.value.0,
                })
                .collect(),
        };
        let plan =
            core::compile_flow(&definition, &Default::default()).map_err(FlowProblem::Compile)?;
        Ok(CompiledFlow {
            plan: VersionedPlan::Multi {
                plan,
                #[cfg(feature = "sql")]
                datasources: catalog,
            },
            steps: compiler.info,
        })
    }
}
impl Compiler {
    fn steps(&mut self, steps: Vec<Step>) -> Result<Vec<StepDefinition>, String> {
        steps.into_iter().map(|s| self.step(s)).collect()
    }
    fn step(&mut self, step: Step) -> Result<StepDefinition, String> {
        let id = step.id;
        let (kind, limit, action) = match step.action {
            #[cfg(feature = "http")]
            Action::Http(h) => {
                if !self.domains.http {
                    return Err(format!("{id}: HTTP domain is disabled"));
                }
                (
                    StepKind::Http,
                    None,
                    StepAction::Domain(
                        h.compile(&id, &self.apis)
                            .map_err(|e| format!("{id}: {e}"))?,
                    ),
                )
            }
            #[cfg(feature = "sql")]
            Action::Sql(s) => {
                if !self.domains.sql {
                    return Err(format!("{id}: SQL domain is disabled"));
                }
                (
                    StepKind::Sql,
                    None,
                    StepAction::Domain(Arc::new(sql_flow::SqlStep::new(
                        s.definition(),
                        self.catalog.clone(),
                    ))),
                )
            }
            #[cfg(feature = "sql")]
            Action::SqlTransaction(s) => {
                if !self.domains.sql {
                    return Err(format!("{id}: SQL domain is disabled"));
                }
                (
                    StepKind::SqlTransaction,
                    None,
                    StepAction::Domain(Arc::new(sql_flow::TransactionStep::new(
                        s,
                        self.catalog.clone(),
                    ))),
                )
            }
            Action::IterationOutcome {} => (
                StepKind::IterationOutcome,
                None,
                StepAction::Domain(Arc::new(IterationOutcome)),
            ),
            Action::ForEach {
                items,
                item,
                index_as,
                max_iterations,
                on_error,
                steps,
                exports,
            } => (
                StepKind::ForEach,
                Some(max_iterations),
                StepAction::ForEach(core::ForEachDefinition {
                    items: items.0,
                    item_name: item,
                    index_name: index_as,
                    max_iterations,
                    on_error: match on_error {
                        Policy::FailFast => core::LoopErrorPolicy::FailFast,
                        Policy::Continue => core::LoopErrorPolicy::Continue,
                    },
                    steps: self.steps(steps)?,
                    collect: exports
                        .into_iter()
                        .map(|v| core::LoopCollection {
                            name: v.name,
                            step_id: v.collect.step,
                            output: v.collect.name,
                        })
                        .collect(),
                }),
            ),
            Action::RepeatUntil {
                max_iterations,
                interval_ms,
                timeout_ms,
                until,
                fail_when,
                steps,
                carry,
            } => (
                StepKind::RepeatUntil,
                Some(max_iterations),
                StepAction::RepeatUntil(core::RepeatUntilDefinition {
                    max_iterations,
                    interval_ms,
                    timeout_ms,
                    until: until.into(),
                    fail_when: fail_when.map(Into::into),
                    steps: self.steps(steps)?,
                    carry: carry
                        .into_iter()
                        .map(|v| core::LoopCarry {
                            name: v.name,
                            initial: v.initial.0,
                            step_id: v.from.step,
                            output: v.from.name,
                        })
                        .collect(),
                }),
            ),
        };
        let name = step.name.unwrap_or_else(|| id.clone());
        self.info.insert(
            id.clone(),
            StepInfo {
                name: name.clone(),
                kind,
                limit,
            },
        );
        Ok(StepDefinition {
            id,
            name,
            when: step.when.map(Into::into),
            action,
        })
    }
}
