use super::*;

pub(super) fn serialize<S: Serializer>(path: &[ValuePathSegment], s: S) -> Result<S::Ok, S::Error> {
    path.iter()
        .map(|segment| match segment {
            ValuePathSegment::Key(key) => Value::String(key.clone()),
            ValuePathSegment::Index(index) => Value::from(*index),
        })
        .collect::<Vec<_>>()
        .serialize(s)
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<ValuePathSegment>, D::Error> {
    let value = Value::deserialize(d)?;
    let Value::Array(items) = value else {
        return Err(D::Error::custom("invalid get path"));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(ix, item)| match item {
            Value::String(key) => Ok(ValuePathSegment::Key(key)),
            Value::Number(number) => number
                .as_u64()
                .or_else(|| index(&number.to_string()))
                .map(ValuePathSegment::Index)
                .ok_or_else(|| D::Error::custom(format!("invalid get path at [{ix}]"))),
            _ => Err(D::Error::custom(format!("invalid get path at [{ix}]"))),
        })
        .collect()
}

/// Parse an integral decimal spelling without rounding or expanding its exponent.
/// The YAML reader calls this before the original scalar spelling is lost.
pub(in crate::multi) fn index(source: &str) -> Option<u64> {
    let negative = source.starts_with('-');
    let source = source.strip_prefix(['+', '-']).unwrap_or(source);
    let (mantissa, exponent) = source.split_once(['e', 'E']).unwrap_or((source, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    if negative {
        return None;
    }
    let significant = digits.trim_end_matches('0');
    let scale = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(fraction.len() as i64)?
        .checked_add((digits.len() - significant.len()) as i64)?;
    // A u64 needs at most 20 decimal digits. Bound work even for huge exponents.
    if !(0..=20).contains(&scale) || significant.len() + scale as usize > 20 {
        return None;
    }
    let mut value = significant.parse::<u64>().ok()?;
    for _ in 0..scale {
        value = value.checked_mul(10)?;
    }
    Some(value)
}
