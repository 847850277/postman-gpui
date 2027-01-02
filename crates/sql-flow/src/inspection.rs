//! Optional SQL observation privacy checks. Failure to establish that a whole
//! result is public suppresses its counts and all assertion types, including
//! those of assertions evaluated before an error.

use crate::{values::QueryData, Projection, SqlParams, SqlStepDefinition};
use common_flow::{sensitive_name, FlowInputs, FlowValue, FlowValueKind};
use std::collections::BTreeSet;

// Bound the extra work in one poll independently of driver and expression
// limits. Charge nested values before any typed formatting or host callback.
const MAX_NODES: usize = 1024;
const MAX_BYTES: usize = 32 * 1024;
const MAX_DEPTH: usize = 32;
// Each decimal digit needs fewer than four bits. Reject larger coefficients
// before counting digits, which can itself require big integer arithmetic.
const MAX_DECIMAL_BITS: u64 = 4 * MAX_BYTES as u64;

struct Inspection<'a> {
    host: &'a dyn Fn(&FlowValue) -> bool,
    nodes: usize,
    text: String,
}

impl Inspection<'_> {
    fn charge(&mut self, nodes: usize) -> Option<()> {
        self.nodes = self.nodes.checked_add(nodes)?;
        (self.nodes <= MAX_NODES).then_some(())
    }

    // A projected string can contain a credential that isn't present in
    // any individual scalar. Check it as text with both classifiers.
    fn candidate(&mut self, text: &str) -> Option<()> {
        self.append(text)?;
        (!(self.host)(&FlowValue::from(text))).then_some(())
    }

    fn projected(&mut self, value: &FlowValue) -> Option<()> {
        self.candidate(&value.as_text())?;
        (!(self.host)(value)).then_some(())
    }

    fn append(&mut self, text: &str) -> Option<()> {
        if text.len() >= MAX_BYTES - self.text.len() {
            return None;
        }
        self.text.push_str(text);
        self.text.push('\0');
        Some(())
    }

    fn visit(&mut self, value: &FlowValue, depth: usize) -> Option<()> {
        self.charge(1)?;
        if depth > MAX_DEPTH || value.is_sensitive() {
            return None;
        }
        // Include raw strings and keys as well as the whole-value projection.
        // JSON escaping can otherwise split a credential inside a collection.
        match value.value() {
            FlowValueKind::Array(items) => {
                for item in items {
                    self.visit(item, depth + 1)?;
                }
            }
            FlowValueKind::Object(fields) => {
                for (key, item) in fields {
                    self.append(key)?;
                    self.visit(item, depth + 1)?;
                }
            }
            FlowValueKind::String(text) => return self.append(text),
            FlowValueKind::Bytes(bytes) => {
                // The tagged JSON representation contains only hex. Inspect
                // both encodings, withholding metadata for ambiguous binary.
                if bytes.len() > MAX_BYTES / 2 {
                    return None;
                }
                self.candidate(std::str::from_utf8(bytes).ok()?)?;
                let encoded = value.to_json();
                self.candidate(encoded.get("value")?.as_str()?)?;
                return self.append(&encoded.to_string());
            }
            FlowValueKind::Timestamp {
                timezone: Some(zone),
                ..
            } => self.append(zone)?,
            FlowValueKind::Decimal(n) => {
                let (coefficient, scale) = n.as_bigint_and_scale();
                if scale.unsigned_abs() > MAX_BYTES as u64
                    || coefficient.bits() > MAX_DECIMAL_BITS
                    || n.digits() > MAX_BYTES as u64
                {
                    return None;
                }
            }
            _ => {}
        }
        if matches!(
            value.value(),
            FlowValueKind::Array(_) | FlowValueKind::Object(_)
        ) {
            if depth == 0 {
                self.candidate(&value.as_text())?;
            }
        } else {
            self.append(&value.as_text())?;
        }
        Some(())
    }
}

