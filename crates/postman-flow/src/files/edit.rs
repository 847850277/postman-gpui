//! Local edits use source coordinates, never the expanded step index.
//! Verify the splice against the decoded source before returning its bytes.
use crate::multi::yaml::{
    self,
    events::{positions, Event, Kind},
};
use common_flow::field_path;
use serde_json::Value;
use std::ops::Range;

const MISSING: &str = "missing source target, check the original file's field and zero-based index";
const UNSUPPORTED: &str = "unsupported YAML layout, edit this source manually";
const STEP: &str = "expected a source step position such as flow.steps[0]";

pub enum SourceEdit<'a> {
    Replace(&'a Value),
    InsertStep(&'a Value),
    RemoveStep,
}

/// Change an existing field or a single step in a bounded YAML/JSON source.
/// A fragment need not compile by itself. The caller must recompose and
/// compile the owning entry before publishing the result.
pub fn edit_source(source: &str, field: &str, edit: SourceEdit<'_>) -> Result<String, String> {
    // Read raw values without normalizing v2 expression operands. Offsets
    // include the entire source, so avoid a scanner-stripped UTF-8 BOM.
    if source.starts_with('\u{feff}') || field.is_empty() || field.len() > 512 {
        return Err(UNSUPPORTED.into());
    }
    let mut expected = yaml::read_fragment(source, 1).map_err(|_| "invalid source document")?;
    let events = positions(source)?;
    let root = Node::take(&mut events.as_slice())?;
    let (range, replacement) = match edit {
        SourceEdit::Replace(value) => {
            if matches!(field, "schema_version" | "flow" | "includes")
                || field.starts_with("includes[")
                || step_position(field).is_some()
                || field == "flow.steps"
                || field
                    .strip_suffix(".steps")
                    .and_then(step_position)
                    .is_some()
            {
                return Err(
                    "replace an individual field, not the version, imports or step list".into(),
                );
            }
            let (node, slot) = root.find(&mut expected, field)?;
            let range = node.span();
            if range.is_empty() || node.contains_comments_or_block_scalars(source)? {
                return Err(
                    "cannot replace an implicit value, block scalar or commented subtree".into(),
                );
            }
            *slot = value.clone();
            (range, encode(value)?)
        }
        SourceEdit::InsertStep(_) | SourceEdit::RemoveStep => {
            let (list, index) = step_position(field).ok_or(STEP)?;
            let (node, slot) = root.find(&mut expected, list)?;
            let steps = slot.as_array_mut().ok_or(STEP)?;
            let Kind::List { inline } = node.first().kind else {
                return Err(STEP.into());
            };
            let children = node.children()?;
            if children.len() != steps.len() {
                return Err(UNSUPPORTED.into());
            }
            let insert = match edit {
                SourceEdit::InsertStep(step) if index <= steps.len() => {
                    if !step.is_object() || step.get("include").is_some() {
                        return Err("insert a concrete step object without an include".into());
                    }
                    steps.insert(index, step.clone());
                    Some(encode(step)?)
                }
                SourceEdit::RemoveStep if index < steps.len() => {
                    if steps[index].get("include").is_some() {
                        return Err("cannot remove an include, select its original fragment".into());
                    }
                    steps.remove(index);
                    None
                }
                _ => return Err(MISSING.into()),
            };
            if inline {
                inline_edit(source, node, &children, index, insert)?
            } else {
                block_edit(source, &children, index, insert)?
            }
        }
    };
    let mut result = source.to_owned();
    if result.get(range.clone()).is_none() {
        return Err(UNSUPPORTED.into());
    }
    result.replace_range(range, &replacement);
    if result.len() > yaml::LIMIT {
        return Err("patched file exceeds 2 MiB".into());
    }
    if yaml::read_fragment(&result, 1).as_ref().ok() != Some(&expected) {
        return Err("cannot preserve surrounding YAML, simplify the target layout".into());
    }
    Ok(result)
}

fn encode(value: &Value) -> Result<String, String> {
    // JSON flow-style values work in both YAML and JSON, including strings
    // that would otherwise become implicit booleans or numbers.
    serde_json::to_string(value).map_err(|_| "cannot encode replacement".into())
}

fn step_position(field: &str) -> Option<(&str, usize)> {
    let mut rest = field.strip_prefix("flow")?;
    loop {
        let (n, tail) = rest.strip_prefix(".steps[")?.split_once(']')?;
        let index = n.parse::<usize>().ok()?;
        if index.to_string() != n {
            return None;
        }
        if tail.is_empty() {
            return Some((field.rsplit_once('[')?.0, index));
        }
        rest = tail;
    }
}

// A view into a balanced subsequence of parser events. Skip whole subtrees
// while looking up a mapping key, without constructing another syntax tree.
#[derive(Clone, Copy)]
struct Node<'a>(&'a [Event]);

