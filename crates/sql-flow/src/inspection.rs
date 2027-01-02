//! Optional SQL observation privacy checks. Failure to establish that a whole
//! result is public suppresses its counts and all assertion types, including
//! those of assertions evaluated before an error.

use crate::{values::QueryData, SqlParams, SqlStepDefinition};
use common_flow::{sensitive_name, FlowInputs, FlowValue, FlowValueKind, ValueReference};

// Bound the extra work in one poll independently of driver and expression
// limits. Charge nested values before any typed formatting or host callback.
const MAX_NODES: usize = 1024;
const MAX_BYTES: usize = 32 * 1024;
const MAX_DEPTH: usize = 32;

#[derive(Default)]
struct Inspection {
    nodes: usize,
    text: String,
}

impl Inspection {
    fn append(&mut self, text: &str) -> Option<()> {
        if text.len() >= MAX_BYTES - self.text.len() {
            return None;
        }
        self.text.push_str(text);
        self.text.push('\0');
        Some(())
    }

    fn visit(&mut self, value: &FlowValue, depth: usize) -> Option<()> {
        self.nodes += 1;
        if self.nodes > MAX_NODES || depth > MAX_DEPTH || value.is_sensitive() {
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
            FlowValueKind::Bytes(bytes) if bytes.len() > MAX_BYTES / 2 => return None,
            FlowValueKind::Timestamp {
                timezone: Some(zone),
                ..
            } => self.append(zone)?,
            FlowValueKind::Decimal(n)
                if n.digits() > MAX_BYTES as u64
                    || n.fractional_digit_count().unsigned_abs() > MAX_BYTES as u64 =>
            {
                return None
            }
            _ => {}
        }
        if depth == 0
            || !matches!(
                value.value(),
                FlowValueKind::Array(_) | FlowValueKind::Object(_)
            )
        {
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
        redact: impl FnOnce(&str) -> String,
    ) -> bool {
        if self.rows.len().saturating_mul(self.columns.len()) > MAX_NODES
            || inputs.len() > MAX_NODES
            || definition.exports.len() > MAX_NODES
            || self.columns.len() > MAX_NODES
        {
            return false;
        }
        let mut inspection = Inspection::default();
        let mut private_name = |name: &String| {
            inspection.append(name).is_none()
                || sensitive_name(name)
                || contains_secret(&FlowValue::from(name.as_str()))
        };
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
        // The kernel sorts its secret set on every redact call. Inspect the
        // bounded projection once, then drop it before invoking any observer.
        redact(&inspection.text) == inspection.text
    }
}

// A skipped producer's declared sensitivity isn't represented by the value
// returned from a fallback. Only direct, evaluated reads prove their own
// provenance. Keep optional metadata private for expressions with lazy paths.
pub(crate) fn has_unverified_dependencies(value: &ValueReference) -> bool {
    unverified(value, 0)
}

fn unverified(value: &ValueReference, depth: usize) -> bool {
    use ValueReference::*;
    if depth >= MAX_DEPTH {
        return true;
    }
    let child = |item: &ValueReference| unverified(item, depth + 1);
    match value {
        Literal(_) | Input(_) | StepOutput { .. } | Calc(_) | IterationFailures => false,
        Array(items) | Merge(items) => items.iter().any(child),
        Object(fields) => fields.values().any(child),
        String(text) => text
            .parts
            .iter()
            .any(|p| matches!(p, common_flow::TemplatePart::Coalesce(_))),
        Get { value, default, .. } => default.is_some() || child(value),
        Coalesce(_) | Map(_) | Filter(_) | Scope { .. } => true,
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
        let bytes = FlowValue::new(FlowValueKind::Bytes(vec![0, 255]));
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
                |candidate| candidate.replace(&secret, "[REDACTED]")
            ));
        }
    }

    #[test]
    fn column_names_are_checked_by_both_host_and_kernel() {
        let mut result = data(1_i64.into());
        result.columns[0] = "opaqueCANARY".into();
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |v| v.as_text() == "opaqueCANARY",
            str::to_owned
        ));
        assert!(!result.public_result(
            &definition(),
            &FlowInputs::new(),
            |_| false,
            |s| s.replace("opaqueCANARY", "[REDACTED]")
        ));
    }

    #[test]
    fn budget_exhaustion_skips_redaction_and_bounded_results_need_only_one_pass() {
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
            |s| {
                calls += 1;
                s.to_owned()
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
