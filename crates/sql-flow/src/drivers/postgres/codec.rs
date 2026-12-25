use crate::{
    runtime::type_error,
    values::{decimal, float},
};
use bigdecimal::{BigDecimal, Zero};
use bytes::BytesMut;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use common_flow::{FlowValue, FlowValueKind, StepError};
use std::{
    borrow::Cow,
    fmt::{self, Write},
};
use tokio_postgres::{
    types::{to_sql_checked, Format, FromSql, IsNull, ToSql, Type},
    Row,
};
use uuid::Uuid;

type WireError = Box<dyn std::error::Error + Sync + Send>;
const MAX_NUMERIC_SCALE: u16 = 16_383;

// Text is a PostgreSQL bind format, separate from the SQL statement. In
// particular NUMERIC accepts a decimal string of arbitrary precision here.
pub(super) enum Parameter<'a> {
    Null,
    Text(Cow<'a, str>),
    Bytes(&'a [u8]),
}

impl fmt::Debug for Parameter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}
impl ToSql for Parameter<'_> {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, WireError> {
        match self {
            Self::Null => return Ok(IsNull::Yes),
            Self::Text(s) => out.extend_from_slice(s.as_bytes()),
            Self::Bytes(b) => out.extend_from_slice(b),
        }
        Ok(IsNull::No)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _: &Type) -> Format {
        if matches!(self, Self::Bytes(_)) {
            Format::Binary
        } else {
            Format::Text
        }
    }
    to_sql_checked!();
}

fn exact_float(value: &BigDecimal, ty: &Type) -> Result<String, StepError> {
    let text = value.to_string();
    let repr = if *ty == Type::FLOAT4 {
        text.parse::<f32>().map_err(|_| type_error())?.to_string()
    } else {
        text.parse::<f64>().map_err(|_| type_error())?.to_string()
    };
    if repr.parse::<BigDecimal>().as_ref() != Ok(value) {
        return Err(type_error());
    }
    Ok(repr)
}

pub(super) fn bind<'a>(value: &'a FlowValue, ty: &Type) -> Result<Parameter<'a>, StepError> {
    use FlowValueKind as V;
    let text = match (value.value(), ty) {
        (V::Null, _) => return Ok(Parameter::Null),
        (V::Bytes(v), &Type::BYTEA) => return Ok(Parameter::Bytes(v)),
        (V::Bool(v), &Type::BOOL) => v.to_string(),
        (V::Int(v), &Type::INT2) if i16::try_from(*v).is_ok() => v.to_string(),
        (V::Int(v), &Type::INT4) if i32::try_from(*v).is_ok() => v.to_string(),
        (V::Int(v), &Type::INT8) if i64::try_from(*v).is_ok() => v.to_string(),
        (V::Int(v), &Type::FLOAT4 | &Type::FLOAT8) => exact_float(&BigDecimal::from(*v), ty)?,
        (V::Decimal(v), &Type::FLOAT4 | &Type::FLOAT8) => exact_float(v, ty)?,
        (V::Int(v), &Type::NUMERIC | &Type::TEXT | &Type::VARCHAR) => v.to_string(),
        (V::Decimal(v), &Type::NUMERIC | &Type::TEXT | &Type::VARCHAR) => {
            // BigDecimal's Display drops the scale of zero. Only expand a
            // bounded positive scale, since typed inputs can carry any i64.
            let scale = v.fractional_digit_count();
            if v.is_zero() && scale > 0 {
                if scale > i64::from(MAX_NUMERIC_SCALE) {
                    return Err(type_error());
                }
                v.to_plain_string()
            } else {
                v.to_string()
            }
        }
        (
            V::String(s),
            &Type::TEXT | &Type::VARCHAR | &Type::BPCHAR | &Type::JSON | &Type::JSONB,
        ) => {
            return Ok(Parameter::Text(Cow::Borrowed(s)));
        }
        (V::String(s), &Type::UUID) => Uuid::parse_str(s).map_err(|_| type_error())?.to_string(),
        (V::String(s), &Type::TIME) => {
            if s == "24:00:00" || s == "24:00:00.000000" {
                return Ok(Parameter::Text(Cow::Borrowed(s)));
            }
            let time = s.parse::<NaiveTime>().map_err(|_| type_error())?;
            if s.split_once('.').is_some_and(|(_, f)| f.len() > 6)
                || time.nanosecond() >= 1_000_000_000
            {
                return Err(type_error());
            }
            time.format("%H:%M:%S%.6f").to_string()
        }
        (V::Timestamp { value, .. }, _) => {
            let utc = value.with_timezone(&Utc);
            if !(1..=9999).contains(&utc.year())
                || utc.nanosecond() >= 1_000_000_000
                || utc.nanosecond() % 1000 != 0
            {
                return Err(type_error());
            }
            match *ty {
                Type::DATE if utc.time() == NaiveTime::MIN => utc.date_naive().to_string(),
                Type::TIMESTAMP => utc.naive_utc().to_string(),
                Type::TIMESTAMPTZ => utc.to_rfc3339(),
                _ => return Err(type_error()),
            }
        }
        _ => return Err(type_error()),
    };
    Ok(Parameter::Text(Cow::Owned(text)))
}

