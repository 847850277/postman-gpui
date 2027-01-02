use crate::{
    model::*,
    observation::{AssertionFailure, Observers, SqlObservation},
    runtime::{error, type_error},
};
use bigdecimal::BigDecimal;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use common_flow::{
    DiagnosticLocation, DomainStep, FlowInputs, FlowOutputs, FlowValue, FlowValueKind, StepError,
};
use std::{cmp::Ordering, collections::BTreeMap};

pub(crate) const MAX_ROWS: usize = 10_000;

// Keep the taint of earlier bindings even when a later resolution fails.
pub(crate) fn resolve_bindings<'a>(
    names: impl IntoIterator<Item = &'a String>,
    sensitive: &mut bool,
    resolve: impl Fn(&str) -> Result<FlowValue, String>,
    contains_secret: impl Fn(&FlowValue) -> bool,
) -> Result<FlowInputs, StepError> {
    let mut reads = FlowInputs::new();
    for name in names {
        let value = resolve(name).map_err(|message| StepError::new("UnavailableInput", message))?;
        *sensitive = *sensitive || value.is_sensitive() || contains_secret(&value);
        reads.insert(name.clone(), value);
    }
    Ok(reads)
}

pub(crate) fn protect_result(
    result: Result<FlowOutputs, StepError>,
    sensitive: bool,
    private_output: impl Fn(&str, &FlowValue) -> bool,
) -> Result<FlowOutputs, StepError> {
    let outputs = result.map_err(|mut e| {
        if sensitive {
            e.message = e.message.sensitive();
        }
        e
    })?;
    Ok(outputs
        .into_iter()
        .map(|(name, value)| {
            let private = sensitive || private_output(&name, &value);
            (name, if private { value.sensitive() } else { value })
        })
        .collect())
}

