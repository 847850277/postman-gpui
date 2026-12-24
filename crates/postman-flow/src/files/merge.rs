use super::*;
use std::collections::BTreeSet;

pub(super) fn has_includes(node: &Node) -> bool {
    node.get("includes").is_some()
        || node
            .get("flow")
            .and_then(|f| f.get("steps"))
            .is_some_and(step_includes)
}
fn step_includes(steps: &Node) -> bool {
    matches!(&steps.value, Data::Array(items) if items.iter().any(|s| s.get("include").is_some() || s.get("steps").is_some_and(step_includes)))
}

// Unindexed literal payloads still count towards the merged nesting limit.
fn fits_depth(value: &Value, depth: usize) -> bool {
    if depth > 96 {
        return false;
    }
    match value {
        Value::Object(values) => values.values().all(|v| fits_depth(v, depth + 1)),
        Value::Array(values) => values.iter().all(|v| fits_depth(v, depth + 1)),
        _ => true,
    }
}

pub(super) fn serialize(node: &Node) -> Result<String, FlowProblem> {
    let mut pending = vec![(node, 0)];
    while let Some((node, depth)) = pending.pop() {
        if depth > 96 || matches!(&node.value, Data::Scalar(v) if !fits_depth(v, depth)) {
            return Err(node.origin.error(
                "NestingLimit",
                "Merged document exceeds 96 levels of nesting",
            ));
        }
        match &node.value {
            Data::Object(fields) => pending.extend(fields.values().map(|v| (v, depth + 1))),
            Data::Array(items) => pending.extend(items.iter().map(|v| (v, depth + 1))),
            Data::Scalar(_) => (),
        }
    }
    let yaml = yaml_serde::to_string(node).map_err(|_| {
        node.origin
            .error("Serialization", "Cannot serialize merged document")
    })?;
    if yaml.len() > LIMIT {
        return Err(node
            .origin
            .error("DocumentTooLarge", "Merged document exceeds 2 MiB"));
    }
    Ok(yaml)
}

