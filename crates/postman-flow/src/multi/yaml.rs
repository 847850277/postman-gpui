use super::{
    diagnostic::{diagnostic, safe_id},
    FlowDiagnosticLocation as Location, FlowProblem,
};
use serde_json::Value;
use yaml_serde::Value as Yaml;

pub(crate) const LIMIT: usize = 2 * 1024 * 1024;
const MAX_DEPTH: usize = 96;

pub(crate) fn validate_version(tree: &Value, source: &str) -> Result<(), FlowProblem> {
    if tree.get("schema_version").and_then(Value::as_u64) == Some(2) {
        return Ok(());
    }
    let mut error = super::FlowDiagnostic::unsupported_version();
    if let Some((line, column)) = tags::scan(source)
        .ok()
        .flatten()
        .or_else(|| json::version_location(source))
    {
        error.location.line = Some(line);
        error.location.column = Some(column);
    }
    Err(error.into())
}

pub(crate) fn read(source: &str) -> Result<Value, FlowProblem> {
    let at = Location::at("$");
    if source.len() > LIMIT {
        return Err(at
            .error(
                "DocumentTooLarge",
                "Document exceeds 2 MiB",
                "Reduce the document size.",
            )
            .into());
    }
    // JSON is also a supported document format. In particular, JSON surrogate
    // pairs must be decoded by serde_json, rather than libyaml's string reader.
    if serde_json::from_str::<&serde_json::value::RawValue>(source).is_ok() {
        return read_json(source);
    }
    // Value's mapping visitor rejects duplicates before a map can overwrite them.
    let root: Yaml = yaml_serde::from_str(source).map_err(|e| {
        let mut at = at.clone();
        if let Some(pos) = e.location() {
            at.line = Some(pos.line());
            at.column = Some(pos.column());
        }
        let reason = e.to_string();
        if reason.contains("duplicate") && reason.contains("key") {
            at.error(
                "DuplicateKey",
                "Duplicate YAML mapping key",
                "Define each property only once.",
            )
        } else if reason.contains("recursion limit") {
            too_deep(&at)
        } else {
            diagnostic("Syntax", &at)
        }
    })?;
    if source.contains('!') && tags::scan(source).is_err() {
        return Err(tag_error(&at).into());
    }
    let mut value = json(root, 0, &at)?;
    if value
        .get("schema_version")
        .is_none_or(|v| v.as_u64() == Some(2))
    {
        get_paths::normalize(source, &mut value)?;
    }
    Ok(value)
}

fn too_deep(at: &Location) -> super::FlowDiagnostic {
    at.error(
        "NestingLimit",
        "Document exceeds 96 levels of nesting",
        "Reduce nested collections or expressions.",
    )
}

// Lossless typed defaults can have more layers than their source literals.
// Check the expanded tree before passing it to the recursive YAML writer.
pub(super) fn check_output_depth(value: &Value, depth: usize) -> Result<(), FlowProblem> {
    if depth > MAX_DEPTH {
        return Err(too_deep(&Location::at("$")).into());
    }
    let child = |v| check_output_depth(v, depth + 1);
    match value {
        Value::Array(items) => items.iter().try_for_each(child),
        Value::Object(fields) => fields.values().try_for_each(child),
        _ => Ok(()),
    }
}

fn tag_error(at: &Location) -> super::FlowDiagnostic {
    at.error(
        "YamlTag",
        "Custom YAML tags are unsupported",
        "Use ordinary YAML values and explicit expression objects.",
    )
}
fn json(node: Yaml, depth: usize, at: &Location) -> Result<Value, FlowProblem> {
    if depth > MAX_DEPTH {
        return Err(too_deep(at).into());
    }
    Ok(match node {
        Yaml::Tagged(_) => return Err(tag_error(at).into()),
        Yaml::Sequence(items) => Value::Array(
            items
                .into_iter()
                .enumerate()
                .map(|(i, x)| json(x, depth + 1, &at.child(&format!("[{i}]"))))
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Mapping(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, v)| {
                    let Yaml::String(k) = key else {
                        return Err(at
                            .error(
                                "NonStringKey",
                                "Mapping key is not a string",
                                "Use quoted string keys.",
                            )
                            .into());
                    };
                    let child = at.child(safe_id(&k).as_deref().unwrap_or("[key]"));
                    Ok((k, json(v, depth + 1, &child)?))
                })
                .collect::<Result<_, FlowProblem>>()?,
        ),
        Yaml::Number(n) if n.is_f64() && !n.as_f64().is_some_and(f64::is_finite) => {
            return Err(at
                .error(
                    "NonFiniteNumber",
                    "Non-finite number",
                    "Use a finite JSON number or quote text.",
                )
                .into())
        }
        scalar => serde_json::to_value(scalar).map_err(|_| diagnostic("Schema", at))?,
    })
}

mod get_paths;
mod json;
pub(crate) use json::{read as read_json, read_value};
#[allow(unsafe_code)]
mod tags;