impl SqlStep {
    /// Apply this step's assertions and exports to already decoded, in-memory rows.
    /// Explicitly sensitive exports and credential names protect matching outputs
    /// and mask step failures, as they do in a hosted flow.
    /// Supply the resolved values of the compiled contract's reads. This preview
    /// uses catalog metadata only and cannot detect runtime credentials.
    pub fn project_result(
        &self,
        reads: &FlowInputs,
        columns: Vec<String>,
        rows: Vec<Vec<FlowValue>>,
        affected_rows: u64,
    ) -> Result<FlowOutputs, StepError> {
        let mut contract = self
            .compile(&DiagnosticLocation::root("sql"))
            .map_err(|_| error("SqlDefinition", "invalid SQL step definition"))?;
        // Offline projection skips the host compiler's credential-name inference.
        for (name, spec) in &mut contract.writes {
            spec.sensitive |= common_flow::sensitive_name(name);
        }
        let mut sensitive = self.catalog.profiles[&self.definition.datasource].sensitive;
        let project = || {
            let inputs = resolve_bindings(
                contract.reads.keys(),
                &mut sensitive,
                |name| {
                    reads
                        .get(name)
                        .cloned()
                        .ok_or_else(|| "missing SQL binding".into())
                },
                |_| false,
            )?;
            if rows.len() > MAX_ROWS {
                return Err(error("SqlResultLimit", "SQL result exceeds row limit"));
            }
            unique_columns(&columns)?;
            if rows.iter().any(|row| row.len() != columns.len()) {
                return Err(error("SqlProjection", "row width does not match columns"));
            }
            QueryData {
                columns,
                rows,
                affected_rows,
            }
            .outputs(&self.definition, &inputs, &Observers::default(), true)
        };
        let result = project();
        // A failure belongs to the whole step. On success, keep unrelated
        // projections public and mask echoes only after marking each export.
        if result.is_err() {
            sensitive |= contract.writes.values().any(|spec| spec.sensitive);
        }
        protect_result(result, sensitive, |name, _| contract.writes[name].sensitive)
            .map(common_flow::protect_output_aliases)
    }
}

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
    // Decide before evaluating the first assertion. A later export can mark
    // an alias of an earlier cell private, even if we never reach that export.
    pub fn private_result(
        &self,
        definition: &SqlStepDefinition,
        inputs: &FlowInputs,
        contains_secret: impl Fn(&FlowValue) -> bool,
    ) -> bool {
        let private_name = |name: &String| common_flow::sensitive_name(name);
        definition
            .exports
            .iter()
            .any(|(name, e)| e.sensitive || private_name(name))
            || matches!(&definition.params, SqlParams::Named(params) if params.keys().any(private_name))
            || self.columns.iter().any(private_name)
            || [
                self.rows.len() as i128,
                self.affected_rows as i128,
                self.columns.len() as i128,
            ]
            .into_iter()
            .any(|count| contains_secret(&FlowValue::from(count)))
            || inputs
                .values()
                .chain(self.rows.iter().flatten())
                .any(|value| value.is_sensitive() || contains_secret(value))
    }

    pub fn outputs(
        &self,
        definition: &SqlStepDefinition,
        inputs: &FlowInputs,
        observers: &Observers,
        private: bool,
    ) -> Result<FlowOutputs, StepError> {
        if !private {
            observers.emit(SqlObservation::Result {
                row_count: self.rows.len() as u64,
                affected_rows: self.affected_rows,
                column_count: self.columns.len() as u64,
            });
        }
        for (index, assertion) in definition.assertions.iter().enumerate() {
            let expected = inputs.get(&format!("assert_{index}"));
            let observe = |actual: Option<&FlowValue>, failure| {
                observers.assertion(
                    index,
                    assertion,
                    expected.filter(|_| !private),
                    actual.filter(|_| !private),
                    failure,
                );
            };
            let actual = self.project(&assertion.actual).inspect_err(|_| {
                observe(None, Some(AssertionFailure::SqlProjection));
            })?;
            let expected = expected.ok_or_else(|| {
                observe(Some(&actual), Some(AssertionFailure::SqlType));
                type_error()
            })?;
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
            observe(
                Some(&actual),
                (!pass).then_some(AssertionFailure::SqlAssertion),
            );
            if !pass {
                return Err(error("SqlAssertion", "SQL result assertion failed; inspect redacted step inputs and the assertion definition"));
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

    fn preview() -> SqlStep {
        let profile = DatasourceProfileSpec {
            dialect: SqlDialect::Sqlite,
            sensitive: false,
            write_policy: WritePolicy::default(),
        };
        let catalog = SqlCompileCatalog {
            profiles: [("demo".into(), profile)].into(),
        };
        let mut d = SqlStepDefinition::new("demo", SqlDialect::Sqlite, "SELECT ? AS item");
        d.params = SqlParams::Positional(vec![SqlValueRef::literal("ok")]);
        d.assertions.push(SqlAssertion {
            actual: Projection::Scalar,
            predicate: Predicate::Eq,
            expected: SqlValueRef::literal("ok"),
        });
        SqlStep::new(d, catalog.into())
    }

    #[test]
    fn projection_redacts_sensitive_export_aliases_but_preserves_raw_values_and_counts() {
        let mut step = preview();
        step.definition =
            SqlStepDefinition::new("demo", SqlDialect::Sqlite, "SELECT item, label FROM Items");
        for (name, sensitive) in [("alias", false), ("protected", true)] {
            step.definition.exports.insert(
                name.into(),
                SqlExport {
                    projection: Projection::Scalar,
                    sensitive,
                },
            );
        }
        step.definition.exports.insert(
            "label".into(),
            SqlExport {
                projection: Projection::Cell {
                    row: 0,
                    column: "label".into(),
                },
                sensitive: false,
            },
        );
        let cell = "synthetic-\"quoted\"\nvalue";
        let outputs = step
            .project_result(
                &FlowInputs::new(),
                vec!["item".into(), "label".into()],
                vec![vec![FlowValue::from(cell), FlowValue::from("visible")]],
                0,
            )
            .unwrap();
        for name in ["alias", "protected", "scalar", "first_row", "rows"] {
            assert_eq!(outputs[name].inspection(), "[REDACTED]", "{name}");
        }
        assert_eq!(outputs["scalar"].to_json(), cell);
        assert_eq!(outputs["rows"].to_json()[0]["item"], cell);
        assert_eq!(outputs["label"].inspection(), "visible");
        assert_eq!(outputs["row_count"].inspection(), 1);
        assert_eq!(outputs["affected_rows"].inspection(), 0);
        assert!(!serde_json::to_string(&outputs)
            .unwrap()
            .contains("synthetic"));
        assert!(!format!("{outputs:?}").contains("synthetic"));
    }

    #[test]
    fn preview_infers_private_exports_from_names_before_protecting_aliases() {
        let canary = "synthetic-credential";
        for name in ["access_token", "apiKey", "password", "token_count"] {
            let mut step = preview();
            step.definition =
                SqlStepDefinition::new("demo", SqlDialect::Sqlite, "SELECT item FROM Items");
            step.definition.exports.insert(
                name.into(),
                SqlExport {
                    projection: Projection::Scalar,
                    sensitive: false,
                },
            );
            let outputs = step
                .project_result(
                    &FlowInputs::new(),
                    vec!["item".into()],
                    vec![vec![FlowValue::from(canary)]],
                    0,
                )
                .unwrap();
            let private = name != "token_count";
            for key in [name, "scalar", "first_row", "rows"] {
                assert_eq!(outputs[key].is_sensitive(), private, "{name} -> {key}");
            }
            assert_eq!(outputs[name].to_json(), canary);
            assert_eq!(outputs["row_count"].inspection(), 1);
            assert_eq!(outputs["affected_rows"].inspection(), 0);
            assert_eq!(
                serde_json::to_string(&outputs).unwrap().contains(canary),
                !private
            );
            assert_eq!(format!("{outputs:?}").contains(canary), !private);
        }
    }

    #[test]
    fn preview_masks_prefixed_credential_echoes_before_json_escaping() {
        let mut step = preview();
        step.definition = SqlStepDefinition::new(
            "demo",
            SqlDialect::Sqlite,
            "SELECT item, echo, label FROM Items",
        );
        for (name, projection) in [
            ("access_token", Projection::Scalar),
            (
                "echoes",
                Projection::Column {
                    column: "echo".into(),
                },
            ),
            (
                "labels",
                Projection::Column {
                    column: "label".into(),
                },
            ),
        ] {
            step.definition.exports.insert(
                name.into(),
                SqlExport {
                    projection,
                    sensitive: false,
                },
            );
        }
        let secret = "synthetic-\"quote\"\nvalue";
        let echo = format!("prefix-{secret}-suffix");
        let outputs = step
            .project_result(
                &FlowInputs::new(),
                vec!["item".into(), "echo".into(), "label".into()],
                vec![vec![
                    FlowValue::from(secret),
                    FlowValue::from(echo.clone()),
                    FlowValue::from("visible"),
                ]],
                0,
            )
            .unwrap();
        assert_eq!(outputs["echoes"].inspection(), "[REDACTED]");
        assert_eq!(outputs["echoes"].to_json()[0], echo);
        assert_eq!(outputs["labels"].inspection()[0], "visible");
        assert!(!serde_json::to_string(&outputs)
            .unwrap()
            .contains("synthetic"));
    }

    #[test]
    fn preview_masks_assertion_errors_for_private_exports_with_public_bindings() {
        let reads = FlowInputs::from([
            ("param_0".into(), FlowValue::from("ok")),
            ("assert_0".into(), FlowValue::from("ok")),
        ]);
        for (name, sensitive, private) in [
            ("protected", true, true),
            ("access_token", false, true),
            ("token_count", false, false),
        ] {
            let mut step = preview();
            step.definition.exports.insert(
                name.into(),
                SqlExport {
                    projection: Projection::Scalar,
                    sensitive,
                },
            );
            let error = step
                .project_result(
                    &reads,
                    vec!["item".into()],
                    vec![vec![FlowValue::from("different")]],
                    0,
                )
                .unwrap_err();
            assert_eq!(error.code, "SqlAssertion");
            assert_eq!(error.message.is_sensitive(), private, "{name}");
            if private {
                assert_eq!(error.message.inspection(), "[REDACTED]");
            } else {
                assert!(error.to_string().contains("SQL result assertion failed"));
            }
        }
    }

    fn preview_with_row_count() -> (SqlStep, FlowInputs) {
        let mut step = preview();
        step.definition.assertions.push(SqlAssertion {
            actual: Projection::RowCount,
            predicate: Predicate::Eq,
            expected: SqlValueRef::literal(1_i64),
        });
        let reads = FlowInputs::from([
            ("param_0".into(), FlowValue::from("ok")),
            ("assert_0".into(), FlowValue::from("ok")),
            ("assert_1".into(), FlowValue::from(1_i64)),
        ]);
        (step, reads)
    }

    fn project_items(
        step: &SqlStep,
        reads: &FlowInputs,
        items: &[&str],
    ) -> Result<FlowOutputs, StepError> {
        let rows = items
            .iter()
            .map(|item| vec![FlowValue::from(*item)])
            .collect();
        step.project_result(reads, vec!["item".into()], rows, 0)
    }

    #[test]
    fn projection_passes_multiple_assertions() {
        let (step, reads) = preview_with_row_count();
        let outputs = project_items(&step, &reads, &["ok"]).unwrap();
        assert_eq!(outputs["scalar"].inspection(), "ok");
        assert_eq!(outputs["row_count"].inspection(), 1);
    }

    #[test]
    fn projection_fails_on_first_assertion() {
        let (step, reads) = preview_with_row_count();
        let error = project_items(&step, &reads, &["different"]).unwrap_err();
        assert_eq!(error.code, "SqlAssertion");
    }

    #[test]
    fn projection_fails_on_second_assertion() {
        let (step, reads) = preview_with_row_count();
        let error = project_items(&step, &reads, &["ok", "extra"]).unwrap_err();
        assert_eq!(error.code, "SqlAssertion");
        assert!(!error.message.is_sensitive());
    }

    #[test]
    fn projection_redacts_sensitive_second_assertion_failure() {
        let (step, mut reads) = preview_with_row_count();
        reads.insert("assert_1".into(), FlowValue::from(1_i64).sensitive());
        let error = project_items(&step, &reads, &["ok", "extra"]).unwrap_err();
        assert_eq!(error.code, "SqlAssertion");
        assert!(error.message.is_sensitive());
        assert_eq!(error.message.inspection(), "[REDACTED]");
    }

    #[test]
    fn projection_stops_before_projecting_a_later_assertion() {
        let (mut step, reads) = preview_with_row_count();
        step.definition.assertions[1].actual = Projection::Cell {
            row: 0,
            column: "missing".into(),
        };
        let mismatch = project_items(&step, &reads, &["different"]).unwrap_err();
        assert_eq!(mismatch.code, "SqlAssertion");
        let missing = project_items(&step, &reads, &["ok"]).unwrap_err();
        assert_eq!(missing.code, "SqlProjection");
    }

    #[test]
    fn projection_protects_counts_and_errors_after_sensitive_reads() {
        let step = preview();
        let mut reads = FlowInputs::from([
            ("param_0".into(), FlowValue::from("ok")),
            ("assert_0".into(), FlowValue::from("ok")),
        ]);
        let project = |reads: &FlowInputs, cell: &str| {
            step.project_result(
                reads,
                vec!["item".into()],
                vec![vec![FlowValue::from(cell)]],
                0,
            )
        };
        let outputs = project(&reads, "ok").unwrap();
        assert_eq!(outputs["scalar"].inspection(), "ok");
        assert!(!outputs["row_count"].is_sensitive());
        reads.insert("assert_0".into(), FlowValue::from("ok").sensitive());
        let outputs = project(&reads, "ok").unwrap();
        assert!(outputs.values().all(FlowValue::is_sensitive));
        let mismatch = project(&reads, "different").unwrap_err();
        assert_eq!(mismatch.code, "SqlAssertion");
        assert!(mismatch.message.is_sensitive());
        reads.remove("param_0");
        let missing = project(&reads, "ok").unwrap_err();
        assert_eq!(missing.code, "UnavailableInput");
        assert!(missing.message.is_sensitive());
    }

    #[test]
    fn projection_validates_definition_and_row_shape_before_accessing_cells() {
        let mut step = preview();
        step.definition.params = SqlParams::default();
        step.definition.assertions.clear();
        let reads = FlowInputs::new();
        assert_eq!(
            step.project_result(&reads, vec![], vec![], 0)
                .unwrap_err()
                .code,
            "SqlDefinition"
        );
        step.definition.sql = "SELECT 1 AS item".into();
        for (columns, rows, code) in [
            (vec!["item".into()], vec![vec![]], "SqlProjection"),
            (vec!["item".into(), "item".into()], vec![], "SqlProjection"),
            (vec![], vec![vec![]; MAX_ROWS + 1], "SqlResultLimit"),
        ] {
            assert_eq!(
                step.project_result(&reads, columns, rows, 0)
                    .unwrap_err()
                    .code,
                code
            );
        }
    }

    #[test]
    fn runtime_secret_matching_protects_only_matching_outputs_without_private_reads() {
        let outputs = FlowOutputs::from([
            ("echo".into(), FlowValue::from("synthetic")),
            ("label".into(), FlowValue::from("public")),
        ]);
        let result = protect_result(Ok(outputs), false, |_, v| v.to_json() == "synthetic").unwrap();
        assert!(result["echo"].is_sensitive());
        assert_eq!(result["label"].inspection(), "public");
    }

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