impl<'a> Node<'a> {
    fn take(input: &mut &'a [Event]) -> Result<Self, String> {
        let mut depth = 0usize;
        for (i, event) in input.iter().enumerate() {
            match event.kind {
                Kind::Map | Kind::List { .. } => depth += 1,
                Kind::End => depth = depth.checked_sub(1).ok_or(UNSUPPORTED)?,
                _ => (),
            }
            if depth == 0 {
                let (node, tail) = input.split_at(i + 1);
                *input = tail;
                return Ok(Self(node));
            }
        }
        Err(UNSUPPORTED.into())
    }

    fn first(self) -> &'a Event {
        &self.0[0]
    }

    fn span(self) -> Range<usize> {
        // A block end is a zero-width event at the next token, possibly
        // after blank lines or comments. Stop at the last real token.
        let end = self
            .0
            .iter()
            .rev()
            .find(|e| !matches!(e.kind, Kind::End) || e.end > e.start)
            .unwrap_or(self.first())
            .end;
        self.first().start..end
    }

    // Scalar byte ranges include literal hashes. Only the spaces between
    // tokens can contain comments, independent of the YAML line separator.
    fn contains_comments_or_block_scalars(self, source: &str) -> Result<bool, String> {
        let range = self.span();
        let mut cursor = range.start;
        for event in self.0 {
            if event.start >= range.end {
                break;
            }
            if matches!(event.kind, Kind::BlockScalar)
                || source
                    .get(cursor..event.start)
                    .ok_or(UNSUPPORTED)?
                    .contains('#')
            {
                return Ok(true);
            }
            cursor = event.end;
        }
        Ok(false)
    }

    fn children(self) -> Result<Vec<Self>, String> {
        let mut rest = &self.0[1..self.0.len() - 1];
        let mut items = Vec::new();
        while !rest.is_empty() {
            items.push(Self::take(&mut rest)?);
        }
        Ok(items)
    }

    fn find<'b>(
        mut self,
        mut value: &'b mut Value,
        mut field: &str,
    ) -> Result<(Self, &'b mut Value), String> {
        let original = field;
        while !field.is_empty() {
            match self.first().kind {
                Kind::Map => {
                    let mut entries = &self.0[1..self.0.len() - 1];
                    loop {
                        if entries.is_empty() {
                            return Err(MISSING.into());
                        }
                        let key = Self::take(&mut entries)?;
                        let child = Self::take(&mut entries)?;
                        let Kind::Scalar(k) = &key.first().kind else {
                            return Err(UNSUPPORTED.into());
                        };
                        let Some(tail) = field.strip_prefix(field_path::key(k).as_ref()) else {
                            continue;
                        };
                        if tail.is_empty() || tail.starts_with(['.', '[']) {
                            value = value.get_mut(k).ok_or(MISSING)?;
                            self = child;
                            field = tail;
                            break;
                        }
                    }
                }
                Kind::List { .. } => {
                    let (n, tail) = field
                        .strip_prefix('[')
                        .and_then(|f| f.split_once(']'))
                        .ok_or(MISSING)?;
                    let index = n.parse::<usize>().map_err(|_| MISSING)?;
                    if index.to_string() != n || (!tail.is_empty() && !tail.starts_with(['.', '[']))
                    {
                        return Err(MISSING.into());
                    }
                    self = *self.children()?.get(index).ok_or(MISSING)?;
                    value = value.get_mut(index).ok_or(MISSING)?;
                    // A binding or literal named "include" is ordinary data.
                    // Only a member of a DSL step list can import steps.
                    if value.get("include").is_some()
                        && step_position(&original[..original.len() - tail.len()]).is_some()
                    {
                        return Err(
                            "select the original fragment instead of an include directive".into(),
                        );
                    }
                    field = tail;
                }
                _ => return Err(MISSING.into()),
            }
            if let Some(tail) = field.strip_prefix('.') {
                if tail.is_empty() || !matches!(self.first().kind, Kind::Map) {
                    return Err(MISSING.into());
                }
                field = tail;
            }
        }
        Ok((self, value))
    }
}

