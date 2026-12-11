//! Rename only local step identities and expression references, never literal payloads.
use super::{Data, FlowProblem, Node, Origin, LIMIT};
use common_flow::calc::{self, ArithmeticMode};
use std::collections::BTreeSet;

pub(super) fn valid(prefix: &str) -> bool {
    let mut bytes = prefix.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn apply(
    root: &mut Node,
    prefix: &str,
    inputs: &BTreeSet<String>,
    version: u64,
) -> Result<(), FlowProblem> {
    let mode = if version == 1 {
        ArithmeticMode::LegacyF64
    } else {
        ArithmeticMode::Decimal(Default::default())
    };
    let mut budget = Budget {
        remaining: LIMIT.saturating_sub(super::merge::serialize(root)?.len()),
        growth: prefix.len() + 1,
        origin: root.origin.clone(),
    };
    let mut ids = BTreeSet::new();
    if let Some(steps) = root.get("flow").and_then(|f| f.get("steps")) {
        collect(steps, &mut ids);
    }
    let Data::Object(fields) = &mut root.value else {
        return Ok(());
    };
    if let Some(flow) = fields.get_mut("flow") {
        if let Data::Object(flow) = &mut flow.value {
            if let Some(steps) = flow.get_mut("steps") {
                rename_steps(steps, prefix, &mut budget)?;
                step_references(steps, &ids, inputs, prefix, mode, &mut budget)?;
            }
            if let Some(outputs) = flow.get_mut("outputs") {
                references(outputs, &ids, inputs, prefix, mode, &mut budget)?;
            }
        }
    }
    if let Some(Node {
        value: Data::Object(apis),
        ..
    }) = fields.get_mut("apis")
    {
        for api in apis.values_mut() {
            let parameters = match api.get("parameters") {
                Some(Node {
                    value: Data::Array(parameters),
                    ..
                }) => parameters
                    .iter()
                    .filter_map(Node::text)
                    .map(str::to_owned)
                    .collect(),
                _ => BTreeSet::new(),
            };
            references(api, &ids, &parameters, prefix, mode, &mut budget)?;
        }
    }
    if let Some(editor) = fields.get_mut("editor") {
        if let Data::Object(editor) = &mut editor.value {
            if let Some(Node {
                value: Data::Object(nodes),
                ..
            }) = editor.get_mut("nodes")
            {
                for (id, node) in std::mem::take(nodes) {
                    let id = if ids.contains(&id) {
                        budget.charge()?;
                        format!("{prefix}_{id}")
                    } else {
                        id
                    };
                    if nodes.insert(id, node).is_some() {
                        return Err(budget.origin.error(
                            "IncludeConflict",
                            "Prefix produces conflicting editor node keys",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

struct Budget {
    remaining: usize,
    growth: usize,
    origin: Origin,
}
impl Budget {
    fn charge(&mut self) -> Result<(), FlowProblem> {
        self.remaining = self.remaining.checked_sub(self.growth).ok_or_else(|| {
            self.origin
                .error("DocumentTooLarge", "Prefixed document exceeds 2 MiB")
        })?;
        Ok(())
    }
}

fn collect(steps: &Node, ids: &mut BTreeSet<String>) {
    if let Data::Array(steps) = &steps.value {
        for step in steps {
            if let Some(id) = step.get("id").and_then(Node::text) {
                ids.insert(id.into());
            }
            if let Some(children) = step.get("steps") {
                collect(children, ids);
            }
        }
    }
}
fn rename_steps(steps: &mut Node, prefix: &str, budget: &mut Budget) -> Result<(), FlowProblem> {
    if let Data::Array(steps) = &mut steps.value {
        for step in steps {
            if let Data::Object(fields) = &mut step.value {
                if let Some(Node {
                    value: Data::Scalar(serde_json::Value::String(id)),
                    ..
                }) = fields.get_mut("id")
                {
                    budget.charge()?;
                    *id = format!("{prefix}_{id}");
                }
                if let Some(children) = fields.get_mut("steps") {
                    rename_steps(children, prefix, budget)?;
                }
            }
        }
    }
    Ok(())
}
fn step_references(
    steps: &mut Node,
    ids: &BTreeSet<String>,
    inputs: &BTreeSet<String>,
    prefix: &str,
    mode: ArithmeticMode,
    budget: &mut Budget,
) -> Result<(), FlowProblem> {
    let Data::Array(steps) = &mut steps.value else {
        return Ok(());
    };
    for step in steps {
        let repeat = step.get("kind").and_then(Node::text) == Some("repeat_until");
        let for_each = step.get("kind").and_then(Node::text) == Some("for_each");
        if !repeat && !for_each {
            references(step, ids, inputs, prefix, mode, budget)?;
            continue;
        }
        let mut child_inputs = inputs.clone();
        if for_each {
            for key in ["as", "index_as"] {
                if let Some(name) = step.get(key).and_then(Node::text) {
                    child_inputs.insert(name.to_owned());
                }
            }
        } else if repeat {
            if let Some(Node {
                value: Data::Array(carry),
                ..
            }) = step.get("carry")
            {
                child_inputs.extend(
                    carry
                        .iter()
                        .filter_map(|c| c.get("name").and_then(Node::text))
                        .map(str::to_owned),
                );
            }
        }
        if let Data::Object(fields) = &mut step.value {
            for (key, value) in fields {
                if key == "steps" {
                    step_references(value, ids, &child_inputs, prefix, mode, budget)?;
                } else {
                    let scope = if repeat && matches!(key.as_str(), "until" | "fail_when") {
                        &child_inputs
                    } else {
                        inputs
                    };
                    references(value, ids, scope, prefix, mode, budget)?;
                }
            }
        }
    }
    Ok(())
}

fn references(
    node: &mut Node,
    ids: &BTreeSet<String>,
    inputs: &BTreeSet<String>,
    prefix: &str,
    mode: ArithmeticMode,
    budget: &mut Budget,
) -> Result<(), FlowProblem> {
    match &mut node.value {
        Data::Object(fields) => {
            if fields.len() == 1 {
                if fields.contains_key("literal") || fields.contains_key("typed") {
                    return Ok(());
                }
                for kind in ["map", "filter"] {
                    if let Some(Node {
                        value: Data::Object(transform),
                        ..
                    }) = fields.get_mut(kind)
                    {
                        let mut locals = inputs.clone();
                        for key in ["as", "index_as"] {
                            if let Some(name) = transform.get(key).and_then(Node::text) {
                                locals.insert(name.to_owned());
                            }
                        }
                        if let Some(items) = transform.get_mut("items") {
                            references(items, ids, inputs, prefix, mode, budget)?;
                        }
                        let body = if kind == "map" { "value" } else { "where" };
                        if let Some(value) = transform.get_mut(body) {
                            references(value, ids, &locals, prefix, mode, budget)?;
                        }
                        return Ok(());
                    }
                }
                if let Some(Node {
                    value: Data::Scalar(serde_json::Value::String(calc)),
                    origin,
                }) = fields.get_mut("calc")
                {
                    *calc = calculation(calc, ids, inputs, prefix, mode, budget, origin)?;
                    return Ok(());
                }
                // Object expression keys and binding names are data, not syntax.
                if let Some(Node {
                    value: Data::Object(values),
                    ..
                }) = fields.get_mut("object")
                {
                    for value in values.values_mut() {
                        references(value, ids, inputs, prefix, mode, budget)?;
                    }
                    return Ok(());
                }
            }
            if fields.len() == 2 && (fields.contains_key("name") || fields.contains_key("output")) {
                if let Some(Node {
                    value: Data::Scalar(serde_json::Value::String(id)),
                    ..
                }) = fields.get_mut("step")
                {
                    if ids.contains(id) {
                        budget.charge()?;
                        *id = format!("{prefix}_{id}");
                    }
                    return Ok(());
                }
            }
            for (key, value) in fields {
                if key == "bindings" || key == "params" {
                    if let Data::Object(values) = &mut value.value {
                        for value in values.values_mut() {
                            references(value, ids, inputs, prefix, mode, budget)?;
                        }
                        continue;
                    }
                }
                references(value, ids, inputs, prefix, mode, budget)?;
            }
        }
        Data::Array(items) => {
            for item in items {
                references(item, ids, inputs, prefix, mode, budget)?;
            }
        }
        Data::Scalar(_) => (),
    }
    Ok(())
}

// Resolve exact input names before step outputs, just like the compiler/runtime.
// Shared lexer spans preserve source spelling, including escaped backticks.
fn calculation(
    source: &str,
    ids: &BTreeSet<String>,
    inputs: &BTreeSet<String>,
    prefix: &str,
    mode: ArithmeticMode,
    budget: &mut Budget,
    at: &Origin,
) -> Result<String, FlowProblem> {
    let identifiers = calc::identifier_spans(source, mode).map_err(|_| {
        at.error(
            "InvalidExpression",
            "Invalid calculation or calculation exceeds source/token limits",
        )
    })?;
    let mut result = String::new();
    let mut copied = 0;
    for (range, name) in identifiers {
        if inputs.contains(&name) || !name.split_once('.').is_some_and(|(id, _)| ids.contains(id)) {
            continue;
        }
        if inputs.contains(&format!("{prefix}_{name}")) {
            return Err(at.error(
                "IncludeConflict",
                "Prefixed calculation reference conflicts with an input or local binding; rename the binding or use a different prefix",
            ));
        }
        budget.charge()?;
        result.push_str(&source[copied..range.start]);
        let raw = &source[range.clone()];
        if let Some(quoted) = raw.strip_prefix('`') {
            result.push('`');
            result.push_str(prefix);
            result.push('_');
            result.push_str(quoted);
        } else {
            result.push_str(prefix);
            result.push('_');
            result.push_str(raw);
        }
        copied = range.end;
    }
    result.push_str(&source[copied..]);
    Ok(result)
}
