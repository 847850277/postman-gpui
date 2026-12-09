use super::*;

struct QualifiedDomain {
    inner: Arc<dyn core::DomainStep>,
    prefix: String,
}
impl core::DomainStep for QualifiedDomain {
    fn compile(
        &self,
        at: &core::DiagnosticLocation,
    ) -> Result<core::StepContract, Vec<core::Diagnostic>> {
        let mut contract = self.inner.compile(at)?;
        for value in contract.reads.values_mut() {
            value.namespace_outputs(&self.prefix);
        }
        Ok(contract)
    }
}
impl Compiler {
    pub(super) fn reference(&self, value: Expr) -> core::ValueReference {
        let mut value = value.into_ref();
        value.namespace_outputs(&self.prefix);
        value
    }
    pub(super) fn condition(&self, value: Condition) -> core::ConditionExpr {
        let mut value: core::ConditionExpr = value.into();
        value.namespace_outputs(&self.prefix);
        value
    }
    pub(super) fn domain(&self, inner: Arc<dyn core::DomainStep>) -> StepAction {
        StepAction::Domain(Arc::new(QualifiedDomain {
            inner,
            prefix: self.prefix.clone(),
        }))
    }
    pub(super) fn site(&self, at: &Location) -> Option<SourceLocation> {
        self.origin.as_ref().map(|origin| SourceLocation {
            field: at
                .field
                .strip_prefix(&self.base)
                .map_or_else(|| at.field.clone(), |tail| format!("flow{tail}")),
            ..origin.clone()
        })
    }
    pub(super) fn annotate(&self, problem: FlowProblem) -> FlowProblem {
        if self.origin.is_none() && self.sources.is_empty() {
            return problem;
        }
        FlowProblem::Modules(
            problem
                .diagnostics()
                .into_iter()
                .map(|mut d| {
                    if d.location.source.is_none() {
                        let source = self
                            .sources
                            .iter()
                            .filter(|(prefix, _)| {
                                d.location.field == **prefix
                                    || d.location
                                        .field
                                        .strip_prefix(prefix.as_str())
                                        .is_some_and(|t| t.starts_with(['.', '[']))
                            })
                            .max_by_key(|(prefix, _)| prefix.len());
                        d.location.source = match source {
                            Some((prefix, source)) => Some(SourceLocation {
                                field: format!(
                                    "{}{}",
                                    source.field,
                                    &d.location.field[prefix.len()..]
                                ),
                                ..source.clone()
                            }),
                            None => self.site(&d.location),
                        };
                        if let Some(source) = &d.location.source {
                            d.location.field = source.field.clone();
                        }
                    }
                    d
                })
                .collect(),
        )
    }
    pub(super) fn subflow(
        &mut self,
        doc: MultiDocument,
        mut bindings: BTreeMap<String, Expr>,
        resources: BTreeMap<String, String>,
        id: &str,
        at: &Location,
    ) -> Result<StepAction, FlowProblem> {
        let problem = |field: &str, code: &str| {
            at.child(field).error(
                code,
                "Subflow interface does not match the call",
                "Bind only declared inputs and resources; every export requires a type.",
            )
        };
        #[cfg(feature = "http")]
        if !self.domains.http && (doc.source.apis.is_some() || !doc.linked_apis.is_empty()) {
            let at = Location {
                source: doc.origin.as_deref().cloned(),
                ..Location::at("apis")
            };
            return Err(disabled("HTTP catalog", &at));
        }
        #[cfg(feature = "sql")]
        if !self.domains.sql && doc.source.datasources.is_some() {
            let at = Location {
                source: doc.origin.as_deref().cloned(),
                ..Location::at("datasources")
            };
            return Err(disabled("SQL catalog", &at));
        }
        let mut inputs = Vec::new();
        for input in &doc.source.flow.inputs {
            let value = match bindings.remove(&input.name) {
                Some(value) => self.reference(value),
                None => core::ValueReference::literal(
                    input
                        .default
                        .clone()
                        .ok_or_else(|| problem("bindings", "MissingArgument"))?,
                ),
            };
            inputs.push(core::TypedBinding {
                name: input.name.clone(),
                value,
                value_type: input
                    .value_type
                    .ok_or_else(|| problem("bindings", "ModuleTypeRequired"))?,
                sensitive: input.sensitive,
            });
        }
        if !bindings.is_empty() {
            return Err(problem("bindings", "UnknownArgument").into());
        }
        #[cfg(not(feature = "sql"))]
        if !resources.is_empty() {
            return Err(problem("resources", "DomainDisabled").into());
        }
        #[cfg(feature = "sql")]
        let (catalog, resources) = {
            let profiles = doc.source.datasources.as_ref().cloned().unwrap_or_default();
            if profiles.len() != resources.len()
                || resources.keys().any(|k| !profiles.contains_key(k))
            {
                return Err(problem("resources", "ModuleResources").into());
            }
            let mut mapped = BTreeMap::new();
            let mut declared = BTreeMap::new();
            for (name, mut spec) in profiles {
                let actual = self
                    .resources
                    .get(&resources[&name])
                    .ok_or_else(|| problem("resources", "ModuleResources"))?
                    .clone();
                if let Some(parent) = self.catalog.profiles.get(&actual) {
                    spec.sensitive |= parent.sensitive;
                }
                if declared.insert(actual.clone(), spec).is_some() {
                    return Err(problem("resources", "ModuleResourceAlias").into());
                }
                mapped.insert(name, actual);
            }
            let catalog = Arc::new(sql_flow::SqlCompileCatalog { profiles: declared });
            sql::validate_datasource_catalog(&catalog, &self.catalog)
                .map_err(|_| problem("resources", "ModuleResourcePolicy"))?;
            (catalog, mapped)
        };
        let mut child = Compiler {
            prefix: format!("{id}::"),
            origin: doc.origin.map(|v| *v),
            base: at.field.clone(),
            sources: BTreeMap::new(),
            reads: Default::default(),
            info: BTreeMap::new(),
            #[cfg(any(feature = "http", feature = "sql"))]
            domains: self.domains,
            #[cfg(feature = "http")]
            apis: doc
                .source
                .apis
                .unwrap_or_default()
                .into_iter()
                .chain(doc.linked_apis)
                .collect(),
            #[cfg(feature = "sql")]
            catalog,
            #[cfg(feature = "sql")]
            resources,
        };
        #[cfg(feature = "http")]
        http::validate_apis(&child.apis).map_err(|e| child.annotate(e))?;
        let flow = doc.source.flow;
        let steps = child.steps(flow.steps, &at.child("steps"))?;
        if let Some(origin) = &child.origin {
            child.sources.insert(
                at.child("module.finally").field,
                SourceLocation {
                    field: "flow.finally".into(),
                    ..origin.clone()
                },
            );
        }
        let finally = flow
            .finally
            .map(|c| child.cleanup(c, &at.child("module.finally")))
            .transpose()?;
        if let Some(origin) = &child.origin {
            child.sources.insert(
                at.child("module.finally").field,
                SourceLocation {
                    field: "flow.finally".into(),
                    ..origin.clone()
                },
            );
        }
        let mut output_types = BTreeMap::new();
        let outputs = flow
            .outputs
            .into_iter()
            .enumerate()
            .map(|(i, o)| {
                if let Some(origin) = &child.origin {
                    child.sources.insert(
                        at.child(&format!("outputs[{i}]")).field,
                        SourceLocation {
                            field: format!("flow.outputs[{i}]"),
                            ..origin.clone()
                        },
                    );
                }
                output_types.insert(o.name.clone(), o.value_type.expect("assembled interface"));
                FlowOutputSpec {
                    name: o.name,
                    value: child.reference(o.value),
                }
            })
            .collect();
        self.info.extend(child.info);
        self.sources.extend(child.sources);
        #[cfg(feature = "http")]
        self.reads.api_calls.extend(child.reads.api_calls);
        #[cfg(feature = "sql")]
        self.reads.named_params.extend(child.reads.named_params);
        Ok(StepAction::Subflow(core::SubflowDefinition {
            inputs,
            output_types,
            body: core::GroupDefinition { steps, outputs },
            finally,
        }))
    }
    #[cfg(feature = "sql")]
    pub(super) fn sql_query(
        &self,
        mut query: sql_flow::SqlStepDefinition,
        at: &Location,
    ) -> Result<sql_flow::SqlStepDefinition, FlowProblem> {
        query.datasource = self.resource(&query.datasource, at)?;
        if let Some(transaction) = &mut query.transaction {
            *transaction = format!("{}{transaction}", self.prefix);
        }
        Ok(query)
    }
    #[cfg(feature = "sql")]
    pub(super) fn sql_transaction(
        &self,
        mut query: sql_flow::TransactionStepDefinition,
        at: &Location,
    ) -> Result<sql_flow::TransactionStepDefinition, FlowProblem> {
        query.datasource = self.resource(&query.datasource, at)?;
        query.transaction = format!("{}{}", self.prefix, query.transaction);
        Ok(query)
    }
    #[cfg(feature = "sql")]
    fn resource(&self, name: &str, at: &Location) -> Result<String, FlowProblem> {
        if self.prefix.is_empty() {
            return Ok(name.into());
        }
        self.resources.get(name).cloned().ok_or_else(|| {
            at.child("datasource")
                .error(
                    "SqlDatasource",
                    "Datasource is not declared in this module",
                    "Declare and explicitly bind the resource.",
                )
                .into()
        })
    }
}
