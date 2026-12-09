use super::*;
use crate::multi::workspace::validate_path;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Apis,
    Subflow,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    kind: Kind,
    path: String,
}

#[cfg(feature = "http")]
type CatalogEntries = (BTreeMap<String, Import>, BTreeMap<String, http::Api>);

fn error(code: &str, at: &Location) -> FlowProblem {
    at.error(
        code,
        "Module contract could not be satisfied",
        "Check imports, typed interfaces, workspace paths and assembly budgets.",
    )
    .into()
}
pub(super) fn located(problem: FlowProblem, origin: &SourceLocation) -> FlowProblem {
    FlowProblem::Modules(
        problem
            .diagnostics()
            .into_iter()
            .map(|mut d| {
                if d.location.source.is_none() {
                    d.location.source = Some(SourceLocation {
                        field: d.location.field.clone(),
                        ..origin.clone()
                    });
                }
                d
            })
            .collect(),
    )
}
fn safe_file(file: &str) -> String {
    if validate_path(file).is_ok()
        && file
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
    {
        file.into()
    } else {
        "<document>".into()
    }
}

impl Document {
    pub fn requires_modules(&self) -> bool {
        match self {
            #[cfg(feature = "http")]
            Self::V1(_) => false,
            Self::V2(doc) => {
                fn calls(steps: &[Step]) -> bool {
                    steps.iter().any(|s| {
                        s.finally.as_ref().is_some_and(|c| calls(&c.steps))
                            || match &s.action {
                                Action::Subflow { .. } => true,
                                Action::Group { steps, .. }
                                | Action::ForEach { steps, .. }
                                | Action::RepeatUntil { steps, .. } => calls(steps),
                                _ => false,
                            }
                    })
                }
                !doc.source.imports.is_empty()
                    || calls(&doc.source.flow.steps)
                    || doc
                        .source
                        .flow
                        .finally
                        .as_ref()
                        .is_some_and(|c| calls(&c.steps))
            }
        }
    }
    /// Resolve the complete dependency graph before pure compilation. `file` is
    /// an optional workspace-relative identity for an in-memory entry document.
    pub fn assemble(
        self,
        resolver: &dyn ModuleResolver,
        file: Option<&str>,
        limits: ModuleLimits,
    ) -> Result<Self, FlowProblem> {
        if !self.requires_modules() {
            return Ok(self);
        }
        let mut doc = match self {
            Self::V2(doc) => doc,
            #[cfg(feature = "http")]
            Self::V1(doc) => return Ok(Self::V1(doc)),
        };
        if let Some(file) = file {
            validate_path(file).map_err(|_| error("ModulePath", &Location::at("$")))?;
        }
        let mut linker = Linker {
            resolver,
            limits: ModuleLimits {
                depth: limits.depth.min(32),
                files: limits.files.min(256),
                source_bytes: limits.source_bytes.min(16 * 1024 * 1024),
                expanded_steps: limits.expanded_steps.min(100_000),
            },
            files: BTreeMap::new(),
            bytes: 0,
            steps: 0,
            visits: 0,
            expanded_bytes: 0,
            origins: BTreeMap::new(),
        };
        let source =
            serde_json::to_string(&doc).map_err(|_| error("Serialization", &Location::at("$")))?;
        linker.bytes = source.len();
        linker.expanded_bytes = source.len();
        if linker.bytes > linker.limits.source_bytes || linker.limits.files == 0 {
            return Err(error("ModuleBudget", &Location::at("$")));
        }
        let origin = SourceLocation {
            file: file.map_or_else(|| "<document>".into(), safe_file),
            field: "$".into(),
            chain: vec![],
        };
        let mut stack = vec![file.unwrap_or("<document>").to_owned()];
        linker.graph(&doc.source.imports, &origin, &mut stack)?;
        linker.link(&mut doc, origin, 0)?;
        // Validate unused definitions too. A separate aggregate construction budget
        // avoids charging the executable plan twice while bounding validation work.
        linker.steps = 0;
        linker.expanded_bytes = 0;
        let definitions: Vec<_> = linker
            .files
            .iter()
            .filter(|(_, (kind, _))| *kind == Kind::Subflow)
            .map(|(path, _)| path.clone())
            .collect();
        for path in definitions {
            let mut tree = linker.snapshot(&path)?;
            let mut definition = MultiDocument::parse(&mut tree)?;
            let origin = linker.origins[&path].clone();
            linker.link(&mut definition, origin, 0)?;
            doc.definitions.push(definition);
        }
        Ok(Self::V2(doc))
    }
    pub fn compile_with_resolver(
        self,
        options: &CompileOptions,
        resolver: &dyn ModuleResolver,
        file: Option<&str>,
        mut limits: ModuleLimits,
    ) -> Result<CompiledFlow, FlowProblem> {
        limits.expanded_steps = limits
            .expanded_steps
            .min(options.max_steps.unwrap_or(usize::MAX));
        self.assemble(resolver, file, limits)?.compile(options)
    }
}

