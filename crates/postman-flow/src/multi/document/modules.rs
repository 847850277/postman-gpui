use super::*;
use crate::multi::workspace::validate_path;
use std::sync::Arc;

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
            work: 0,
        };
        let source =
            serde_json::to_string(&doc).map_err(|_| error("Serialization", &Location::at("$")))?;
        linker.charge_work(source.len())?;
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
            .filter(|(_, file)| file.kind == Kind::Subflow)
            .map(|(path, _)| path.clone())
            .collect();
        for path in definitions {
            let mut definition = linker.subflow(&path)?;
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

enum Definition {
    Subflow(Box<MultiDocument>),
    #[cfg(feature = "http")]
    Apis(BTreeMap<String, http::Api>),
}
struct CachedFile {
    kind: Kind,
    definition: Definition,
    imports: Arc<BTreeMap<String, Import>>,
    bytes: usize,
}
struct Linker<'a> {
    resolver: &'a dyn ModuleResolver,
    limits: ModuleLimits,
    files: BTreeMap<String, CachedFile>,
    bytes: usize,
    steps: usize,
    visits: usize,
    expanded_bytes: usize,
    origins: BTreeMap<String, SourceLocation>,
    // Aggregate parsing, interface validation and snapshot construction work.
    // Unlike expansion counters this never resets for unused-definition checks.
    work: usize,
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
        for (alias, import) in imports.iter() {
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
                if let Some(file) = self.files.get(&import.path) {
                    if file.kind != import.kind {
                        return Err(error("ModuleKind", &at));
                    }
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
                    self.charge_work(source.len())
                        .map_err(|e| located(e, &next))?;
                    let mut tree = yaml::read(&source).map_err(|e| located(e, &next))?;
                    // Cache the typed, interface-checked definition and immutable
                    // dependencies once per file, independently of import aliases.
                    let (definition, imports) = match import.kind {
                        Kind::Subflow => {
                            let module =
                                MultiDocument::parse(&mut tree).map_err(|e| located(e, &next))?;
                            Self::interface(&module).map_err(|e| located(e, &next))?;
                            let imports = module.source.imports.clone();
                            (Definition::Subflow(Box::new(module)), imports)
                        }
                        Kind::Apis => {
                            #[cfg(feature = "http")]
                            {
                                let (imports, apis) =
                                    self.catalog(tree).map_err(|e| located(e, &next))?;
                                (Definition::Apis(apis), imports)
                            }
                            #[cfg(not(feature = "http"))]
                            return Err(located(
                                disabled("HTTP catalog", &Location::at("apis")),
                                &next,
                            ));
                        }
                    };
                    self.files.insert(
                        import.path.clone(),
                        CachedFile {
                            kind: import.kind,
                            definition,
                            imports: Arc::new(imports),
                            bytes: source.len(),
                        },
                    );
                }
                self.origins
                    .entry(import.path.clone())
                    .or_insert_with(|| next.clone());
                // Traversal is still call-path specific to preserve cycle/depth
                // checks. Arc cloning never duplicates the module/interface AST.
                let deps = self.files[&import.path].imports.clone();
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
        let inputs = doc
            .source
            .flow
            .inputs
            .iter()
            .filter_map(|i| i.value_type.map(|t| (i.name.clone(), t)))
            .collect();
        for (i, output) in doc.source.flow.outputs.iter().enumerate() {
            let at = Location::at(&format!("flow.outputs[{i}]"));
            if safe_id(&output.name).is_none() || !names.insert(&output.name) {
                return Err(error("ModuleInterface", &at));
            }
            let expected = output
                .value_type
                .ok_or_else(|| error("ModuleTypeRequired", &at.child("type")))?;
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
    #[cfg(feature = "http")]
    fn apis(&mut self, path: &str) -> Result<BTreeMap<String, http::Api>, FlowProblem> {
        self.snapshot_budget(path)?;
        let file = &self.files[path];
        let Definition::Apis(apis) = &file.definition else {
            return Err(error("ModuleKind", &Location::at("apis")));
        };
        let mut apis = apis.clone();
        let imports = file.imports.clone();
        for (alias, import) in imports.iter() {
            for (name, api) in self.apis(&import.path)? {
                if apis.insert(format!("{alias}::{name}"), api).is_some() {
                    return Err(error("DuplicateName", &Location::at("apis")));
                }
            }
        }
        Ok(apis)
    }
    fn charge_work(&mut self, bytes: usize) -> Result<(), FlowProblem> {
        self.work = self.work.saturating_add(bytes);
        // Source bytes bound AST and interface nodes; graph visits have their
        // independent 4096-edge cap. Charge before every parse or deep clone.
        if self.work > self.limits.source_bytes.saturating_mul(2) {
            return Err(error("ModuleValidationBudget", &Location::at("imports")));
        }
        Ok(())
    }
    fn snapshot_budget(&mut self, path: &str) -> Result<(), FlowProblem> {
        let bytes = self.files[path].bytes;
        self.expanded_bytes = self.expanded_bytes.saturating_add(bytes);
        if self.expanded_bytes > self.limits.source_bytes {
            return Err(error("ModuleExpansionBudget", &Location::at("imports")));
        }
        self.charge_work(bytes)
    }
    fn subflow(&mut self, path: &str) -> Result<MultiDocument, FlowProblem> {
        self.snapshot_budget(path)?;
        match &self.files[path].definition {
            Definition::Subflow(doc) => Ok((**doc).clone()),
            #[cfg(feature = "http")]
            _ => Err(error("ModuleKind", &Location::at("imports"))),
        }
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
                    let mut doc = self.subflow(&import.path).map_err(|e| located(e, origin))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct CountingResolver {
        source: String,
        reads: Cell<usize>,
    }
    impl ModuleResolver for CountingResolver {
        fn read_module(&self, _: &str) -> Result<String, String> {
            self.reads.set(self.reads.get() + 1);
            Ok(self.source.clone())
        }
    }
    fn linker(resolver: &dyn ModuleResolver, limits: ModuleLimits) -> Linker<'_> {
        Linker {
            resolver,
            limits,
            files: BTreeMap::new(),
            bytes: 0,
            steps: 0,
            visits: 0,
            expanded_bytes: 0,
            origins: BTreeMap::new(),
            work: 0,
        }
    }
    fn origin() -> SourceLocation {
        SourceLocation {
            file: "entry.flow.yml".into(),
            field: "$".into(),
            chain: vec![],
        }
    }
    fn imports(alias: usize) -> BTreeMap<String, Import> {
        BTreeMap::from([(
            format!("alias_{alias}"),
            Import {
                kind: Kind::Subflow,
                path: "shared.flow.yml".into(),
            },
        )])
    }
    fn module(size: usize) -> String {
        let inputs: Vec<_> = (0..size)
            .map(|n| serde_json::json!({"name":format!("input_{n}"),"type":"int","default":1}))
            .collect();
        let outputs:Vec<_>=(0..size).map(|n|serde_json::json!({"name":format!("output_{n}"),"type":"int","value":{"input":format!("input_{n}")}})).collect();
        serde_json::json!({"schema_version":2,"flow":{"name":"Cached interface","inputs":inputs,"steps":[{"id":"check","kind":"assert","condition":{"eq":[{"literal":1},{"literal":1}]}}],"outputs":outputs}}).to_string()
    }
    #[test]
    fn aliases_share_one_parsed_checked_interface_and_dependency_snapshot() {
        let resolver = CountingResolver {
            source: module(1000),
            reads: Cell::new(0),
        };
        let mut linker = linker(&resolver, Default::default());
        for alias in 0..128 {
            linker
                .graph(
                    &imports(alias),
                    &origin(),
                    &mut vec!["entry.flow.yml".into()],
                )
                .unwrap();
            // Parsing/interface work is charged once, regardless of alias count.
            assert_eq!(linker.work, resolver.source.len());
            assert_eq!(linker.files.len(), 1);
        }
        assert_eq!(resolver.reads.get(), 1);
        assert_eq!(linker.visits, 128);
        #[cfg(feature = "http")]
        let Definition::Subflow(doc) = &linker.files["shared.flow.yml"].definition
        else {
            panic!("subflow definition");
        };
        #[cfg(not(feature = "http"))]
        let Definition::Subflow(doc) = &linker.files["shared.flow.yml"].definition;
        assert_eq!(doc.source.flow.inputs.len(), 1000);
        assert_eq!(doc.source.flow.outputs.len(), 1000);
    }
    #[test]
    fn validation_work_budget_survives_expansion_counter_resets() {
        let resolver = CountingResolver {
            source: module(1),
            reads: Cell::new(0),
        };
        let mut linker = linker(
            &resolver,
            ModuleLimits {
                source_bytes: resolver.source.len(),
                ..Default::default()
            },
        );
        linker
            .graph(&imports(0), &origin(), &mut vec!["entry.flow.yml".into()])
            .unwrap();
        linker.subflow("shared.flow.yml").unwrap();
        // Unused-definition validation starts its own expansion phase but cannot
        // reset the total work budget or reparse a cached interface.
        linker.expanded_bytes = 0;
        let error = linker.subflow("shared.flow.yml").err().unwrap();
        assert_eq!(error.diagnostics()[0].code, "ModuleValidationBudget");
        assert_eq!(resolver.reads.get(), 1);
    }
}