// PostgreSQL binary NUMERIC: digit count, weight of the first base-10000
// digit, sign, display scale, then big-endian digits. The server omits trailing
// zero groups, so retain the display scale independently of the coefficient.
fn numeric(raw: &[u8]) -> Result<BigDecimal, WireError> {
    let [a, b, c, d, e, f, g, h, digits @ ..] = raw else {
        return Err("short numeric".into());
    };
    let count = u16::from_be_bytes([*a, *b]);
    let weight = i16::from_be_bytes([*c, *d]);
    let sign = u16::from_be_bytes([*e, *f]);
    let scale = u16::from_be_bytes([*g, *h]);
    if digits.len() != usize::from(count) * 2
        || !matches!(sign, 0 | 0x4000)
        || scale > MAX_NUMERIC_SCALE
    {
        return Err("invalid or non-finite numeric".into());
    }
    let mut coefficient = String::with_capacity(digits.len() * 2 + 1);
    if sign != 0 {
        coefficient.push('-');
    }
    if count == 0 {
        coefficient.push('0');
    }
    for &chunk in digits.as_chunks::<2>().0 {
        let digit = u16::from_be_bytes(chunk);
        if digit >= 10000 {
            return Err("invalid numeric digit".into());
        }
        write!(&mut coefficient, "{digit:04}")?;
    }
    let exponent = 4 * (i64::from(count) - i64::from(weight) - 1);
    let value = BigDecimal::new(coefficient.parse()?, exponent);
    let scaled = value.with_scale(scale.into());
    if value != scaled {
        return Err("inexact numeric".into());
    }
    Ok(scaled)
}

struct Cell(FlowValue);
impl<'a> FromSql<'a> for Cell {
    fn accepts(_: &Type) -> bool {
        true
    }
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, WireError> {
        let stamp = |dt: DateTime<Utc>| {
            FlowValue::new(FlowValueKind::Timestamp {
                value: dt.fixed_offset(),
                timezone: Some("UTC".into()),
            })
        };
        let value = match *ty {
            Type::BOOL => FlowValue::from(bool::from_sql(ty, raw)?),
            Type::INT2 => FlowValue::from(i64::from(i16::from_sql(ty, raw)?)),
            Type::INT4 => FlowValue::from(i64::from(i32::from_sql(ty, raw)?)),
            Type::INT8 => FlowValue::from(i64::from_sql(ty, raw)?),
            Type::NUMERIC => FlowValue::from(numeric(raw)?),
            Type::FLOAT4 => {
                let f = f32::from_sql(ty, raw)?;
                if !f.is_finite() {
                    return Err("non-finite float".into());
                }
                decimal(&f.to_string()).map_err(|_| "invalid float")?
            }
            Type::FLOAT8 => float(f64::from_sql(ty, raw)?).map_err(|_| "invalid float")?,
            Type::BYTEA => FlowValue::new(FlowValueKind::Bytes(raw.to_vec())),
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::JSON => {
                FlowValue::from(std::str::from_utf8(raw)?)
            }
            Type::JSONB => FlowValue::from(std::str::from_utf8(
                raw.strip_prefix(&[1]).ok_or("unknown JSONB version")?,
            )?),
            Type::UUID => FlowValue::from(Uuid::from_sql(ty, raw)?.to_string()),
            Type::DATE => stamp(
                NaiveDate::from_sql(ty, raw)?
                    .and_time(NaiveTime::MIN)
                    .and_utc(),
            ),
            Type::TIMESTAMP => stamp(NaiveDateTime::from_sql(ty, raw)?.and_utc()),
            Type::TIMESTAMPTZ => stamp(DateTime::<Utc>::from_sql(ty, raw)?),
            Type::TIME => {
                // Chrono wraps 24:00:00 to midnight, losing the distinction.
                let us = i64::from_be_bytes(raw.try_into()?);
                if !(0..=86_400_000_000).contains(&us) {
                    return Err("invalid time".into());
                }
                FlowValue::from(format!(
                    "{:02}:{:02}:{:02}.{:06}",
                    us / 3_600_000_000,
                    us / 60_000_000 % 60,
                    us / 1_000_000 % 60,
                    us % 1_000_000
                ))
            }
            _ => return Err("unsupported PostgreSQL type".into()),
        };
        Ok(Cell(value))
    }
}

