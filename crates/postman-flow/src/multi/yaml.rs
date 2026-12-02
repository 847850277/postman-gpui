use serde_json::Value;
use yaml_serde::Value as Yaml;

pub(super) const LIMIT: usize = 2 * 1024 * 1024;

pub(super) fn read(source: &str) -> Result<Value, String> {
    if source.len() > LIMIT {
        return Err("document exceeds 2 MiB".into());
    }
    if source.contains('!') {
        tags::validate(source)?;
    }
    // Value's mapping visitor rejects duplicate keys before any map can overwrite them.
    let root: Yaml = yaml_serde::from_str(source).map_err(|e| match e.location() {
        Some(pos) => format!(
            "invalid YAML at line {}, column {}",
            pos.line(),
            pos.column()
        ),
        None => "invalid YAML document".into(),
    })?;
    json(root, 0)
}

fn json(node: Yaml, depth: usize) -> Result<Value, String> {
    if depth > 96 {
        return Err("document exceeds 96 levels of nesting".into());
    }
    Ok(match node {
        Yaml::Tagged(_) => return Err("custom YAML tags are unsupported".into()),
        Yaml::Sequence(items) => Value::Array(
            items
                .into_iter()
                .map(|x| json(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Mapping(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| {
                    let Yaml::String(k) = k else {
                        return Err("mapping keys must be strings".to_owned());
                    };
                    Ok((k, json(v, depth + 1)?))
                })
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Number(n) if n.is_f64() && !n.as_f64().is_some_and(f64::is_finite) => {
            return Err("non-finite number".into())
        }
        scalar => serde_json::to_value(scalar).map_err(|_| "invalid scalar")?,
    })
}

#[allow(unsafe_code)]
mod tags;
