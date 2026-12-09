use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueConversion {
    String,
    Int,
    Decimal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlEncoding {
    Component,
    Form,
}

fn bounded_decimal(value: &BigDecimal) -> Result<(), String> {
    let (coefficient, scale) = value.as_bigint_and_exponent();
    if scale.unsigned_abs() > 4096
        || coefficient.bits() > 16384
        || coefficient.to_string().trim_start_matches('-').len() > 4096
    {
        Err("conversion exceeds Decimal digit or scale budget".into())
    } else {
        Ok(())
    }
}
fn decimal_text(text: &str) -> Result<BigDecimal, String> {
    if text.len() > 4096 {
        return Err("conversion input exceeds 4096 bytes".into());
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let mut parts = unsigned.split(['e', 'E']);
    let mantissa = parts.next().unwrap_or_default();
    if let Some(exponent) = parts.next() {
        let exponent = exponent
            .parse::<i32>()
            .map_err(|_| "invalid Decimal exponent")?;
        if exponent.unsigned_abs() > 4096 {
            return Err("conversion exponent exceeds budget".into());
        }
    }
    if parts.next().is_some() {
        return Err("invalid Decimal text".into());
    }
    let mut digits = 0;
    let mut dot = false;
    for b in mantissa.bytes() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'.' && !dot {
            dot = true;
        } else {
            return Err("invalid Decimal text".into());
        }
    }
    if digits == 0 {
        return Err("invalid Decimal text".into());
    }
    let value = text
        .parse::<BigDecimal>()
        .map_err(|_| "invalid Decimal text")?;
    bounded_decimal(&value)?;
    Ok(value)
}
pub(super) fn convert(value: FlowValue, kind: ValueConversion) -> Result<FlowValue, String> {
    if let FlowValueKind::String(s) = value.value() {
        if s.len() > 4096 {
            return Err("conversion input exceeds 4096 bytes".into());
        }
    }
    if let FlowValueKind::Decimal(v) = value.value() {
        bounded_decimal(v)?;
    }
    let converted = match kind {
        ValueConversion::String => FlowValue::from(match value.value() {
            FlowValueKind::String(s) => s.clone(),
            FlowValueKind::Int(v) => v.to_string(),
            FlowValueKind::Decimal(v) => v.to_string(),
            FlowValueKind::Bool(v) => v.to_string(),
            _ => return Err("to_string requires String, Int, Decimal, or Bool".into()),
        }),
        ValueConversion::Int => FlowValue::from(match value.value() {
            FlowValueKind::Int(v) => *v,
            FlowValueKind::String(s) => {
                let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("to_int requires signed decimal integer text".into());
                }
                s.parse::<i128>().map_err(|_| "to_int exceeds i128 range")?
            }
            FlowValueKind::Decimal(v) if v.is_integer() => v
                .with_scale(0)
                .as_bigint_and_exponent()
                .0
                .to_string()
                .parse::<i128>()
                .map_err(|_| "to_int exceeds i128 range")?,
            _ => return Err("to_int requires integral Decimal, Int, or integer text".into()),
        }),
        ValueConversion::Decimal => FlowValue::from(match value.value() {
            FlowValueKind::Int(v) => BigDecimal::from(*v),
            FlowValueKind::Decimal(v) => v.clone(),
            FlowValueKind::String(s) => decimal_text(s)?,
            _ => return Err("to_decimal requires Int, Decimal, or decimal text".into()),
        }),
    };
    if matches!(converted.value(),FlowValueKind::String(s) if s.len()>8194) {
        return Err("conversion result exceeds 8194 bytes".into());
    }
    Ok(converted.taint(value.is_sensitive()))
}
pub(super) fn encode(value: FlowValue, mode: UrlEncoding) -> Result<FlowValue, String> {
    let FlowValueKind::String(text) = value.value() else {
        return Err("url_encode requires String; use an explicit conversion".into());
    };
    if text.len() > 1_048_576 {
        return Err("url_encode exceeds 1 MiB input budget".into());
    }
    let mut encoded = String::with_capacity(text.len());
    const HEX: &[u8] = b"0123456789ABCDEF";
    for b in text.bytes() {
        if b.is_ascii_alphanumeric()
            || b"-._".contains(&b)
            || (mode == UrlEncoding::Component && b == b'~')
            || (mode == UrlEncoding::Form && b == b'*')
        {
            encoded.push(b as char);
        } else if mode == UrlEncoding::Form && b == b' ' {
            encoded.push('+');
        } else {
            encoded.push('%');
            encoded.push(HEX[(b >> 4) as usize] as char);
            encoded.push(HEX[(b & 15) as usize] as char);
        }
    }
    Ok(FlowValue::from(encoded).taint(value.is_sensitive()))
}
