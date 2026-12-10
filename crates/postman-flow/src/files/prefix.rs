//! Rename only local step identities and expression references, never literal payloads.
use super::{Data, FlowProblem, Node, Origin, LIMIT};
use std::collections::BTreeSet;

pub(super) fn valid(prefix: &str) -> bool {
    let mut bytes = prefix.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(super) fn apply(root: &mut Node, prefix: &str) -> Result<(), FlowProblem> {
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
                references(steps, &ids, prefix, &mut budget)?;
            }
            if let Some(outputs) = flow.get_mut("outputs") {
                references(outputs, &ids, prefix, &mut budget)?;
            }
        }
    }
    if let Some(Node {
        value: Data::Object(apis),
        ..
    }) = fields.get_mut("apis")
    {
        for api in apis.values_mut() {
            references(api, &ids, prefix, &mut budget)?;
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
fn references(
    node: &mut Node,
    ids: &BTreeSet<String>,
    prefix: &str,
    budget: &mut Budget,
) -> Result<(), FlowProblem> {
    match &mut node.value {
        Data::Object(fields) => {
            if fields.len() == 1 {
                if fields.contains_key("literal") || fields.contains_key("typed") {
                    return Ok(());
                }
                if let Some(Node {
                    value: Data::Scalar(serde_json::Value::String(calc)),
                    ..
                }) = fields.get_mut("calc")
                {
                    *calc = calculation(calc, ids, prefix, budget)?;
                    return Ok(());
                }
                // Object expression keys and binding names are data, not syntax.
                if let Some(Node {
                    value: Data::Object(values),
                    ..
                }) = fields.get_mut("object")
                {
                    for value in values.values_mut() {
                        references(value, ids, prefix, budget)?;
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
                            references(value, ids, prefix, budget)?;
                        }
                        continue;
                    }
                }
                references(value, ids, prefix, budget)?;
            }
        }
        Data::Array(items) => {
            for item in items {
                references(item, ids, prefix, budget)?;
            }
        }
        Data::Scalar(_) => (),
    }
    Ok(())
}

fn renamed(
    reference: &str,
    ids: &BTreeSet<String>,
    prefix: &str,
    budget: &mut Budget,
) -> Result<String, FlowProblem> {
    if reference
        .split_once('.')
        .is_some_and(|(id, _)| ids.contains(id))
    {
        budget.charge()?;
        Ok(format!("{prefix}_{reference}"))
    } else {
        Ok(reference.into())
    }
}
fn start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}
fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

// Preserve calculation spelling. Match the existing lexer (including hyphenated
// step IDs and escaped backtick references), without adding expression semantics.
fn calculation(
    source: &str,
    ids: &BTreeSet<String>,
    prefix: &str,
    budget: &mut Budget,
) -> Result<String, FlowProblem> {
    let chars: Vec<char> = source.chars().collect();
    let mut result = String::new();
    let mut i = 0;
    while i < chars.len() {
        let begin = i;
        let c = chars[i];
        if matches!(c, '`' | '\'' | '"') {
            i += 1;
            let mut decoded = String::new();
            while i < chars.len() && chars[i] != c {
                if chars[i] == '\\' {
                    i += 1;
                }
                if i < chars.len() {
                    decoded.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                i += 1;
            }
            if c == '`' && chars.get(i.wrapping_sub(1)) == Some(&'`') {
                let renamed = renamed(&decoded, ids, prefix, budget)?;
                if renamed == decoded {
                    result.extend(&chars[begin..i]);
                } else {
                    result.push('`');
                    result.push_str(&renamed.replace('\\', "\\\\").replace('`', "\\`"));
                    result.push('`');
                }
            } else {
                result.extend(&chars[begin..i]);
            }
        } else if start(c) {
            while i < chars.len() && ident(chars[i]) {
                i += 1;
            }
            let mut end = i;
            while end < chars.len() && (ident(chars[end]) || chars[end] == '-') {
                end += 1;
            }
            if chars.get(end) == Some(&'.') && chars.get(end + 1).copied().is_some_and(start) {
                i = end + 1;
                while i < chars.len() && (ident(chars[i]) || chars[i] == '.') {
                    i += 1;
                }
            }
            result.push_str(&renamed(
                &chars[begin..i].iter().collect::<String>(),
                ids,
                prefix,
                budget,
            )?);
        } else {
            result.push(c);
            i += 1;
        }
    }
    Ok(result)
}
