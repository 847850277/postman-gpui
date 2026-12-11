use serde_json::Value;

// Undo only the editor bundle's namespacing. Its root supplies $schema; callers
// restore the standalone $id, which is deliberately absent from bundled branches.
pub fn standalone(union: &Value, version: usize) -> Value {
    let prefix = format!("v{version}_");
    let mut branch = union["oneOf"][version - 1].clone();
    branch["$defs"] = Value::Object(
        union["$defs"]
            .as_object()
            .unwrap()
            .iter()
            .filter_map(|(name, value)| {
                name.strip_prefix(&prefix)
                    .map(|name| (name.to_owned(), value.clone()))
            })
            .collect(),
    );
    restore_refs(&mut branch, &format!("#/$defs/{prefix}"));
    branch["$schema"] = union["$schema"].clone();
    branch
}

fn restore_refs(value: &mut Value, prefix: &str) {
    match value {
        Value::Object(fields) => {
            if let Some(reference) = fields.get_mut("$ref") {
                let name = reference
                    .as_str()
                    .unwrap()
                    .strip_prefix(prefix)
                    .expect("reference must stay within its version namespace");
                *reference = Value::String(format!("#/$defs/{name}"));
            }
            fields
                .values_mut()
                .for_each(|value| restore_refs(value, prefix));
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|value| restore_refs(value, prefix)),
        _ => (),
    }
}
