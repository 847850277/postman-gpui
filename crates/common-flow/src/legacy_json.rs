//! Explicit JSON v1 comparison semantics, separate from typed Decimal semantics.
use bigdecimal::BigDecimal;
use serde_json::Value;

pub(crate) fn values_equal(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => compare_numbers(a, b).is_eq(),
        (Value::Number(n), Value::String(s)) | (Value::String(s), Value::Number(n)) => {
            parse_condition_number(s).is_some_and(|parsed| condition_decimal(n) == parsed)
        }
        (Value::Bool(b), Value::String(s)) | (Value::String(s), Value::Bool(b)) => {
            if let Ok(parsed) = s.parse::<bool>() {
                return parsed == *b;
            }
            false
        }
        _ => false,
    }
}

pub(crate) fn compare_values(a: &Value, b: &Value) -> Result<std::cmp::Ordering, String> {
    match (a, b) {
        (Value::Number(n1), Value::Number(n2)) => Ok(compare_numbers(n1, n2)),
        (Value::String(s1), Value::String(s2)) => {
            if let (Some(n1), Some(n2)) = (parse_condition_number(s1), parse_condition_number(s2)) {
                Ok(n1.cmp(&n2))
            } else {
                Ok(s1.cmp(s2))
            }
        }
        (Value::Number(n), Value::String(s)) => {
            let parsed =
                parse_condition_number(s).ok_or("cannot compare non-numeric string to number")?;
            Ok(condition_decimal(n).cmp(&parsed))
        }
        (Value::String(s), Value::Number(n)) => {
            let parsed =
                parse_condition_number(s).ok_or("cannot compare non-numeric string to number")?;
            Ok(parsed.cmp(&condition_decimal(n)))
        }
        _ => Err(format!(
            "cannot compare values of types {} and {}",
            json_type_name(a),
            json_type_name(b)
        )),
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn parse_condition_number(text: &str) -> Option<BigDecimal> {
    // Keep decimal/scientific notation syntax; BigDecimal also accepts underscores,
    // which would unexpectedly turn ordinary string ordering into numeric ordering.
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let mantissa = if let Some((mantissa, exponent)) = unsigned.split_once(['e', 'E']) {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        if exponent.is_empty() || !exponent.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        mantissa
    } else {
        unsigned
    };
    let mut digits = 0;
    let mut dots = 0;
    for byte in mantissa.bytes() {
        if byte.is_ascii_digit() {
            digits += 1;
        } else if byte == b'.' {
            dots += 1;
        } else {
            return None;
        }
    }
    if digits == 0 || dots > 1 {
        return None;
    }
    text.parse().ok()
}

fn condition_decimal(number: &serde_json::Number) -> BigDecimal {
    // JSON integers remain exact. For existing floats, use their serialized decimal
    // representation instead of introducing the binary expansion of an f64.
    number.to_string().parse().expect("finite JSON number")
}

fn compare_numbers(a: &serde_json::Number, b: &serde_json::Number) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn integer(n: &serde_json::Number) -> Option<i128> {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    }
    // Compare the integer to the float's integral and fractional parts without
    // rounding the integer to f64 (which loses bits above 2^53).
    fn integer_float(i: i128, f: f64) -> Ordering {
        if f >= 2_f64.powi(127) {
            return Ordering::Less;
        }
        if f < -2_f64.powi(127) {
            return Ordering::Greater;
        }
        i.cmp(&(f as i128))
            .then_with(|| 0.0_f64.partial_cmp(&f.fract()).expect("finite JSON number"))
    }
    match (integer(a), integer(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(a), None) => integer_float(a, b.as_f64().unwrap()),
        (None, Some(b)) => integer_float(b, a.as_f64().unwrap()).reverse(),
        (None, None) => a
            .as_f64()
            .unwrap()
            .partial_cmp(&b.as_f64().unwrap())
            .unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn condition_numbers_preserve_integer_precision() {
        use serde_json::json;
        use std::cmp::Ordering::{Equal, Greater, Less};
        let cases = [
            (json!(u64::MAX), json!(u64::MAX - 1), Greater),
            (json!(u64::MAX), json!(i64::MAX), Greater),
            (json!(-1), json!(u64::MAX), Less),
            (json!(u64::MAX), json!((u64::MAX - 1).to_string()), Greater),
            (json!((u64::MAX - 1).to_string()), json!(u64::MAX), Less),
            (
                json!(9007199254740993_u64),
                json!(9007199254740992.0),
                Greater,
            ),
            (json!(u64::MAX), json!(18446744073709551616.0), Less),
            (json!(1), json!(1.5), Less),
            (json!(-1), json!(-1.5), Greater),
            (json!(1), json!(1.0), Equal),
            (json!(0), json!("0.00000000000000001"), Less),
        ];
        for (a, b, expected) in cases {
            assert_eq!(compare_values(&a, &b).unwrap(), expected, "{a} vs {b}");
            assert_eq!(compare_values(&b, &a).unwrap(), expected.reverse());
            assert_eq!(values_equal(&a, &b), expected == Equal, "{a} vs {b}");
        }
        assert!(compare_values(&json!(1), &json!("NaN")).is_err());
        assert!(compare_values(&json!(1), &json!("inf")).is_err());
    }
}