pub(super) fn decode(row: &Row, index: usize) -> Result<FlowValue, StepError> {
    row.try_get::<_, Option<Cell>>(index)
        .map(|v| v.map_or_else(FlowValue::null, |cell| cell.0))
        .map_err(|_| type_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_keeps_base_10000_weight_and_display_scale() {
        let wire = |words: &[u16]| {
            words
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            numeric(&wire(&[2, 0, 0x4000, 6, 12, 3400]))
                .unwrap()
                .to_string(),
            "-12.340000"
        );
        assert_eq!(
            numeric(&wire(&[1, 2, 0, 0, 11])).unwrap().to_string(),
            "1100000000"
        );
        assert_eq!(
            numeric(&wire(&[1, 0xffff, 0, 5, 12])).unwrap().to_string(),
            "0.00120"
        );
        assert_eq!(
            numeric(&wire(&[0, 0, 0, 30]))
                .unwrap()
                .as_bigint_and_exponent()
                .1,
            30
        );
        for sign in [0xc000, 0xd000, 0xf000] {
            assert!(numeric(&wire(&[0, 0, sign, 0])).is_err());
        }
        for bad in [
            &[1, 0, 0, 0][..],
            &[1, 0, 0, 0, 10000],
            &[1, 0xffff, 0, 1, 1],
        ] {
            assert!(numeric(&wire(bad)).is_err());
        }
    }

    #[test]
    fn decimal_binds_preserve_zero_scale_without_unbounded_padding() {
        for input in ["0", "0.0000", "1.0000", "-0.0100"] {
            let value = decimal(input).unwrap();
            for ty in [Type::NUMERIC, Type::TEXT, Type::VARCHAR] {
                let Parameter::Text(text) = bind(&value, &ty).unwrap() else {
                    panic!("expected a text bind");
                };
                assert_eq!(text, input);
            }
        }
        let oversized = FlowValue::from(BigDecimal::new(0.into(), 16_384));
        assert!(bind(&oversized, &Type::NUMERIC).is_err());
    }

    #[test]
    fn scalar_decoding_is_exact_or_rejected() {
        let read = |ty, raw: &[u8]| Cell::from_sql(&ty, raw).map(|v| v.0);
        assert_eq!(
            read(Type::INT2, &i16::MIN.to_be_bytes()).unwrap(),
            FlowValue::from(-32768_i64)
        );
        assert_eq!(
            read(Type::INT4, &i32::MAX.to_be_bytes()).unwrap(),
            FlowValue::from(2147483647_i64)
        );
        assert_eq!(
            read(Type::INT8, &i64::MIN.to_be_bytes()).unwrap(),
            FlowValue::from(i64::MIN)
        );
        assert_eq!(
            read(Type::TIME, &86_400_000_000_i64.to_be_bytes()).unwrap(),
            FlowValue::from("24:00:00.000000")
        );
        assert_eq!(
            read(Type::JSONB, b"\x0112345678901234567890.123").unwrap(),
            FlowValue::from("12345678901234567890.123")
        );
        assert_eq!(
            read(Type::FLOAT4, &0.1_f32.to_be_bytes()).unwrap(),
            decimal("0.1").unwrap()
        );
        assert_eq!(
            read(Type::FLOAT8, &0.1_f64.to_be_bytes()).unwrap(),
            decimal("0.1").unwrap()
        );
        for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(read(Type::FLOAT8, &f.to_be_bytes()).is_err());
            assert!(read(Type::FLOAT4, &(f as f32).to_be_bytes()).is_err());
        }
        assert!(read(Type::JSONB, b"\x02null").is_err());
        assert!(read(Type::INT4_ARRAY, &[]).is_err());
        assert!(read(Type::DATE, &i32::MAX.to_be_bytes()).is_err());
    }

    #[test]
    fn binds_reject_narrowing_and_hide_debug_values() {
        for (value, ty) in [
            (FlowValue::from(32768_i64), Type::INT2),
            (FlowValue::from(i128::MAX), Type::INT8),
            (FlowValue::from(16_777_217_i64), Type::FLOAT4),
            (decimal("0.12345678901234567890").unwrap(), Type::FLOAT8),
            (FlowValue::from("12:34:56.1234567"), Type::TIME),
            (FlowValue::from("not-a-uuid"), Type::UUID),
            (FlowValue::from("secret"), Type::BYTEA),
        ] {
            assert!(bind(&value, &ty).is_err());
        }
        let instant = |s| {
            FlowValue::new(FlowValueKind::Timestamp {
                value: DateTime::parse_from_rfc3339(s).unwrap(),
                timezone: None,
            })
        };
        assert!(bind(&instant("2026-01-01T01:00:00Z"), &Type::DATE).is_err());
        assert!(bind(&instant("2026-01-01T00:00:00.0000001Z"), &Type::TIMESTAMP).is_err());
        assert_eq!(
            format!(
                "{:?}",
                bind(&FlowValue::from("secret"), &Type::TEXT).unwrap()
            ),
            "[REDACTED]"
        );
    }
}
