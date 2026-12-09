use super::*;
mod modules;
use crate::multi::outcome::IterationOutcome;
use common_flow::{FlowDefinition, FlowInputSpec, FlowOutputSpec, StepAction, StepDefinition};
use std::sync::Arc;

impl Document {
    pub fn compile(self, options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
        match self {
            #[cfg(feature = "http")]
            Self::V1(d) => {
                if !options.domains.http {
                    return Err(disabled("HTTP domain", &Location::at("schema_version")));
                }
                let plan = http_flow::compile_flow(
                    &d.flow,
                    &d.apis,
                    &http_flow::CompileEnvironment {
                        max_steps: options.max_steps,
                    },
                )
                .map_err(FlowProblem::LegacyCompile)?;
                let mut steps = BTreeMap::new();
                legacy_steps(&d.flow.steps, &mut steps);
                Ok(CompiledFlow {
                    plan: VersionedPlan::Legacy(plan),
                    steps,
                })
            }
            Self::V2(d) => {
                let origin = d.origin.clone();
                d.compile(options).map_err(|p| match origin.as_deref() {
                    Some(origin) => super::modules::located(p, origin),
                    None => p,
                })
            }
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
                source: None,
            },
        );
    }
}

#[derive(Default)]
struct ReadLocations {
    #[cfg(feature = "http")]
    api_calls: std::collections::BTreeSet<String>,
    #[cfg(feature = "sql")]
    named_params: BTreeMap<String, Vec<String>>,
}
impl ReadLocations {
    fn translate(&self, errors: &mut [core::Diagnostic]) {
        for error in errors {
            let Some((base, read)) = error.location.field.rsplit_once(".reads.") else {
                continue;
            };
            let Some(id) = &error.location.step_id else {
                continue;
            };
            let Some(field) = self.field(id, read) else {
                continue;
            };
            error.location.field = format!("{base}.{field}");
        }
    }
    fn field(&self, _id: &str, _read: &str) -> Option<String> {
        #[cfg(feature = "sql")]
        {
            if let Some(i) = _read
                .strip_prefix("param_")
                .and_then(|n| n.parse::<usize>().ok())
            {
                return Some(match self.named_params.get(_id) {
                    Some(names) => names
                        .get(i)
                        .and_then(|s| safe_id(s))
                        .map(|key| format!("params.{key}"))
                        .unwrap_or_else(|| "params".into()),
                    None => format!("params[{i}]"),
                });
            }
            if let Some(i) = _read.strip_prefix("assert_") {
                return Some(format!("assertions[{i}].expected"));
            }
        }
        #[cfg(feature = "http")]
        {
            http::read_field(_read, self.api_calls.contains(_id))
        }
        #[cfg(not(feature = "http"))]
        {
            None
        }
    }
}