pub(super) fn expand(
    loader: &FileLoader,
    root: Node,
    version: u64,
    remaining: usize,
    trace: Option<&mut Trace<'_>>,
) -> Result<Node, FlowProblem> {
    let mut merger = Merger {
        loader,
        trace,
        version,
        stack: vec![root.origin.file.clone()],
        parent: None,
        loads: 1,
        scanning: true,
        remaining,
        sources: BTreeMap::new(),
        inputs: BTreeSet::new(),
        locals: BTreeSet::new(),
    };
    // Inputs may be declared in the entry or a later sibling fragment. Discover
    // all global names before resolving prefixed calc symbols. Cache parsed
    // sources so both passes see one filesystem snapshot and read each file once.
    merger.document(root.clone())?;
    merger.scanning = false;
    merger.loads = 1;
    merger.remaining = remaining;
    merger.document(root)
}
struct Merger<'a, 'budget> {
    loader: &'a FileLoader,
    trace: Option<&'a mut Trace<'budget>>,
    version: u64,
    stack: Vec<Arc<str>>,
    parent: Option<usize>,
    loads: usize,
    scanning: bool,
    remaining: usize,
    sources: BTreeMap<String, Value>,
    inputs: BTreeSet<String>,
    locals: BTreeSet<String>,
}
impl Merger<'_, '_> {
    fn include(&mut self, mut spec: Node, key: &str) -> Result<Node, FlowProblem> {
        let (path, prefix) = if key == "path" && spec.text().is_some() {
            (spec.text().unwrap().to_owned(), None)
        } else {
            allowed(&mut spec, &[key, "prefix"])?;
            let path = spec
                .get(key)
                .and_then(Node::text)
                .ok_or_else(|| {
                    spec.origin
                        .child(key)
                        .error("IncludeShape", "Expected a file path string")
                })?
                .to_owned();
            let prefix = spec
                .get("prefix")
                .map(|p| {
                    p.text()
                        .filter(|s| prefix::valid(s))
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            p.origin
                                .error("IncludePrefix", "Prefix must match [A-Za-z_][A-Za-z0-9_]*")
                        })
                })
                .transpose()?;
            (path, prefix)
        };
        if !path.ends_with(".yml") && !path.ends_with(".yaml") {
            return Err(spec
                .origin
                .error("IncludePath", "Include paths must end in .yml or .yaml"));
        }
        // Never print an unvalidated path (it might be a URL containing credentials).
        reader::relative(&path).map_err(|e| spec.origin.error("IncludeRead", e))?;
        if self.stack.iter().any(|p| p.as_ref() == path) {
            let mut chain: Vec<_> = self.stack.iter().map(|s| s.as_ref()).collect();
            chain.push(&path);
            return Err(spec.origin.error(
                "IncludeCycle",
                format!("Include cycle: {}", chain.join(" -> ")),
            ));
        }
        if self.stack.len() >= 16 || self.loads >= 64 {
            return Err(spec.origin.error(
                "IncludeLimit",
                "Includes exceed 16 nested files or 64 total file loads",
            ));
        }
        self.loads += 1;
        // Only the discovery pass visits the original, unprefixed import
        // sites. Record uses even on cache hits, without re-reading the file.
        let parent = self.parent;
        if self.scanning {
            if let Some(trace) = &mut self.trace {
                self.parent = Some(trace.includes.len());
                trace.includes.push(IncludeSite {
                    parent,
                    file: spec.origin.file.clone(),
                    field: spec.origin.field.clone(),
                    path: path.clone(),
                    prefix: prefix.clone(),
                });
            }
        }
        let at = origin(&path);
        let tree = if let Some(tree) = self.sources.get(&path) {
            tree.clone()
        } else {
            let source = match &mut self.trace {
                Some(trace) => self.loader.read_limited(&path, trace.budget),
                None => self.loader.read(&path),
            }
            .map_err(|e| {
                spec.origin
                    .error("IncludeRead", format!("{}: {e}", at.file))
            })?;
            let parsed = multi::yaml::read_fragment(&source, self.version);
            if let Some(trace) = &mut self.trace {
                trace.files.insert(path.clone(), source);
            }
            let tree = parsed.map_err(|p| attach_file(p, &at))?;
            self.sources.insert(path, tree.clone());
            tree
        };
        self.stack.push(at.file.clone());
        let node = Node::build(tree, at, &mut self.remaining)?;
        let mut node = self.document(node)?;
        self.stack.pop();
        self.parent = parent;
        if !self.scanning {
            if let Some(prefix) = prefix {
                let mut visible = self.inputs.clone();
                visible.extend(self.locals.iter().cloned());
                prefix::apply(&mut node, &prefix, &visible, self.version)?;
            }
        }
        Ok(node)
    }

    fn document(&mut self, mut own: Node) -> Result<Node, FlowProblem> {
        allowed(
            &mut own,
            &[
                "schema_version",
                "includes",
                "datasources",
                "apis",
                "flow",
                "editor",
            ],
        )?;
        if let Some(version) = own.get("schema_version") {
            if !matches!(&version.value, Data::Scalar(v) if v.as_u64() == Some(self.version)) {
                return Err(version.origin.error(
                    "IncludeVersion",
                    "All included schema versions must match the entry document",
                ));
            }
        }
        if self.scanning {
            if let Some(Node {
                value: Data::Array(inputs),
                ..
            }) = own.get("flow").and_then(|flow| flow.get("inputs"))
            {
                self.inputs.extend(
                    inputs
                        .iter()
                        .filter_map(|input| input.get("name").and_then(Node::text))
                        .map(str::to_owned),
                );
            }
        }
        let mut out = own.empty(false);
        if let Some(mut includes) = own.take("includes")? {
            let specs = if includes.text().is_some() {
                vec![includes]
            } else {
                std::mem::take(includes.array()?)
            };
            for spec in specs {
                let fragment = self.include(spec, "path")?;
                if !self.scanning {
                    merge_document(&mut out, fragment, true)?;
                }
            }
        }
        if let Some(mut flow) = own.take("flow")? {
            allowed(&mut flow, &["name", "inputs", "steps", "outputs"])?;
            if let Some(mut steps) = flow.take("steps")? {
                self.steps(&mut steps, &mut out)?;
                flow.object()?.insert("steps".into(), steps);
            }
            own.object()?.insert("flow".into(), flow);
        }
        if self.scanning {
            return Ok(own);
        }
        // Only this file owns its name and schema version. Import metadata cannot override them.
        if let Some(version) = own.take("schema_version")? {
            out.object()?.insert("schema_version".into(), version);
        }
        if let Some(name) = own
            .object()?
            .get_mut("flow")
            .map(|f| f.take("name"))
            .transpose()?
            .flatten()
        {
            let empty = own.empty(false);
            out.object()?
                .entry("flow".into())
                .or_insert(empty)
                .object()?
                .insert("name".into(), name);
        }
        merge_document(&mut out, own, true)?;
        serialize(&out)?;
        Ok(out)
    }

    fn steps(&mut self, steps: &mut Node, definitions: &mut Node) -> Result<(), FlowProblem> {
        let mut expanded = Vec::new();
        let mut bytes = 0;
        for mut step in std::mem::take(steps.array()?) {
            if step.get("include").is_some() {
                let mut fragment = self.include(step, "include")?;
                if self.scanning {
                    continue;
                }
                if let Some(flow) = fragment.object()?.get_mut("flow") {
                    if let Some(mut children) = flow.take("steps")? {
                        bytes += serialize(&children)?.len();
                        expanded.append(children.array()?);
                    }
                }
                merge_document(definitions, fragment, false)?;
            } else {
                if matches!(
                    step.get("kind").and_then(Node::text),
                    Some("for_each" | "repeat_until")
                ) {
                    let outer = self.locals.clone();
                    if step.get("kind").and_then(Node::text) == Some("for_each") {
                        for key in ["as", "index_as"] {
                            if let Some(name) = step.get(key).and_then(Node::text) {
                                self.locals.insert(name.to_owned());
                            }
                        }
                    } else if let Some(Node {
                        value: Data::Array(carry),
                        ..
                    }) = step.get("carry")
                    {
                        self.locals.extend(
                            carry
                                .iter()
                                .filter_map(|c| c.get("name").and_then(Node::text))
                                .map(str::to_owned),
                        );
                    }
                    if let Some(mut children) = step.take("steps")? {
                        self.steps(&mut children, definitions)?;
                        step.object()?.insert("steps".into(), children);
                    }
                    self.locals = outer;
                }
                if !self.scanning {
                    bytes += serialize(&step)?.len();
                    expanded.push(step);
                }
            }
            if bytes > LIMIT {
                return Err(steps
                    .origin
                    .error("DocumentTooLarge", "Merged steps exceed 2 MiB"));
            }
        }
        *steps.array()? = expanded;
        Ok(())
    }
}

