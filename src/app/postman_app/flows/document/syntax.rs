//! Source ranges, not a second DSL parser. Untouched YAML (including unknown tags,
//! comments, anchors and formatting) remains byte-for-byte identical.
use libyaml_rs as sys;
use std::{collections::HashMap, mem::MaybeUninit, ops::Range, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    pub range: Range<usize>,
    pub kind: Kind,
    /// The owning block sequence entry starts at its dash, which may precede
    /// the value on a separate line. Keep this distinct from the value range.
    pub sequence_entry: Option<usize>,
    anchored: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Scalar(String),
    Map(Vec<(Node, Node)>, bool),
    Seq(Vec<Node>, bool),
    Alias(Option<Arc<Node>>),
}
impl Node {
    /// Resolve for reading only; the alias node keeps its own source range.
    pub fn resolved(&self) -> &Node {
        let mut node = self;
        for _ in 0..96 {
            match &node.kind {
                Kind::Alias(Some(target)) => node = target,
                _ => break,
            }
        }
        node
    }
    pub fn is_shared(&self) -> bool {
        self.anchored || matches!(self.kind, Kind::Alias(_))
    }
    pub fn is_sequence(&self) -> bool {
        matches!(self.resolved().kind, Kind::Seq(..))
    }
    pub fn has_anchor(&self) -> bool {
        self.is_shared()
            || match &self.kind {
                Kind::Map(v, _) => v.iter().any(|(k, v)| k.has_anchor() || v.has_anchor()),
                Kind::Seq(v, _) => v.iter().any(Self::has_anchor),
                _ => false,
            }
    }
    pub fn text(&self) -> Option<&str> {
        match &self.resolved().kind {
            Kind::Scalar(s) => Some(s),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.resolved().kind {
            Kind::Map(fields, _) => fields
                .iter()
                .find(|(k, _)| k.text() == Some(key))
                .map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn items(&self) -> &[Node] {
        match &self.resolved().kind {
            Kind::Seq(items, _) => items,
            _ => &[],
        }
    }
    pub fn field(&self, key: &str) -> &str {
        self.get(key).and_then(Self::text).unwrap_or("")
    }
    pub fn replace(
        &self,
        source: &str,
        key: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<String, String> {
        if self.is_shared() {
            return Err(
                "Edit anchored values in the source YAML file to preserve shared references."
                    .into(),
            );
        }
        let Kind::Map(fields, flow) = &self.kind else {
            return Err("Expected a YAML mapping.".into());
        };
        let encoded = value
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| "Cannot encode field.")?;
        let (range, replacement) =
            if let Some(ix) = fields.iter().position(|(k, _)| k.text() == Some(key)) {
                let (k, v) = &fields[ix];
                if v.has_anchor() || (value.is_none() && k.has_anchor()) {
                    return Err(
                    "Edit anchored values in the source YAML file to preserve shared references."
                        .into(),
                );
                }
                if let Some(mut encoded) = encoded {
                    let old = &source[v.range.clone()];
                    let end = v.range.start + old.trim_end().len();
                    if v.range.is_empty() && source[..v.range.start].ends_with(':') {
                        encoded.insert(0, ' ');
                    }
                    (v.range.start..end, encoded)
                } else if *flow {
                    if let Some((next, _)) = fields.get(ix + 1) {
                        (
                            k.range.start..next.range.start,
                            without_separator(&source[v.range.end..next.range.start]),
                        )
                    } else {
                        let start = ix
                            .checked_sub(1)
                            .map_or(k.range.start, |previous| fields[previous].1.range.end);
                        (
                            start..v.range.end,
                            without_separator(&source[start..k.range.start]),
                        )
                    }
                } else {
                    let start = entry_start(source, k.range.start);
                    let line = line_start(source, start);
                    let end = line_end(source, v.range.end);
                    if source[line..start].trim().is_empty() {
                        (line..end, String::new())
                    } else {
                        // A compact sequence mapping still needs its dash and
                        // a line break before the remaining entries/comments.
                        (start..end, "\n".into())
                    }
                }
            } else if let Some(encoded) = encoded {
                if *flow {
                    let at = self.range.start + 1;
                    (
                        at..at,
                        format!(
                            "{}: {encoded}{}",
                            serde_json::to_string(key).unwrap(),
                            if fields.is_empty() { "" } else { ", " }
                        ),
                    )
                } else {
                    let at = fields.first().map_or(self.range.start, |(k, _)| {
                        entry_start(source, k.range.start)
                    });
                    let line = source[..at].rfind('\n').map_or(0, |i| i + 1);
                    let indent = " ".repeat(source[line..at].chars().count());
                    (at..at, format!("{key}: {encoded}\n{indent}"))
                }
            } else {
                return Ok(source.into());
            };
        let mut output = source.to_owned();
        output.replace_range(range, &replacement);
        if output.len() > 2 * 1024 * 1024 {
            return Err("Flow YAML exceeds 2 MiB.".into());
        }
        Ok(output)
    }
}

// Gaps between flow-style entries contain only separators, whitespace and
// comments. Keep those comments when their adjacent input is removed.
pub(super) fn without_separator(gap: &str) -> String {
    if !gap.contains('#') {
        return String::new();
    }
    let mut comment = false;
    for (at, ch) in gap.char_indices() {
        match ch {
            '\n' | '\r' => comment = false,
            '#' => comment = true,
            ',' if !comment => return format!("{}{}", &gap[..at], &gap[at + 1..]),
            _ => {}
        }
    }
    gap.to_owned()
}

pub(super) fn line_start(source: &str, at: usize) -> usize {
    source[..at].rfind('\n').map_or(0, |i| i + 1)
}

pub(super) fn line_end(source: &str, at: usize) -> usize {
    if at > 0 && source[..at].ends_with('\n') {
        at
    } else {
        source[at..].find('\n').map_or(source.len(), |i| at + i + 1)
    }
}

fn entry_start(source: &str, at: usize) -> usize {
    let line = line_start(source, at);
    let prefix = source[line..at].trim_end();
    if prefix.ends_with('?') {
        line + prefix.len() - 1
    } else {
        at
    }
}

fn block_sequence_entry(source: &str, start: usize, end: usize) -> Result<usize, String> {
    let mut comment = false;
    let mut entry = None;
    // Between values the parser has consumed only whitespace, comments and a
    // block-entry token. Ignore dashes in comments when locating that token.
    let gap = source
        .get(start..end)
        .ok_or("Invalid YAML sequence range.")?;
    for (offset, ch) in gap.char_indices() {
        match ch {
            '\n' | '\r' => comment = false,
            '#' => comment = true,
            '-' if !comment
                && gap[offset + 1..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace) =>
            {
                entry = Some(start + offset);
            }
            _ => {}
        }
    }
    entry.ok_or_else(|| "Cannot locate YAML sequence entry.".into())
}

enum Event {
    Anchor(String),
    Scalar(String, Range<usize>),
    Map(Range<usize>, bool),
    Seq(Range<usize>, bool),
    End(usize),
    Alias(String, Range<usize>),
}

pub(super) fn parse(source: &str) -> Result<Node, String> {
    if source.len() > 2 * 1024 * 1024 {
        return Err("Flow YAML exceeds 2 MiB.".into());
    }
    let events = events(source)?;
    fn node(
        source: &str,
        events: &mut std::slice::Iter<'_, Event>,
        depth: usize,
        anchors: &mut HashMap<String, (usize, Option<Arc<Node>>)>,
    ) -> Result<Node, String> {
        if depth > 96 {
            return Err("Flow YAML exceeds 96 nesting levels.".into());
        }
        let anchor = if let Some(Event::Anchor(name)) = events.as_slice().first() {
            events.next();
            Some(name.clone())
        } else {
            None
        };
        // An anchor being redefined cannot resolve a recursive alias through
        // its previous definition. Recursive/unresolved aliases stay opaque.
        let declaration = events.len();
        if let Some(name) = &anchor {
            anchors.insert(name.clone(), (declaration, None));
        }
        let (mut range, kind, block) = match events.next().ok_or("Incomplete YAML document.")? {
            Event::Scalar(s, range) => (range.clone(), Kind::Scalar(s.clone()), false),
            Event::Alias(name, range) => (
                range.clone(),
                Kind::Alias(anchors.get(name).and_then(|(_, target)| target.clone())),
                false,
            ),
            Event::Map(range, flow) => (range.clone(), Kind::Map(Vec::new(), *flow), !flow),
            Event::Seq(range, flow) => (range.clone(), Kind::Seq(Vec::new(), *flow), !flow),
            Event::End(_) => return Err("Unexpected YAML collection end.".into()),
            Event::Anchor(_) => return Err("Unexpected YAML anchor.".into()),
        };
        let mut kind = kind;
        if matches!(kind, Kind::Map(..) | Kind::Seq(..)) {
            loop {
                if let Some(Event::End(end)) = events.as_slice().first() {
                    // A block-end mark points after intervening comments/indentation.
                    // Those bytes belong to the surrounding source, not the edited value.
                    range.end = if block {
                        match &kind {
                            Kind::Map(v, _) => v.last().map_or(*end, |(_, v)| v.range.end),
                            Kind::Seq(v, _) => v.last().map_or(*end, |v| v.range.end),
                            _ => *end,
                        }
                    } else {
                        *end
                    };
                    events.next();
                    break;
                }
                let mut child = node(source, events, depth + 1, anchors)?;
                match &mut kind {
                    Kind::Map(fields, _) => {
                        fields.push((child, node(source, events, depth + 1, anchors)?))
                    }
                    Kind::Seq(items, _) => {
                        if block {
                            let start = items.last().map_or(range.start, |n| n.range.end);
                            child.sequence_entry =
                                Some(block_sequence_entry(source, start, child.range.start)?);
                        }
                        items.push(child);
                    }
                    _ => unreachable!(),
                }
            }
        }
        let node = Node {
            range,
            kind,
            sequence_entry: None,
            anchored: anchor.is_some(),
        };
        if let Some(anchor) = anchor {
            if let Some((current, target)) = anchors.get_mut(&anchor) {
                // A nested declaration with the same name wins even when its
                // enclosing collection completes later.
                if *current == declaration {
                    *target = Some(Arc::new(node.clone()));
                }
            }
        }
        Ok(node)
    }
    let mut iter = events.iter();
    let root = node(source, &mut iter, 0, &mut HashMap::new())?;
    if iter.next().is_some() {
        return Err("Open one YAML document at a time.".into());
    }
    Ok(root)
}

// The underlying yaml_serde parser is also used by the shared aggregator. This
// narrow FFI adapter copies event data before freeing it and exposes no pointers.
#[allow(unsafe_code)]
fn events(source: &str) -> Result<Vec<Event>, String> {
    struct Parser(*mut sys::yaml_parser_t);
    impl Drop for Parser {
        fn drop(&mut self) {
            unsafe { sys::yaml_parser_delete(self.0) }
        }
    }
    // libyaml consumes the leading BOM before it starts counting UTF-8 bytes.
    let offset = if source.starts_with('\u{feff}') { 3 } else { 0 };
    let mut storage = MaybeUninit::<sys::yaml_parser_t>::uninit();
    // SAFETY: parser storage and input outlive Parser; only the active event union
    // member is read, and every successfully initialized event is deleted once.
    unsafe {
        if sys::yaml_parser_initialize(storage.as_mut_ptr()).fail {
            return Err("Cannot initialize YAML parser.".into());
        }
        let parser = Parser(storage.as_mut_ptr());
        sys::yaml_parser_set_input_string(parser.0, source.as_ptr(), source.len() as u64);
        let mut output = Vec::new();
        loop {
            let mut slot = MaybeUninit::<sys::yaml_event_t>::uninit();
            if sys::yaml_parser_parse(parser.0, slot.as_mut_ptr()).fail {
                return Err("Invalid YAML syntax. Correct the file and open it again.".into());
            }
            let e = slot.assume_init_mut();
            let range = offset + e.start_mark.index as usize..offset + e.end_mark.index as usize;
            if source.get(range.clone()).is_none() {
                sys::yaml_event_delete(e);
                return Err("Invalid YAML source range.".into());
            }
            let done = e.type_ == sys::YAML_STREAM_END_EVENT;
            let anchor = match e.type_ {
                sys::YAML_SCALAR_EVENT => e.data.scalar.anchor,
                sys::YAML_MAPPING_START_EVENT => e.data.mapping_start.anchor,
                sys::YAML_SEQUENCE_START_EVENT => e.data.sequence_start.anchor,
                _ => std::ptr::null_mut(),
            };
            if !anchor.is_null() {
                output.push(Event::Anchor(
                    std::ffi::CStr::from_ptr(anchor.cast())
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
            let event = match e.type_ {
                sys::YAML_SCALAR_EVENT => Some(Event::Scalar(
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        e.data.scalar.value,
                        e.data.scalar.length as usize,
                    ))
                    .into_owned(),
                    range,
                )),
                sys::YAML_MAPPING_START_EVENT => Some(Event::Map(
                    range,
                    e.data.mapping_start.style == sys::YAML_FLOW_MAPPING_STYLE,
                )),
                sys::YAML_SEQUENCE_START_EVENT => Some(Event::Seq(
                    range,
                    e.data.sequence_start.style == sys::YAML_FLOW_SEQUENCE_STYLE,
                )),
                sys::YAML_MAPPING_END_EVENT | sys::YAML_SEQUENCE_END_EVENT => {
                    Some(Event::End(range.end))
                }
                sys::YAML_ALIAS_EVENT => Some(Event::Alias(
                    std::ffi::CStr::from_ptr(e.data.alias.anchor.cast())
                        .to_string_lossy()
                        .into_owned(),
                    range,
                )),
                _ => None,
            };
            sys::yaml_event_delete(e);
            if let Some(event) = event {
                output.push(event);
            }
            if done {
                return Ok(output);
            }
        }
    }
}
