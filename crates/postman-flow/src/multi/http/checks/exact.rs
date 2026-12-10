//! Exact v2 JSON operands; ordinary serde_json and v1 parsing stay unchanged.
use super::*;

pub(super) fn select(
    path: &BoundedJsonPath,
    body: &RawValue,
) -> Result<Option<FlowValue>, &'static str> {
    let selected = path
        .select_raw(body)
        .map_err(|_| "JSONPath evaluation budget exhausted")?;
    let mut remaining = 100_000;
    let values = selected
        .into_iter()
        .map(|v| decode(v, 0, &mut remaining))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if path.is_multiple() {
        Some(FlowValue::new(FlowValueKind::Array(values)))
    } else {
        values.into_iter().next()
    })
}
fn decode(raw: &RawValue, depth: usize, remaining: &mut usize) -> Result<FlowValue, &'static str> {
    if depth > 64 || *remaining == 0 {
        return Err("JSON operand exceeds structural budget");
    }
    *remaining -= 1;
    let source = raw.get();
    Ok(match source.as_bytes().first() {
        Some(b'{') => {
            let fields: BTreeMap<String, &RawValue> =
                serde_json::from_str(source).map_err(|_| "invalid JSON object")?;
            FlowValue::new(FlowValueKind::Object(
                fields
                    .into_iter()
                    .map(|(k, v)| Ok((k, decode(v, depth + 1, remaining)?)))
                    .collect::<Result<_, &'static str>>()?,
            ))
        }
        Some(b'[') => {
            let values: Vec<&RawValue> =
                serde_json::from_str(source).map_err(|_| "invalid JSON array")?;
            FlowValue::new(FlowValueKind::Array(
                values
                    .into_iter()
                    .map(|v| decode(v, depth + 1, remaining))
                    .collect::<Result<_, &'static str>>()?,
            ))
        }
        Some(b'"' | b't' | b'f' | b'n') => {
            FlowValue::from_json(serde_json::from_str(source).map_err(|_| "invalid JSON scalar")?)
        }
        _ => ValueReference::Convert {
            value: Box::new(ValueReference::literal(FlowValue::from(source))),
            kind: core::ValueConversion::Decimal,
        }
        .constant_value()
        .ok_or("JSON number exceeds exact decimal budget")?,
    })
}
pub(super) fn matches(actual: &FlowValue, expected: &FlowValue) -> bool {
    match (actual.value(), expected.value()) {
        (
            FlowValueKind::Int(_) | FlowValueKind::Decimal(_),
            FlowValueKind::Int(_) | FlowValueKind::Decimal(_),
        ) => compare(actual, expected).is_ok_and(|v| v.is_eq()),
        (FlowValueKind::Array(a), FlowValueKind::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| matches(a, b))
        }
        (FlowValueKind::Object(a), FlowValueKind::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| matches(a, b)))
        }
        _ => actual.value() == expected.value(),
    }
}
