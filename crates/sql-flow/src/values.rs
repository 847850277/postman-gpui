use crate::{
    model::*,
    runtime::{error, type_error},
};
use bigdecimal::BigDecimal;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use common_flow::{FlowInputs, FlowOutputs, FlowValue, FlowValueKind, StepError};
use std::{cmp::Ordering, collections::BTreeMap};

pub(crate) const MAX_ROWS: usize = 10_000;
pub(crate) struct QueryData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<FlowValue>>,
    pub affected_rows: u64,
}
impl QueryData {
    fn row(&self, index: usize) -> FlowValue {
        self.rows
            .get(index)
            .map(|row| {
                FlowValue::new(FlowValueKind::Object(
                    self.columns
                        .iter()
                        .cloned()
                        .zip(row.iter().cloned())
                        .collect(),
                ))
            })
            .unwrap_or_else(FlowValue::null)
    }
    fn column(&self, name: &str) -> Result<usize, StepError> {
        self.columns.iter().position(|v| v == name).ok_or_else(|| {
            error(
                "SqlProjection",
                "projected column is absent; provide a unique SQL alias",
            )
        })
    }
    fn project(&self, projection: &Projection) -> Result<FlowValue, StepError> {
        Ok(match projection {
            Projection::Rows => FlowValue::new(FlowValueKind::Array(
                (0..self.rows.len()).map(|i| self.row(i)).collect(),
            )),
            Projection::FirstRow => self.row(0),
            Projection::Scalar => self
                .rows
                .first()
                .and_then(|r| r.first())
                .cloned()
                .unwrap_or_else(FlowValue::null),
            Projection::RowCount => FlowValue::from(self.rows.len() as i128),
            Projection::AffectedRows => FlowValue::from(self.affected_rows as i128),
            Projection::Row { index } => self.row(*index),
            Projection::Column { column } => {
                let index = self.column(column)?;
                FlowValue::new(FlowValueKind::Array(
                    self.rows.iter().map(|r| r[index].clone()).collect(),
                ))
            }
            Projection::Cell { row, column } => {
                let column = self.column(column)?;
                self.rows
                    .get(*row)
                    .map(|r| r[column].clone())
                    .unwrap_or_else(FlowValue::null)
            }
        })
    }
    pub fn outputs(
        &self,
        definition: &SqlStepDefinition,
        inputs: &FlowInputs,
    ) -> Result<FlowOutputs, StepError> {
        let mut failed = Vec::new();
        for (index, assertion) in definition.assertions.iter().enumerate() {
            let actual = self.project(&assertion.actual)?;
            let expected = inputs
                .get(&format!("assert_{index}"))
                .ok_or_else(type_error)?;
            let order = compare(actual.value(), expected.value());
            let equal = actual.value() == expected.value() || order == Some(Ordering::Equal);
            let pass = match assertion.predicate {
                Predicate::Eq => equal,
                Predicate::Ne => !equal,
                Predicate::Gt => order == Some(Ordering::Greater),
                Predicate::Gte => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
                Predicate::Lt => order == Some(Ordering::Less),
                Predicate::Lte => matches!(order, Some(Ordering::Less | Ordering::Equal)),
            };
            if !pass {
                failed.push(format!("assertions[{index}]"));
            }
        }
        let mut outputs = BTreeMap::new();
        for (name, projection) in [
            ("rows", Projection::Rows),
            ("first_row", Projection::FirstRow),
            ("scalar", Projection::Scalar),
            ("row_count", Projection::RowCount),
            ("affected_rows", Projection::AffectedRows),
        ] {
            outputs.insert(name.into(), self.project(&projection)?);
        }
        for (name, export) in &definition.exports {
            let value = self.project(&export.projection)?;
            outputs.insert(
                name.clone(),
                if export.sensitive {
                    value.sensitive()
                } else {
                    value
                },
            );
        }
        if !failed.is_empty() {
            return Err(StepError::assertion("SqlAssertion", failed, "SQL result assertion failed; inspect redacted step inputs and the assertion definition"));
        }
        Ok(outputs)
    }
}
fn compare(a: &FlowValueKind, b: &FlowValueKind) -> Option<Ordering> {
    match (a, b) {
        (FlowValueKind::Int(a), FlowValueKind::Int(b)) => Some(a.cmp(b)),
        (FlowValueKind::Decimal(a), FlowValueKind::Decimal(b)) => Some(a.cmp(b)),
        (FlowValueKind::Int(a), FlowValueKind::Decimal(b)) => Some(BigDecimal::from(*a).cmp(b)),
        (FlowValueKind::Decimal(a), FlowValueKind::Int(b)) => Some(a.cmp(&BigDecimal::from(*b))),
        (FlowValueKind::String(a), FlowValueKind::String(b)) => Some(a.cmp(b)),
        (FlowValueKind::Timestamp { value: a, .. }, FlowValueKind::Timestamp { value: b, .. }) => {
            Some(a.cmp(b))
        }
        _ => None,
    }
}
pub(crate) fn float(value: f64) -> Result<FlowValue, StepError> {
    if !value.is_finite() {
        return Err(type_error());
    }
    decimal(&value.to_string())
}
pub(crate) fn decimal(text: &str) -> Result<FlowValue, StepError> {
    text.parse::<BigDecimal>()
        .map(FlowValue::from)
        .map_err(|_| type_error())
}
pub(crate) fn timestamp(text: &str) -> Result<FlowValue, StepError> {
    // Chrono accepts extra fractional digits and truncates them to nanoseconds.
    if let Some((_, fraction)) = text.split_once('.') {
        if fraction
            .bytes()
            .take_while(u8::is_ascii_digit)
            .skip(9)
            .any(|digit| digit != b'0')
        {
            return Err(type_error());
        }
    }
    if let Ok(value) = DateTime::parse_from_rfc3339(text) {
        return Ok(FlowValue::new(FlowValueKind::Timestamp {
            value,
            timezone: None,
        }));
    }
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
        .ok_or_else(type_error)?;
    Ok(FlowValue::new(FlowValueKind::Timestamp {
        value: Utc.from_utc_datetime(&naive).fixed_offset(),
        timezone: Some("UTC".into()),
    }))
}
pub(crate) fn convert(value: FlowValue, hint: Option<ColumnType>) -> Result<FlowValue, StepError> {
    let Some(hint) = hint else {
        return Ok(value);
    };
    if matches!(value.value(), FlowValueKind::Null) {
        return Ok(value);
    }
    let result = match (hint, value.value()) {
        (ColumnType::Bool, FlowValueKind::Bool(_))
        | (ColumnType::Int, FlowValueKind::Int(_))
        | (ColumnType::Decimal, FlowValueKind::Decimal(_))
        | (ColumnType::Timestamp, FlowValueKind::Timestamp { .. })
        | (ColumnType::String, FlowValueKind::String(_))
        | (ColumnType::Bytes, FlowValueKind::Bytes(_)) => value.clone(),
        (ColumnType::Bool, FlowValueKind::Int(0)) => FlowValue::from(false),
        (ColumnType::Bool, FlowValueKind::Int(1)) => FlowValue::from(true),
        (ColumnType::Bool, FlowValueKind::String(s)) if s == "true" || s == "false" => {
            FlowValue::from(s == "true")
        }
        (ColumnType::Int, FlowValueKind::String(s)) => {
            FlowValue::from(s.parse::<i128>().map_err(|_| type_error())?)
        }
        (ColumnType::Decimal, FlowValueKind::String(s)) => decimal(s)?,
        (ColumnType::Decimal, FlowValueKind::Int(n)) => FlowValue::from(BigDecimal::from(*n)),
        (ColumnType::Timestamp, FlowValueKind::String(s)) => timestamp(s)?,
        _ => return Err(type_error()),
    };
    Ok(if value.is_sensitive() {
        result.sensitive()
    } else {
        result
    })
}
pub(crate) fn unique_columns(columns: &[String]) -> Result<(), StepError> {
    let mut seen = std::collections::BTreeSet::new();
    if columns.iter().any(|v| !seen.insert(v)) {
        return Err(error(
            "SqlProjection",
            "duplicate result column names; use unique SQL aliases",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_conversion_accepts_only_exactly_representable_fractions() {
        for suffix in ["+08:00", ""] {
            let prefix = if suffix.is_empty() {
                "2025-06-10 12:13:14"
            } else {
                "2025-06-10T12:13:14"
            };
            let exact = format!("{prefix}.123456789{suffix}");
            let padded = format!("{prefix}.123456789000{suffix}");
            let finer = format!("{prefix}.123456789001{suffix}");
            assert_eq!(timestamp(&padded).unwrap(), timestamp(&exact).unwrap());
            assert_eq!(timestamp(&finer).unwrap_err().code, "SqlType");
        }
    }
}