struct Linker<'a> {
    resolver: &'a dyn ModuleResolver,
    limits: ModuleLimits,
    files: BTreeMap<String, (Kind, Value)>,
    bytes: usize,
    steps: usize,
    visits: usize,
    expanded_bytes: usize,
    origins: BTreeMap<String, SourceLocation>,
}
impl Linker<'_> {
    fn graph(
        &mut self,
        imports: &BTreeMap<String, Import>,
        origin: &SourceLocation,
        stack: &mut Vec<String>,
    ) -> Result<(), FlowProblem> {
        if stack.len() > self.limits.depth {
            return Err(located(
                error("ModuleDepth", &Location::at("imports")),
                origin,
            ));
        }
        for (alias, import) in imports {
            self.visits += 1;
            if self.visits > 4096 {
                return Err(located(
                    error("ModuleBudget", &Location::at("imports")),
                    origin,
                ));
            }
            let at = Location::at("imports").child(safe_id(alias).as_deref().unwrap_or("[key]"));
            let run = (|| {
                if safe_id(alias).is_none() {
                    return Err(error("ModuleAlias", &at));
                }
                validate_path(&import.path).map_err(|_| error("ModulePath", &at.child("path")))?;
                if import.kind == Kind::Apis && !import.path.starts_with("apis/") {
                    return Err(error("ModulePath", &at.child("path")));
                }
                if stack.contains(&import.path) {
                    return Err(error("ModuleCycle", &at));
                }
                if stack.len() >= self.limits.depth {
                    return Err(error("ModuleDepth", &at));
                }
                if let Some((kind, _)) = self.files.get(&import.path) {
                    if *kind != import.kind {
                        return Err(error("ModuleKind", &at));
                    }
                    // Cached content is still traversed: depth and cycle checks are call-path specific.
                } else {
                    if self.files.len() + 1 >= self.limits.files {
                        return Err(error("ModuleBudget", &at));
                    }
                    let source = self
                        .resolver
                        .read_module(&import.path)
                        .map_err(|_| error("ModuleRead", &at.child("path")))?;
                    self.bytes = self.bytes.saturating_add(source.len());
                    if self.bytes > self.limits.source_bytes || source.len() > yaml::LIMIT {
                        return Err(error("ModuleBudget", &at));
                    }
                    let tree = yaml::read(&source).map_err(|p| {
                        located(
                            p,
                            &SourceLocation {
                                file: safe_file(&import.path),
                                field: "$".into(),
                                chain: vec![SourceFrame {
                                    file: origin.file.clone(),
                                    field: at.field.clone(),
                                }],
                            },
                        )
                    })?;
                    self.files.insert(import.path.clone(), (import.kind, tree));
                }
                let tree = self.files[&import.path].1.clone();
                let mut chain = origin.chain.clone();
                chain.push(SourceFrame {
                    file: origin.file.clone(),
                    field: at.field.clone(),
                });
                let next = SourceLocation {
                    file: safe_file(&import.path),
                    field: "$".into(),
                    chain,
                };
                self.origins
                    .entry(import.path.clone())
                    .or_insert_with(|| next.clone());
                let deps = match import.kind {
                    Kind::Subflow => {
                        let mut tree = tree;
                        let module =
                            MultiDocument::parse(&mut tree).map_err(|e| located(e, &next))?;
                        Self::interface(&module).map_err(|e| located(e, &next))?;
                        module.source.imports
                    }
                    Kind::Apis => self.catalog(tree).map_err(|e| located(e, &next))?.0,
                };
                stack.push(import.path.clone());
                let result = self.graph(&deps, &next, stack);
                stack.pop();
                result
            })();
            run.map_err(|e| located(e, origin))?;
        }
        Ok(())
    }
    fn interface(doc: &MultiDocument) -> Result<(), FlowProblem> {
        if doc.source.schema_version != 2 {
            return Err(error("UnsupportedVersion", &Location::at("schema_version")));
        }
        let mut names = std::collections::BTreeSet::new();
        for (i, input) in doc.source.flow.inputs.iter().enumerate() {
            let at = Location::at(&format!("flow.inputs[{i}]"));
            if safe_id(&input.name).is_none() || !names.insert(&input.name) {
                return Err(error("ModuleInterface", &at));
            }
            let kind = input
                .value_type
                .ok_or_else(|| error("ModuleTypeRequired", &at.child("type")))?;
            if input.default.as_ref().is_some_and(|v| !kind.accepts(v)) {
                return Err(error("SubflowType", &at.child("default")));
            }
        }
        names.clear();
        for (i, output) in doc.source.flow.outputs.iter().enumerate() {
            let at = Location::at(&format!("flow.outputs[{i}]"));
            if safe_id(&output.name).is_none() || !names.insert(&output.name) {
                return Err(error("ModuleInterface", &at));
            }
            let expected = output
                .value_type
                .ok_or_else(|| error("ModuleTypeRequired", &at.child("type")))?;
            let inputs = doc
                .source
                .flow
                .inputs
                .iter()
                .filter_map(|i| i.value_type.map(|t| (i.name.clone(), t)))
                .collect();
            if output
                .value
                .clone()
                .into_ref()
                .inferred_type(&inputs)
                .is_some_and(|kind| kind != expected)
            {
                return Err(error("SubflowType", &at.child("value")));
            }
        }
        Ok(())
    }
    #[cfg(feature = "http")]
    fn catalog(&self, tree: Value) -> Result<CatalogEntries, FlowProblem> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Catalog {
            schema_version: u8,
            #[serde(default)]
            imports: BTreeMap<String, Import>,
            apis: BTreeMap<String, http::Api>,
        }
        let catalog: Catalog = decode(tree, &Location::at("$"))?;
        if catalog.schema_version != 2 || catalog.imports.values().any(|v| v.kind != Kind::Apis) {
            return Err(error("ModuleKind", &Location::at("imports")));
        }
        http::validate_apis(&catalog.apis)?;
        Ok((catalog.imports, catalog.apis))
    }
    #[cfg(not(feature = "http"))]
    fn catalog(&self, _: Value) -> Result<(BTreeMap<String, Import>, ()), FlowProblem> {
        Err(disabled("HTTP catalog", &Location::at("apis")))
    }
    #[cfg(feature = "http")]
    fn apis(&mut self, path: &str) -> Result<BTreeMap<String, http::Api>, FlowProblem> {
        let tree = self.snapshot(path)?;
        let (imports, mut apis) = self.catalog(tree)?;
        for (alias, import) in imports {
            for (name, api) in self.apis(&import.path)? {
                if apis.insert(format!("{alias}::{name}"), api).is_some() {
                    return Err(error("DuplicateName", &Location::at("apis")));
                }
            }
        }
        Ok(apis)
    }
    fn snapshot(&mut self, path: &str) -> Result<Value, FlowProblem> {
        let tree = &self.files[path].1;
        self.expanded_bytes = self.expanded_bytes.saturating_add(tree.to_string().len());
        if self.expanded_bytes > self.limits.source_bytes {
            return Err(error("ModuleExpansionBudget", &Location::at("imports")));
        }
        Ok(tree.clone())
    }
    fn link(
        &mut self,
        doc: &mut MultiDocument,
        origin: SourceLocation,
        depth: usize,
    ) -> Result<(), FlowProblem> {
        if depth > self.limits.depth {
            return Err(located(
                error("ModuleDepth", &Location::at("flow")),
                &origin,
            ));
        }
        doc.origin = Some(Box::new(origin.clone()));
        #[cfg(feature = "http")]
        for (alias, import) in &doc.source.imports {
            if import.kind == Kind::Apis {
                for (name, api) in self.apis(&import.path)? {
                    let key = format!("{alias}::{name}");
                    if doc
                        .source
                        .apis
                        .as_ref()
                        .is_some_and(|a| a.contains_key(&key))
                    {
                        return Err(located(
                            error("DuplicateName", &Location::at("apis")),
                            &origin,
                        ));
                    }
                    doc.linked_apis.insert(key, api);
                }
            }
        }
        self.steps(
            &mut doc.source.flow.steps,
            &doc.source.imports,
            &origin,
            &Location::at("flow.steps"),
            0,
        )?;
        if let Some(cleanup) = &mut doc.source.flow.finally {
            self.steps(
                &mut cleanup.steps,
                &doc.source.imports,
                &origin,
                &Location::at("flow.finally.steps"),
                0,
            )?;
        }
        doc.assembled = true;
        Ok(())
    }
    fn steps(
        &mut self,
        steps: &mut [Step],
        imports: &BTreeMap<String, Import>,
        origin: &SourceLocation,
        at: &Location,
        depth: usize,
    ) -> Result<(), FlowProblem> {
        if depth > 64 {
            return Err(located(error("ModuleDepth", at), origin));
        }
        for (i, step) in steps.iter_mut().enumerate() {
            self.steps += 1;
            let at = at.child(&format!("[{i}]"));
            if self.steps > self.limits.expanded_steps {
                return Err(located(error("StepLimitExceeded", &at), origin));
            }
            if let Some(cleanup) = &mut step.finally {
                self.steps(
                    &mut cleanup.steps,
                    imports,
                    origin,
                    &at.child("finally.steps"),
                    depth + 1,
                )?;
            }
            match &mut step.action {
                Action::Subflow {
                    module, resolved, ..
                } => {
                    let import = imports
                        .get(module)
                        .filter(|i| i.kind == Kind::Subflow)
                        .ok_or_else(|| {
                            located(error("UnknownModule", &at.child("module")), origin)
                        })?;
                    let mut tree = self
                        .snapshot(&import.path)
                        .map_err(|e| located(e, origin))?;
                    let mut doc = MultiDocument::parse(&mut tree)?;
                    let mut chain = origin.chain.clone();
                    chain.push(SourceFrame {
                        file: origin.file.clone(),
                        field: at.field.clone(),
                    });
                    self.link(
                        &mut doc,
                        SourceLocation {
                            file: safe_file(&import.path),
                            field: "$".into(),
                            chain,
                        },
                        origin.chain.len() + 1,
                    )?;
                    *resolved = Some(Box::new(doc));
                }
                Action::Group { steps, .. }
                | Action::ForEach { steps, .. }
                | Action::RepeatUntil { steps, .. } => {
                    self.steps(steps, imports, origin, &at.child("steps"), depth + 1)?
                }
                _ => (),
            }
        }
        Ok(())
    }
}
