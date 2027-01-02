use super::{DecisionResult, FlowValue, FlowValueKind, Operator, Resolver, ValueReference};

/// A static, typed path segment. Keys are never interpreted as path syntax;
/// numeric strings remain keys, while indices address arrays only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValuePathSegment {
    Key(String),
    Index(u64),
}

pub(super) fn evaluate(
    source: &FlowValue,
    path: &[ValuePathSegment],
    default: Option<&ValueReference>,
    context: &dyn Resolver,
) -> Result<FlowValue, String> {
    let mut current = source;
    let mut sensitive = source.is_sensitive();
    let mut location = String::from("$");
    for (ix, segment) in path.iter().enumerate() {
        if let Some(budget) = context.budget() {
            budget
                .evaluation_operations(1)
                .map_err(|e| format!("get.path[{ix}]: {e}"))?;
        }
        let (next, missing) = match segment {
            ValuePathSegment::Key(key) => {
                location.push_str(&format!("[\"{}\"]", diagnostic_key(key)));
                let FlowValueKind::Object(fields) = current.value() else {
                    return Err(type_error(ix, &location, "Object", current.value()));
                };
                (fields.get(key), "missing object key")
            }
            ValuePathSegment::Index(index) => {
                location.push_str(&format!("[{index}]"));
                let FlowValueKind::Array(items) = current.value() else {
                    return Err(type_error(ix, &location, "Array", current.value()));
                };
                (
                    usize::try_from(*index).ok().and_then(|i| items.get(i)),
                    "array index out of bounds",
                )
            }
        };
        current = match next {
            Some(value) => value,
            None => {
                return match default {
                    Some(default) => {
                        context.fallback(Operator::Get, DecisionResult::Default);
                        default
                            .evaluate(context)
                            .map(|value| value.taint(sensitive))
                            .map_err(|e| format!("get.default (path {location}): {e}"))
                    }
                    None => Err(format!("get.path[{ix}] ({location}): {missing}")),
                };
            }
        };
        sensitive |= current.is_sensitive();
    }
    if default.is_some() {
        context.fallback(Operator::Get, DecisionResult::Found);
    }
    Ok(current.clone().taint(sensitive))
}

// Describe authored field names, never runtime values or arbitrary source text.
pub(super) fn diagnostic_key(key: &str) -> &str {
    if key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-. /".contains(&b))
    {
        key
    } else {
        "[key]"
    }
}

fn type_error(ix: usize, path: &str, expected: &str, actual: &FlowValueKind) -> String {
    let actual = super::type_name(actual);
    format!("get.path[{ix}] ({path}): expected {expected}, got {actual}")
}