type Splice = (Range<usize>, String);

fn removable(source: &str, item: Node<'_>) -> Result<Range<usize>, String> {
    let range = item.span();
    if item.contains_comments_or_block_scalars(source)? {
        return Err("cannot remove a step containing comments or block scalars".into());
    }
    Ok(range)
}

fn inline_edit(
    source: &str,
    list: Node<'_>,
    items: &[Node<'_>],
    index: usize,
    insert: Option<String>,
) -> Result<Splice, String> {
    if let Some(step) = insert {
        let (at, text) = if let Some(next) = items.get(index) {
            (next.span().start, format!("{step}, "))
        } else if let Some(last) = items.last() {
            (last.span().end, format!(", {step}"))
        } else {
            (list.first().end, step)
        };
        return Ok((at..at, text));
    }
    let mut range = removable(source, items[index])?;
    let gap = if let Some(next) = items.get(index + 1) {
        let gap = range.end..next.span().start;
        range.end = gap.end;
        gap
    } else if index > 0 {
        let gap = items[index - 1].span().end..range.start;
        range.start = gap.start;
        gap
    } else {
        let gap = range.end..list.0.last().ok_or(UNSUPPORTED)?.start;
        if source
            .get(gap.clone())
            .ok_or(UNSUPPORTED)?
            .trim()
            .is_empty()
        {
            return Ok((range, String::new()));
        }
        range.end = gap.end;
        gap
    };
    if source.get(gap).ok_or(UNSUPPORTED)?.trim() != "," {
        return Err("cannot remove a step across a commented separator".into());
    }
    Ok((range, String::new()))
}

fn block_edit(
    source: &str,
    items: &[Node<'_>],
    index: usize,
    insert: Option<String>,
) -> Result<Splice, String> {
    let item = *items.get(index).or_else(|| items.last()).ok_or(MISSING)?;
    let span = item.span();
    let before = source.get(..span.start).ok_or(UNSUPPORTED)?;
    let line = before.rsplit('\n').next().unwrap_or_default();
    let indent = &line[..line.len() - line.trim_start_matches(' ').len()];
    if line.trim() != "-" {
        return Err("expected a block step starting on its own '- ' line".into());
    }
    let start = span.start - line.len();
    let tail = source.get(span.end..).ok_or(UNSUPPORTED)?;
    let end = span.end + tail.find('\n').map_or(tail.len(), |n| n + 1);
    let suffix = source[span.end..end].trim();
    if !suffix.is_empty() && !suffix.starts_with('#') {
        return Err(UNSUPPORTED.into());
    }
    if let Some(step) = insert {
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let at = if index < items.len() { start } else { end };
        if at == end && !source[..end].ends_with('\n') {
            return Ok((at..at, format!("{newline}{indent}- {step}")));
        }
        return Ok((at..at, format!("{indent}- {step}{newline}")));
    }
    removable(source, item)?;
    if items.len() == 1 {
        return Ok((start + indent.len()..span.end, "[]".into()));
    }
    if suffix.starts_with('#') {
        return Ok((start + indent.len()..span.end, String::new()));
    }
    Ok((start..end, String::new()))
}
