//! Patch input fields and sequence splices without reserializing neighboring inputs.
use super::{syntax, FlowInputSpec, Value};
use serde_json::json;

pub(super) fn encode(input: &FlowInputSpec) -> Value {
    let mut value = json!({"name": input.name, "sensitive": input.sensitive});
    if let Some(default) = &input.default {
        value["default"] = default.clone();
    }
    value
}

fn owner(root: &syntax::Node) -> Result<&syntax::Node, String> {
    let flow = root.get("flow").ok_or("Flow mapping is missing.")?;
    if root.is_shared()
        || flow.is_shared()
        || flow.get("inputs").is_some_and(syntax::Node::is_shared)
    {
        return Err(
            "Edit anchored inputs in the source YAML file to preserve shared references.".into(),
        );
    }
    Ok(flow)
}

// Gaps between flow-style entries contain only separators, whitespace and
// comments. Keep those comments when their adjacent input is removed.
fn without_separator(gap: &str) -> String {
    if !gap.contains('#') {
        return String::new();
    }
    let mut comment = false;
    for (at, ch) in gap.char_indices() {
        match ch {
            '\n' => comment = false,
            '#' => comment = true,
            ',' if !comment => return format!("{}{}", &gap[..at], &gap[at + 1..]),
            _ => {}
        }
    }
    gap.to_owned()
}

pub(super) fn patch(
    source: &str,
    old: &[FlowInputSpec],
    new: &[FlowInputSpec],
) -> Result<String, String> {
    let mut source = source.to_owned();
    if old.len() == new.len() {
        for (ix, (old, new)) in old.iter().zip(new).enumerate() {
            for (key, before, after) in [
                ("name", Some(json!(old.name)), Some(json!(new.name))),
                ("default", old.default.clone(), new.default.clone()),
                (
                    "sensitive",
                    Some(json!(old.sensitive)),
                    Some(json!(new.sensitive)),
                ),
            ] {
                if before != after {
                    let root = syntax::parse(&source)?;
                    let node = owner(&root)?
                        .get("inputs")
                        .and_then(|n| n.items().get(ix))
                        .ok_or("Input no longer exists.")?;
                    source = node.replace(&source, key, after.as_ref())?;
                }
            }
        }
        return Ok(source);
    }
    let root = syntax::parse(&source)?;
    let flow = owner(&root)?;
    if old.is_empty() || new.is_empty() {
        return flow.replace(
            &source,
            "inputs",
            Some(&json!(new.iter().map(encode).collect::<Vec<_>>())),
        );
    }
    let sequence = flow.get("inputs").ok_or("Input sequence is missing.")?;
    let syntax::Kind::Seq(items, inline) = &sequence.kind else {
        return Err("Expected an input sequence.".into());
    };
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let end = old.len() - suffix;
    if items[prefix..end].iter().any(syntax::Node::has_anchor) {
        return Err(
            "Edit anchored inputs in the source YAML file to preserve shared references.".into(),
        );
    }
    let added = new[prefix..new.len() - suffix]
        .iter()
        .map(|i| encode(i).to_string())
        .collect::<Vec<_>>();
    let (range, replacement) = if *inline {
        let text = added.join(", ");
        let comments = items[prefix..end]
            .windows(2)
            .map(|pair| without_separator(&source[pair[0].range.end..pair[1].range.start]))
            .collect::<String>();
        if let Some(next) = items.get(end) {
            let start = items[prefix].range.start;
            let gap = if prefix < end {
                &source[items[end - 1].range.end..next.range.start]
            } else {
                ", "
            };
            (
                start..next.range.start,
                if text.is_empty() {
                    format!("{comments}{}", without_separator(gap))
                } else {
                    format!("{text}{comments}{gap}")
                },
            )
        } else {
            let start = if prefix == 0 {
                items[0].range.start
            } else {
                items[prefix - 1].range.end
            };
            let gap = if prefix > 0 && prefix < end {
                &source[start..items[prefix].range.start]
            } else if prefix > 0 {
                ", "
            } else {
                ""
            };
            let text = if text.is_empty() {
                format!("{}{comments}", without_separator(gap))
            } else {
                format!("{gap}{comments}{text}")
            };
            (start..items.last().unwrap().range.end, text)
        }
    } else {
        let entry_start = |node: &syntax::Node| node.sequence_entry.unwrap_or(node.range.start);
        let first_line = syntax::line_start(&source, entry_start(&items[0]));
        let indent: String = source[first_line..]
            .chars()
            .take_while(|c| *c == ' ')
            .collect();
        let start = items.get(prefix).map_or_else(
            || syntax::line_end(&source, items.last().unwrap().range.end),
            |n| syntax::line_start(&source, entry_start(n)),
        );
        let end = if end == prefix {
            start
        } else {
            syntax::line_end(&source, items[end - 1].range.end)
        };
        let mut text = added
            .iter()
            .map(|s| format!("{indent}- {s}\n"))
            .collect::<String>();
        if !text.is_empty() && start > 0 && !source[..start].ends_with('\n') {
            text.insert(0, '\n');
        }
        (start..end, text)
    };
    source.replace_range(range, &replacement);
    Ok(source)
}