impl QueryData {
    pub(crate) fn public_result(
        &self,
        definition: &SqlStepDefinition,
        inputs: &FlowInputs,
        contains_secret: impl Fn(&FlowValue) -> bool,
        kernel_secret: impl FnOnce(&str) -> bool,
    ) -> bool {
        if self.rows.len().saturating_mul(self.columns.len()) > MAX_NODES
            || inputs.len() > MAX_NODES
            || definition.exports.len() > MAX_NODES
            || self.columns.len() > MAX_NODES
        {
            return false;
        }
        let mut inspection = Inspection {
            host: &contains_secret,
            nodes: 0,
            text: String::new(),
        };
        let mut private_name =
            |name: &String| inspection.candidate(name).is_none() || sensitive_name(name);
        if definition
            .exports
            .iter()
            .any(|(name, e)| e.sensitive || private_name(name))
            || matches!(&definition.params, SqlParams::Named(params) if params.keys().any(&mut private_name))
            || self.columns.iter().any(private_name)
        {
            return false;
        }
        let counts = [
            self.rows.len() as i128,
            self.affected_rows as i128,
            self.columns.len() as i128,
        ]
        .map(FlowValue::from);
        for value in counts
            .iter()
            .chain(inputs.values())
            .chain(self.rows.iter().flatten())
        {
            if inspection.visit(value, 0).is_none() || contains_secret(value) {
                return false;
            }
        }
        self.inspect_projections(definition, &mut inspection)
            .is_some()
            && !kernel_secret(&inspection.text)
    }