fn allowed(node: &mut Node, keys: &[&str]) -> Result<(), FlowProblem> {
    for (key, child) in node.object()? {
        if !keys.contains(&key.as_str()) {
            return Err(child.origin.error("UnknownField", "Unknown fragment field"));
        }
    }
    Ok(())
}
fn conflict(a: &Node, b: &Node) -> FlowProblem {
    b.origin.error(
        "IncludeConflict",
        format!(
            "Conflicting definition; first defined in {} at {}",
            a.origin.file,
            safe_path(&a.origin.field)
        ),
    )
}
fn merge_map(to: &mut Node, mut from: Node) -> Result<(), FlowProblem> {
    for (key, value) in std::mem::take(from.object()?) {
        if let Some(previous) = to.object()?.get(&key) {
            if !previous.same(&value) {
                return Err(conflict(previous, &value));
            }
        } else {
            to.object()?.insert(key, value);
        }
    }
    Ok(())
}
fn merge_named(to: &mut Node, mut from: Node) -> Result<(), FlowProblem> {
    let target = to.array()?;
    let mut indices = BTreeMap::new();
    for (ix, value) in target.iter().enumerate() {
        if let Some(name) = value.get("name").and_then(Node::text) {
            indices.entry(name.to_owned()).or_insert(ix);
        }
    }
    for value in std::mem::take(from.array()?) {
        let name = value.get("name").and_then(Node::text).ok_or_else(|| {
            value
                .origin
                .child("name")
                .error("IncludeShape", "Expected a definition name")
        })?;
        if let Some(ix) = indices.get(name) {
            let previous = &target[*ix];
            if !previous.same(&value) {
                return Err(conflict(previous, &value));
            }
        } else {
            indices.insert(name.to_owned(), target.len());
            target.push(value);
        }
    }
    Ok(())
}
fn merge_document(to: &mut Node, mut from: Node, with_steps: bool) -> Result<(), FlowProblem> {
    for key in ["datasources", "apis"] {
        if let Some(value) = from.take(key)? {
            let empty = value.empty(false);
            merge_map(to.object()?.entry(key.into()).or_insert(empty), value)?;
        }
    }
    if let Some(mut flow) = from.take("flow")? {
        let empty = flow.empty(false);
        let target = to.object()?.entry("flow".into()).or_insert(empty);
        for key in ["inputs", "outputs", "steps"] {
            if let Some(mut value) = flow.take(key)? {
                let empty = value.empty(true);
                if key == "steps" {
                    if with_steps {
                        target
                            .object()?
                            .entry(key.into())
                            .or_insert(empty)
                            .array()?
                            .append(value.array()?);
                    }
                } else {
                    merge_named(target.object()?.entry(key.into()).or_insert(empty), value)?;
                }
            }
        }
    }
    if let Some(mut editor) = from.take("editor")? {
        allowed(&mut editor, &["nodes"])?;
        let empty = editor.empty(false);
        let target = to.object()?.entry("editor".into()).or_insert(empty);
        if let Some(nodes) = editor.take("nodes")? {
            let empty = nodes.empty(false);
            merge_map(
                target.object()?.entry("nodes".into()).or_insert(empty),
                nodes,
            )?;
        }
    }
    serialize(to)?;
    Ok(())
}
