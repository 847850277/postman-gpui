use super::*;
use crate::multi::outcome::IterationOutcome;
use common_flow::{
    authoring::AuthoringInfo, FlowDefinition, FlowInputSpec, FlowOutputSpec, StepAction,
    StepDefinition,
};
use std::sync::Arc;

impl Document {
    pub fn compile(self, options: &CompileOptions) -> Result<CompiledFlow, FlowProblem> {
        self.compile_with_info(options, None)
    }

    /// Capture the compiler's visible names and domain contracts without
    /// changing the normal compile result or exposing a partial plan.
    pub fn compile_with_info(
        self,
        options: &CompileOptions,
        mut info: Option<&mut AuthoringInfo>,
    ) -> Result<CompiledFlow, FlowProblem> {
        if let Some(info) = &mut info {
            info.clear();
        }
        match self {
            #[cfg(feature = "http")]
            Self::V1(d) => {
                if !options.domains.http {
                    return Err(disabled("HTTP domain", &Location::at("schema_version")));
                }
                let plan = http_flow::compile_with_info(
                    &d.flow,
                    &d.apis,
                    &http_flow::CompileEnvironment {
                        max_steps: options.max_steps,
                    },
                    info,
                )
                .map_err(FlowProblem::LegacyCompile)?;
                let mut steps = BTreeMap::new();
                legacy_steps(&d.flow.steps, "flow.steps", &mut steps);
                Ok(CompiledFlow {
                    plan: VersionedPlan::Legacy(plan),
                    steps,
                })
            }
            Self::V2(d) => d.compile(options, info),
        }
    }
}
#[cfg(feature = "http")]
fn legacy_steps(
    source: &[http_flow::HttpStepDefinition],
    base: &str,
    steps: &mut BTreeMap<String, StepInfo>,
) {
    for (index, step) in source.iter().enumerate() {
        let field = format!("{base}[{index}]");
        let (kind, limit) = match &step.request {
            http_flow::HttpRequestSource::ForEach(l) => {
                legacy_steps(&l.steps, &format!("{field}.steps"), steps);
                (StepKind::ForEach, Some(l.max_iterations))
            }
            http_flow::HttpRequestSource::RepeatUntil(l) => {
                legacy_steps(&l.steps, &format!("{field}.steps"), steps);
                (StepKind::RepeatUntil, Some(l.max_iterations))
            }
            _ => (StepKind::Http, None),
        };
        steps.insert(
            step.id.clone(),
            StepInfo {
                field,
                name: step.name.clone(),
                kind,
                limit,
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
            // Diagnostics have a narrower disclosure policy than source lookups.
            let field = match field.strip_prefix("params.") {
                Some(name) if safe_id(name).is_none() => "params",
                _ => &field,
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
    fn compile(
        self,
        options: &CompileOptions,
        info: Option<&mut AuthoringInfo>,
    ) -> Result<CompiledFlow, FlowProblem> {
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
            let mut catalog = sql_flow::SqlCompileCatalog {
                profiles: source.datasources.unwrap_or_default(),
            };
            if let Some(runtime) = &options.catalog {
                sql::apply_datasource_catalog(&mut catalog, runtime)?;
            }
            Arc::new(catalog)
        };
        #[cfg(feature = "http")]
        if source.apis.is_some() && !options.domains.http {
            return Err(disabled("HTTP catalog", &Location::at("apis")));
        }
        let mut compiler = Compiler {
            reads: Default::default(),
            #[cfg(any(feature = "http", feature = "sql"))]
            domains: options.domains,
            #[cfg(feature = "http")]
            apis: source.apis.unwrap_or_default(),
            #[cfg(feature = "sql")]
            catalog: catalog.clone(),
            info: BTreeMap::new(),
        };
        #[cfg(feature = "http")]
        let api_problem = match http::validate_apis(
            &compiler.apis,
            info.as_ref().and_then(|i| i.diagnostic_limit),
        ) {
            Ok(()) => None,
            Err(FlowProblem::Document(d))
                if info.is_some()
                    && matches!(d.code.as_str(), "UnknownInput" | "UnavailableOutput") =>
            {
                Some(FlowProblem::Document(d))
            }
            Err(problem) => return Err(problem),
        };
        let definition = FlowDefinition {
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
                    value: v.value.into_ref(),
                })
                .collect(),
        };
        let env = core::CompileEnvironment {
            max_steps: options.max_steps,
        };
        let result = match info {
            None => core::compile_flow(&definition, &env),
            Some(info) => {
                let result = core::compile_for_authoring(&definition, &env, false, info);
                for (id, step) in &mut info.steps {
                    step.reads = step
                        .reads
                        .iter()
                        .filter_map(|key| compiler.reads.field(id, key))
                        .collect();
                }
                result
            }
        };
        // An invalid API never produces a runnable plan. Capture independent
        // declarations first, even if no step calls the broken entry.
        #[cfg(feature = "http")]
        if let Some(problem) = api_problem {
            if result
                .as_ref()
                .err()
                .is_none_or(|errors| errors.iter().all(|e| e.code.allows_scope_recovery()))
            {
                return Err(problem);
            }
        }
        let plan = result.map_err(|mut errors| {
            compiler.reads.translate(&mut errors);
            FlowProblem::Compile(errors)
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
                loc.step_id = safe_id(&s.id);
                self.step(s, &loc)
            })
            .collect()
    }
    fn step(&mut self, step: Step, at: &Location) -> Result<StepDefinition, FlowProblem> {
        let id = step.id;
        let (kind, limit, action) = match step.action {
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
                    StepAction::Domain(h.compile(&id, &self.apis, at)?),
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
                    StepAction::Domain(Arc::new(sql_flow::SqlStep::new(
                        s.definition(),
                        self.catalog.clone(),
                    ))),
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
                    items: items.into_ref(),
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
                            step_id: v.collect.step,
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
                        until: until.into(),
                        fail_when: fail_when.map(Into::into),
                        steps: self.steps(steps, &at.child("steps"))?,
                        carry: carry
                            .into_iter()
                            .map(|v| core::LoopCarry {
                                name: v.name,
                                initial: v.initial.into_ref(),
                                step_id: v.from.step,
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
                field: at.field.clone(),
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