    fn inspect_projections(
        &self,
        definition: &SqlStepDefinition,
        inspection: &mut Inspection<'_>,
    ) -> Option<()> {
        // Cells have already been charged. Account for each row container
        // and for repeating its keys before constructing the rows projection.
        inspection.charge(self.rows.len() + 1)?;
        let key_bytes: usize = self.columns.iter().map(String::len).sum();
        if key_bytes.saturating_mul(self.rows.len()) > MAX_BYTES - inspection.text.len() {
            return None;
        }
        inspection.projected(&self.project(&Projection::Rows).ok()?)?;
        // Scalar is always exported and can be null even for a nonempty
        // result when the first row has no columns.
        inspection.charge(1)?;
        inspection.projected(&self.project(&Projection::Scalar).ok()?)?;
        let mut rows = BTreeSet::new();
        let mut columns = BTreeSet::new();
        let mut cells = BTreeSet::new();
        for projection in std::iter::once(&Projection::FirstRow)
            .chain(definition.exports.values().map(|export| &export.projection))
            .chain(
                definition
                    .assertions
                    .iter()
                    .map(|assertion| &assertion.actual),
            )
        {
            // Check each distinct projection in both its typed and text forms.
            // Counts and expectations were visited above.
            match projection {
                Projection::FirstRow if rows.insert(0) => {}
                Projection::Row { index } if rows.insert(*index) => {}
                Projection::Column { column } if columns.insert(column) => {}
                Projection::Cell { row, column } if cells.insert((*row, column)) => {}
                _ => continue,
            }
            inspection.charge(1)?;
            // An absent column has no value to inspect. Leave error ordering
            // and attribution to the normal assertion/export pass.
            if let Ok(value) = self.project(projection) {
                inspection.projected(&value)?;
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{values::timestamp, SqlDialect};

    fn data(value: FlowValue) -> QueryData {
        QueryData {
            columns: vec!["item".into()],
            rows: vec![vec![value]],
            affected_rows: 0,
        }
    }

    fn definition() -> SqlStepDefinition {
        SqlStepDefinition::new("main", SqlDialect::Sqlite, "SELECT 1")
    }

    #[test]
    fn typed_and_nested_values_are_checked_before_and_after_escaping() {
        let bytes = FlowValue::new(FlowValueKind::Bytes(vec![0, 127]));
        let time = timestamp("2026-06-02T01:02:03Z").unwrap();
        let key = "key\"CANARY";
        let text = "value\nCANARY";
        let object = FlowValue::new(FlowValueKind::Object(
            [(key.to_string(), FlowValue::from(text))].into(),
        ));
        let array = FlowValue::new(FlowValueKind::Array(vec![object.clone(), bytes.clone()]));
        for (value, secret) in [
            (bytes.clone(), bytes.as_text()),
            (time.clone(), time.as_text()),
            (object.clone(), object.as_text()),
            (array.clone(), array.as_text()),
            (array.clone(), bytes.as_text()),
            (array.clone(), key.into()),
            (array, text.into()),
        ] {
            assert!(!data(value).public_result(
                &definition(),
                &FlowInputs::new(),
                |_| false,
                |candidate| candidate.contains(&secret)
            ));
        }
    }

    #[test]
    fn nested_bytes_are_checked_as_raw_text_and_hex_by_both_classifiers() {
        let bytes = FlowValue::new(FlowValueKind::Bytes(b"503".to_vec()));
        let value = FlowValue::new(FlowValueKind::Object(
            [(
                "x".into(),
                FlowValue::new(FlowValueKind::Array(vec![bytes])),
            )]
            .into(),
        ));
        let result = data(value);
        assert!(result.public_result(&definition(), &FlowInputs::new(), |_| false, |_| false));
        for secret in ["503", "353033"] {
            assert!(!result.public_result(
                &definition(),
                &FlowInputs::new(),
                |v| matches!(v.value(), FlowValueKind::String(text) if text == secret),
                |_| false
            ));
            assert!(!result.public_result(
                &definition(),
                &FlowInputs::new(),
                |_| false,
                |text| text.contains(secret)
            ));
        }
        for bytes in [vec![0xff], vec![0; MAX_BYTES]] {
            assert!(
                !data(FlowValue::new(FlowValueKind::Bytes(bytes))).public_result(
                    &definition(),
                    &FlowInputs::new(),
                    |_| false,
                    |_| false
                )
            );
        }
    }

    #[test]
    fn zero_column_rows_still_expose_a_typed_null_scalar_to_the_matcher() {
        let result = QueryData {
            columns: vec![],
            rows: vec![vec![]],
            affected_rows: 0,
        };
        assert!(result.public_result(&definition(), &FlowInputs::new(), |_| false, |_| false));
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |value| matches!(value.value(), FlowValueKind::Null),
            |_| false
        ));
    }

    #[test]
    fn oversized_decimal_coefficients_and_scales_fail_closed_before_matching() {
        use bigdecimal::{num_bigint::BigInt, BigDecimal};
        for decimal in [
            BigDecimal::new(BigInt::from(1_u8) << 1_000_000_usize, 0),
            BigDecimal::new(BigInt::from(1_u8), i64::MIN),
        ] {
            assert!(!data(decimal.into()).public_result(
                &definition(),
                &FlowInputs::new(),
                |value| {
                    assert!(!matches!(value.value(), FlowValueKind::Decimal(_)));
                    false
                },
                |_| panic!("oversized decimal reached kernel matcher")
            ));
        }
    }

    #[test]
    fn repeated_column_names_cannot_exceed_the_projection_budget() {
        let mut result = data(1_i64.into());
        result.columns[0] = "x".repeat(1024);
        result.rows.resize(100, vec![1_i64.into()]);
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |_| false,
            |_| panic!("oversized projection reached kernel matcher")
        ));
    }

    #[test]
    fn column_names_are_checked_by_both_host_and_kernel() {
        let mut result = data(1_i64.into());
        result.columns[0] = "opaqueCANARY".into();
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |v| v.as_text() == "opaqueCANARY",
            |_| false
        ));
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |_| false,
            |s| s.contains("opaqueCANARY")
        ));
    }

    #[test]
    fn budget_exhaustion_skips_matching_and_bounded_results_need_only_one_pass() {
        let mut result = data(1_i64.into());
        result.rows.resize(10_000, vec![1_i64.into()]);
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |_| panic!("unbounded host inspection"),
            |_| panic!("unbounded kernel redaction")
        ));
        result.rows.truncate(503);
        let mut calls = 0;
        assert!(result.public_result(
            &definition(),
            &FlowInputs::new(),
            |_| false,
            |_| {
                calls += 1;
                false
            }
        ));
        assert_eq!(calls, 1);
        assert!(!data("x".repeat(MAX_BYTES).into()).public_result(
            &definition(),
            &FlowInputs::new(),
            |_| false,
            |_| panic!("oversized projection")
        ));
    }
}