struct Compiler {
    prefix: String,
    #[cfg(feature = "sql")]
    transaction_scope: sql_flow::TransactionScope,
    origin: Option<SourceLocation>,
    base: String,
    sources: BTreeMap<String, SourceLocation>,
    #[cfg(feature = "sql")]
    resources: BTreeMap<String, String>,
    reads: ReadLocations,
    #[cfg(any(feature = "http", feature = "sql"))]
    domains: DomainSet,
    #[cfg(feature = "http")]
    apis: BTreeMap<String, http::Api>,
    #[cfg(feature = "sql")]
    catalog: Arc<sql_flow::SqlCompileCatalog>,
    info: BTreeMap<String, StepInfo>,
}
impl MultiDocument {
    fn compile(self, options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
        if !self.assembled && !self.source.imports.is_empty() {
            return Err(Location::at("imports")
                .error(
                    "ModuleResolverRequired",
                    "Imports require workspace assembly",
                    "Compile with the shared module resolver.",
                )
                .into());
        }
        let validation_options = CompileOptions {
            #[cfg(feature = "sql")]
            catalog: None,
            ..options.clone()
        };
        for definition in self.definitions {
            Document::V2(definition).compile(&validation_options)?;
        }
        let source = self.source;
        #[cfg(feature = "sql")]
        let catalog = {
            if source.datasources.is_some() && !options.domains.sql {
                return Err(disabled("SQL catalog", &Location::at("datasources")));
            }
            if source
                .datasources
                .as_ref()
                .is_some_and(|m| m.keys().any(|name| name.trim().is_empty()))
            {
                return Err(diagnostic("InvalidName", &Location::at("datasources")).into());
            }
            let catalog = Arc::new(sql_flow::SqlCompileCatalog {
                profiles: source.datasources.unwrap_or_default(),
            });
            if let Some(runtime) = &options.catalog {
                sql::validate_datasource_catalog(&catalog, runtime)?;
            }
            catalog
        };
        #[cfg(feature = "http")]
        if (source.apis.is_some() || !self.linked_apis.is_empty()) && !options.domains.http {
            return Err(disabled("HTTP catalog", &Location::at("apis")));
        }
        let mut compiler = Compiler {
            prefix: String::new(),
            #[cfg(feature = "sql")]
            transaction_scope: Default::default(),
            origin: self.origin.map(|v| *v),
            base: "flow".into(),
            sources: BTreeMap::new(),
            #[cfg(feature = "sql")]
            resources: catalog
                .profiles
                .keys()
                .map(|n| (n.clone(), n.clone()))
                .collect(),
            reads: Default::default(),
            #[cfg(any(feature = "http", feature = "sql"))]
            domains: options.domains,
            #[cfg(feature = "http")]
            apis: source
                .apis
                .unwrap_or_default()
                .into_iter()
                .chain(self.linked_apis)
                .collect(),
            #[cfg(feature = "sql")]
            catalog: catalog.clone(),
            info: BTreeMap::new(),
        };
        #[cfg(feature = "http")]
        http::validate_apis(&compiler.apis)?;
        let definition = FlowDefinition {
            finally: source
                .flow
                .finally
                .map(|c| compiler.cleanup(c, &Location::at("flow.finally")))
                .transpose()?,
            name: source.flow.name,
            inputs: source
                .flow
                .inputs
                .into_iter()
                .map(|v| FlowInputSpec {
                    name: v.name,
                    default: v.default,
                    sensitive: v.sensitive,
                })
                .collect(),
            steps: compiler.steps(source.flow.steps, &Location::at("flow.steps"))?,
            outputs: source
                .flow
                .outputs
                .into_iter()
                .map(|v| FlowOutputSpec {
                    name: v.name,
                    value: compiler.reference(v.value),
                })
                .collect(),
        };
        let plan = core::compile_flow(
            &definition,
            &core::CompileEnvironment {
                max_steps: options.max_steps,
            },
        )
        .map_err(|mut errors| {
            compiler.reads.translate(&mut errors);
            compiler.annotate(FlowProblem::Compile(errors))
        })?;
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
    fn cleanup(
        &mut self,
        cleanup: Cleanup<Step>,
        at: &Location,
    ) -> Result<core::CleanupDefinition, FlowProblem> {
        Ok(core::CleanupDefinition {
            steps: self.steps(cleanup.steps, &at.child("steps"))?,
            timeout_ms: cleanup.timeout_ms,
            max_steps: cleanup.max_steps,
        })
    }
    fn steps(
        &mut self,
        steps: Vec<Step>,
        at: &Location,
    ) -> Result<Vec<StepDefinition>, FlowProblem> {
        steps
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let mut loc = at.child(&format!("[{i}]"));
                loc.step_id = Some(format!("{}{}", self.prefix, s.id));
                self.step(s, &loc).map_err(|e| self.annotate(e))
            })
            .collect()
    }
    fn step(&mut self, step: Step, at: &Location) -> Result<StepDefinition, FlowProblem> {
        let id = format!("{}{}", self.prefix, step.id);
        if !self.prefix.is_empty() && safe_id(&step.id).is_none() {
            return Err(diagnostic("InvalidName", &at.child("id")).into());
        }
        let source = self.site(at);
        if let Some(source) = &source {
            self.sources.insert(at.field.clone(), source.clone());
        }
        let (kind, limit, action) = match step.action {
            Action::Subflow {
                module: _,
                bindings,
                resources,
                resolved,
            } => {
                let doc = resolved.ok_or_else(|| {
                    at.child("module").error(
                        "ModuleResolverRequired",
                        "Subflow requires workspace assembly",
                        "Compile with the shared module resolver.",
                    )
                })?;
                (
                    StepKind::Subflow,
                    None,
                    self.subflow(*doc, bindings, resources, &id, at)?,
                )
            }
            Action::Assert { condition } => (
                StepKind::Assert,
                None,
                StepAction::Assert(self.condition(condition)),
            ),
            Action::Group { steps, exports } => (
                StepKind::Group,
                None,
                StepAction::Group(core::GroupDefinition {
                    steps: self.steps(steps, &at.child("steps"))?,
                    outputs: exports
                        .into_iter()
                        .map(|v| FlowOutputSpec {
                            name: v.name,
                            value: self.reference(v.value),
                        })
                        .collect(),
                }),
            ),
            #[cfg(feature = "http")]
            Action::Http(h) => {
                if h.is_call() {
                    self.reads.api_calls.insert(id.clone());
                }
                if !self.domains.http {
                    return Err(disabled("HTTP domain", &at.child("kind")));
                }
                (
                    StepKind::Http,
                    None,
                    self.domain(h.compile(&id, &self.apis, at)?),
                )
            }
            #[cfg(feature = "sql")]
            Action::Sql(s) => {
                if let Some(names) = s.parameter_names() {
                    self.reads.named_params.insert(id.clone(), names);
                }
                if !self.domains.sql {
                    return Err(disabled("SQL domain", &at.child("kind")));
                }
                (
                    StepKind::Sql,
                    None,
                    self.domain(Arc::new(
                        sql_flow::SqlStep::new(
                            self.sql_query(s.definition(), at)?,
                            self.catalog.clone(),
                        )
                        .in_scope(self.transaction_scope.clone()),
                    )),
                )
            }
            #[cfg(feature = "sql")]
            Action::SqlTransaction(s) => {
                if !self.domains.sql {
                    return Err(disabled("SQL domain", &at.child("kind")));
                }
                (
                    StepKind::SqlTransaction,
                    None,
                    self.domain(Arc::new(
                        sql_flow::TransactionStep::new(
                            self.sql_transaction(s, at)?,
                            self.catalog.clone(),
                        )
                        .in_scope(self.transaction_scope.clone()),
                    )),
                )
            }
            Action::IterationOutcome {} => (
                StepKind::IterationOutcome,
                None,
                self.domain(Arc::new(IterationOutcome)),
            ),
            Action::ForEach {
                fields:
                    ForEach {
                        items,
                        item,
                        index_as,
                        max_iterations,
                        on_error,
                        exports,
                    },
                steps,
            } => (
                StepKind::ForEach,
                Some(max_iterations),
                StepAction::ForEach(core::ForEachDefinition {
                    items: self.reference(items),
                    item_name: item,
                    index_name: index_as,
                    max_iterations,
                    on_error: match on_error {
                        Policy::FailFast => core::LoopErrorPolicy::FailFast,
                        Policy::Continue => core::LoopErrorPolicy::Continue,
                    },
                    steps: self.steps(steps, &at.child("steps"))?,
                    collect: exports
                        .into_iter()
                        .map(|v| core::LoopCollection {
                            name: v.name,
                            step_id: format!("{}{}", self.prefix, v.collect.step),
                            output: v.collect.name,
                        })
                        .collect(),
                }),
            ),
            Action::RepeatUntil { fields, steps } => {
                let RepeatUntil {
                    max_iterations,
                    interval_ms,
                    timeout_ms,
                    until,
                    fail_when,
                    carry,
                } = *fields;
                (
                    StepKind::RepeatUntil,
                    Some(max_iterations),
                    StepAction::RepeatUntil(core::RepeatUntilDefinition {
                        max_iterations,
                        interval_ms,
                        timeout_ms,
                        until: self.condition(until),
                        fail_when: fail_when.map(|c| self.condition(c)),
                        steps: self.steps(steps, &at.child("steps"))?,
                        carry: carry
                            .into_iter()
                            .map(|v| core::LoopCarry {
                                name: v.name,
                                initial: self.reference(v.initial),
                                step_id: format!("{}{}", self.prefix, v.from.step),
                                output: v.from.name,
                            })
                            .collect(),
                    }),
                )
            }
        };
        let name = step.name.unwrap_or_else(|| id.clone());
        self.info.insert(
            id.clone(),
            StepInfo {
                name: name.clone(),
                kind,
                limit,
                source,
            },
        );
        Ok(StepDefinition {
            finally: step
                .finally
                .map(|c| self.cleanup(c, &at.child("finally")))
                .transpose()?,
            id,
            name,
            when: step.when.map(|c| self.condition(c)),
            precondition: step.precondition.map(|p| core::Precondition {
                condition: self.condition(p.condition),
                reason: p.reason,
            }),
            known_issue: step.known_issue,
            action,
        })
    }
}
