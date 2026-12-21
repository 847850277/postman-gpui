//! Generate the fixture and the rendered path from the same bounded segment list.
use http_flow::protocol::JsonPath;
use serde_json::{json, map::Entry, Value};

const MAX_SEGMENTS: usize = 12;
const MAX_INDEX: usize = 7;

enum Segment<'a> {
    Key(&'a str),
    Index(usize),
}

fn generate(data: &[u8]) -> Option<(&str, Vec<Segment<'_>>, Value)> {
    let input = super::text(data, 256)?;
    let mut fields = input.trim_end_matches(['\n', '\r']).split('/');
    let leaf = fields.next()?;
    let mut segments = Vec::new();
    let mut prefix_len = None;
    for field in fields {
        // A single "//" starts a query-only suffix. Both parts count
        // toward the path limit, but only the prefix wraps the leaf.
        if field.is_empty() && prefix_len.is_none() {
            prefix_len = Some(segments.len());
            continue;
        }
        if segments.len() == MAX_SEGMENTS {
            return None;
        }
        segments.push(if let Some(index) = field.strip_prefix('#') {
            if !index.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let index = index.parse::<usize>().ok()?;
            if index > MAX_INDEX {
                return None;
            }
            Segment::Index(index)
        } else {
            if field.is_empty() || field.contains(['.', '[', ']', '*', '?']) {
                return None;
            }
            Segment::Key(field)
        });
    }

    if prefix_len == Some(segments.len()) {
        return None;
    }
    let prefix = &segments[..prefix_len.unwrap_or(segments.len())];
    let mut value = match leaf {
        "missing" if prefix.is_empty() => return None,
        "null" | "missing" => Value::Null,
        "object" => json!({"id": 42}),
        "array" => json!(["a"]),
        "numeric_object" => json!({"0": "a"}),
        s => Value::from(s),
    };
    for (depth, segment) in prefix.iter().rev().enumerate() {
        let missing = leaf == "missing" && depth == 0;
        value = match segment {
            Segment::Key(key) => {
                let mut object = serde_json::Map::new();
                if !missing {
                    object.insert((*key).into(), value);
                }
                Value::Object(object)
            }
            Segment::Index(index) => {
                let mut items: Vec<_> = (0..*index).map(Value::from).collect();
                if !missing {
                    items.push(value);
                    items.push(Value::Bool(false));
                }
                Value::Array(items)
            }
        };
    }
    Some((input, segments, value))
}

fn render(segments: &[Segment]) -> String {
    // Each "/key" or "/#n" takes at least as many bytes as its rendered
    // segment. Only the leading '$' can grow the 256-byte input.
    let mut source = String::from("$");
    for segment in segments {
        match segment {
            Segment::Key(key) => {
                source.push('.');
                source.push_str(key);
            }
            Segment::Index(index) => source.push_str(&format!("[{index}]")),
        }
    }
    source
}

fn traverse<'a>(root: &'a Value, segments: &[Segment]) -> Option<&'a Value> {
    segments
        .iter()
        .try_fold(root, |value, segment| match segment {
            Segment::Key(key) => value.get(*key),
            Segment::Index(index) => value.get(*index),
        })
}

// Change only an object on the path, never the selected value. The
// requested key must stay absent even when the query is a miss.
fn add_sibling(root: &mut Value, segments: &[Segment]) -> bool {
    let mut current = root;
    for segment in segments {
        match segment {
            Segment::Key(key) => {
                let Some(object) = current.as_object_mut() else {
                    return false;
                };
                let name = if *key == "other" { "extra" } else { "other" };
                let Entry::Vacant(sibling) = object.entry(name) else {
                    return false;
                };
                sibling.insert(Value::Bool(true));
                return true;
            }
            Segment::Index(index) => {
                let Some(item) = current.get_mut(*index) else {
                    return false;
                };
                current = item;
            }
        }
    }
    false
}

fn compile(
    input: &str,
    source: &str,
    fixture: &Value,
    expected: &Result<&Value, String>,
) -> JsonPath {
    JsonPath::compile(source).unwrap_or_else(|error| {
        panic!(
            "input={input:?} path={source:?} fixture={fixture} \
             expected={expected:?} observed=compile error {error}"
        )
    })
}

fn check(
    data: &[u8],
    mut resolve: impl for<'a> FnMut(&JsonPath, &'a Value) -> Result<&'a Value, String>,
) {
    let Some((input, segments, root)) = generate(data) else {
        return;
    };
    let source = render(&segments);
    let expected = traverse(&root, &segments)
        .ok_or_else(|| format!("JSONPath '{source}' did not resolve in the response"));
    let path = compile(input, &source, &root, &expected);
    let mut compare = |fixture: &Value, transformation: &str| {
        let observed = resolve(&path, fixture);
        assert!(
            expected == observed,
            "path={source:?} original={root} transformation={transformation} \
             fixture={fixture} expected={expected:?} observed={observed:?} input={input:?}"
        );
    };
    compare(&root, "original");
    let mut changed = root.clone();
    if add_sibling(&mut changed, &segments) {
        compare(&changed, "add sibling");
    }
}

pub fn json_path_differential(data: &[u8]) {
    check(data, JsonPath::resolve);
}

#[cfg(test)]
mod tests;
