//! Generate the fixture and the rendered path from the same bounded segment list.
use http_flow::protocol::JsonPath;
use serde_json::{json, Value};

const MAX_SEGMENTS: usize = 12;
const MAX_INDEX: usize = 7;

enum Segment<'a> {
    Key(&'a str),
    Index(usize),
}

fn generate(data: &[u8]) -> Option<(Vec<Segment<'_>>, Value)> {
    let mut fields = super::text(data, 256)?
        .trim_end_matches(['\n', '\r'])
        .split('/');
    let leaf = fields.next()?;
    let mut segments = Vec::new();
    for field in fields {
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

    let mut value = match leaf {
        "missing" if segments.is_empty() => return None,
        "null" | "missing" => Value::Null,
        "object" => json!({"id": 42}),
        s => Value::from(s),
    };
    for (depth, segment) in segments.iter().rev().enumerate() {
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
    Some((segments, value))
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
                let name = if *key == "other" { "extra" } else { "other" };
                let object = current.as_object_mut().unwrap();
                assert!(object.insert(name.into(), Value::Bool(true)).is_none());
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

pub fn json_path_differential(data: &[u8]) {
    let Some((segments, root)) = generate(data) else {
        return;
    };
    let source = render(&segments);
    let expected = traverse(&root, &segments)
        .ok_or_else(|| format!("JSONPath '{source}' did not resolve in the response"));
    let path = JsonPath::compile(&source).unwrap_or_else(|error| {
        panic!(
            "path={source:?} fixture={root} expected={expected:?} observed=compile error {error}"
        )
    });
    let check = |fixture: &Value, transformation: &str| {
        let observed = path.resolve(fixture);
        assert!(
            expected == observed,
            "path={source:?} original={root} transformation={transformation} \
             fixture={fixture} expected={expected:?} observed={observed:?}"
        );
    };
    check(&root, "original");
    let mut changed = root.clone();
    if add_sibling(&mut changed, &segments) {
        check(&changed, "add sibling");
    }
}

#[cfg(test)]
mod tests;
