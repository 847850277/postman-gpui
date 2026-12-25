use super::*;
use crate::sql::{compile, step};
use common_flow::{FlowInputs, FlowOutputs, StepError};
use serde_json::Value;
use sql_flow::*;

fn diagnostic(secret: &FlowValue, dialect: SqlDialect) {
    let raw = secret.to_json();
    let text = format!("SELECT ) {raw}");
    let profile = DatasourceProfileSpec {
        dialect,
        sensitive: false,
        write_policy: Default::default(),
    };
    let d = SqlStepDefinition::new("demo", dialect, text.clone());
    sanitized(&format!("{d:?}"));
    let errors = compile(&step(d, profile)).err().unwrap();
    sanitized(&format!("{errors:?}"));
    let name = match dialect {
        SqlDialect::Sqlite => "sqlite",
        SqlDialect::MySql => "mysql",
        SqlDialect::Postgres => "postgres",
    };
    let source = json!({"schema_version":2, "datasources":{"demo":{"dialect":name}},
        "flow":{"name":"failed","steps":[{"id":"s","kind":"sql","datasource":"demo",
        "dialect":name,"sql":text}]}});
    let problem = multi::parse_document(&source.to_string())
        .unwrap()
        .compile(&Default::default())
        .err()
        .unwrap();
    sanitized(&format!("{problem:?} {problem}"));
    let diagnostics = problem.diagnostics();
    assert!(diagnostics[0].code.starts_with("Sql"));
    sanitized(&serde_json::to_string(&diagnostics).unwrap());
}

fn failure(error: StepError, code: &str) {
    assert_eq!(error.code, code);
    private(&error.message);
    sanitized(&format!("{error:?} {error}"));
}

fn scalar_export(case: &str) -> &'static str {
    if case == "credential" {
        "access_token"
    } else {
        "protected"
    }
}

pub(super) fn check_outputs(
    outputs: &FlowOutputs,
    case: &str,
    cell: &Value,
    projection: &Projection,
) {
    sanitized(&format!("{outputs:?}"));
    sanitized(&serde_json::to_string(outputs).unwrap());

    let empty = case == "empty";
    let scalar = if empty { Value::Null } else { cell.clone() };
    let row = if empty {
        Value::Null
    } else {
        json!({"item": cell})
    };
    let rows = if empty { json!([]) } else { json!([row]) };
    let count = json!(u8::from(!empty));
    // A private binding/profile protects even counts. A private scalar export
    // protects only the projections that echo it.
    let private_cell = case != "public";
    let private_count = !matches!(case, "public" | "alias" | "credential");
    let (derived, private_derived) = match projection {
        Projection::Column { .. } => (if empty { json!([]) } else { json!([cell]) }, private_cell),
        Projection::Row { .. } => (row.clone(), private_cell),
        Projection::Cell { .. } => (scalar.clone(), private_cell),
        Projection::RowCount => (count.clone(), private_count),
        _ => unreachable!("unexpected fixture projection"),
    };
    let expected = [
        ("scalar", scalar.clone(), private_cell),
        ("first_row", row, private_cell),
        ("rows", rows, private_cell),
        ("row_count", count, private_count),
        ("affected_rows", json!(0), private_count),
        (scalar_export(case), scalar, private_cell),
        ("derived", derived, private_derived),
    ];
    for (name, raw, sensitive) in &expected {
        let value = outputs
            .get(*name)
            .unwrap_or_else(|| panic!("missing SQL output {name}"));
        assert_eq!(value.to_json(), *raw, "wrong raw SQL output {name}");
        if *sensitive {
            private(value);
        } else {
            assert!(
                !value.is_sensitive(),
                "unexpectedly private SQL output {name}"
            );
            assert_eq!(value.inspection(), *raw);
            assert_eq!(serde_json::to_value(value).unwrap(), *raw);
        }
    }
    assert_eq!(outputs.len(), expected.len());
}

pub(super) fn bindings(secret: &FlowValue, case: &str, data: &[u8]) {
    let flags = data.first().copied().unwrap_or(0);
    let dialect = match flags % 3 {
        0 => SqlDialect::Sqlite,
        1 => SqlDialect::MySql,
        _ => SqlDialect::Postgres,
    };
    diagnostic(secret, dialect);
    let visible = FlowValue::from(PUBLIC);
    let profile = DatasourceProfileSpec {
        dialect,
        sensitive: case == "profile",
        write_policy: Default::default(),
    };
    // Isolate export sensitivity from private reads and profile metadata.
    let export_only = matches!(case, "alias" | "credential" | "export_assert");
    let binding = if export_only || matches!(case, "profile" | "public" | "expectation") {
        &visible
    } else {
        secret
    };
    let arg = SqlValueRef::Typed(TypedRef {
        typed: binding.to_typed_json(),
    });
    let (sql, params) = if flags & 2 == 0 || dialect == SqlDialect::Postgres {
        (
            "SELECT item FROM Items WHERE label = :item",
            SqlParams::Named([("item".into(), arg)].into()),
        )
    } else {
        (
            "SELECT item FROM Items WHERE label = ?",
            SqlParams::Positional(vec![arg]),
        )
    };
    let mut d = SqlStepDefinition::new("demo", dialect, sql);
    d.params = params;
    let (actual, expected) = match case {
        "assert" | "export_assert" => (Projection::Scalar, visible.clone()),
        "empty" => (Projection::Scalar, FlowValue::null()),
        "expectation" => (Projection::Scalar, visible.clone().sensitive()),
        "missing" => (Projection::Scalar, secret.clone()),
        // A public expectation leaves only the parameter to protect the result.
        _ => (Projection::RowCount, FlowValue::from(1_i64)),
    };
    d.assertions.push(SqlAssertion {
        actual,
        predicate: Predicate::Eq,
        expected: SqlValueRef::literal(expected),
    });
    let projection = match (flags >> 2) % 4 {
        _ if case == "projection" => Projection::Column {
            column: "absent".into(),
        },
        0 => Projection::Column {
            column: "item".into(),
        },
        1 => Projection::Row { index: 0 },
        2 => Projection::Cell {
            row: 0,
            column: "item".into(),
        },
        _ => Projection::RowCount,
    };
    d.exports.insert(
        "derived".into(),
        SqlExport {
            projection: projection.clone(),
            sensitive: false,
        },
    );
    let declared_private = matches!(case, "alias" | "export_assert");
    d.exports.insert(
        scalar_export(case).into(),
        SqlExport {
            projection: Projection::Scalar,
            sensitive: declared_private,
        },
    );
    let query = step(d, profile);
    let contract = compile(&query).unwrap();
    // The raw domain contract carries explicit flags. The preview must also
    // apply the host's name policy before exposing the projected values.
    assert_eq!(
        contract.writes[scalar_export(case)].sensitive,
        declared_private || case == "profile"
    );
    assert_eq!(contract.writes["derived"].sensitive, case == "profile");
    sanitized(&format!("{:?}", contract.reads));
    let mut reads: FlowInputs = contract
        .reads
        .iter()
        .map(|(key, expr)| (key.clone(), expr.constant_value().unwrap()))
        .collect();
    assert_eq!(&reads["param_0"], binding);
    let cell = if export_only { secret } else { binding }.to_json();
    let rows = if case == "empty" {
        vec![]
    } else {
        // Decoded database cells do not carry the original parameter's taint.
        vec![vec![FlowValue::from_json(cell.clone())]]
    };
    if case == "missing" {
        // The sensitive assertion binding resolves before the missing parameter.
        reads.remove("param_0");
    }
    let result = query.project_result(&reads, vec!["item".into()], rows, 0);
    match case {
        "assert" | "export_assert" => failure(result.unwrap_err(), "SqlAssertion"),
        "missing" => failure(result.unwrap_err(), "UnavailableInput"),
        "projection" => failure(result.unwrap_err(), "SqlProjection"),
        _ => check_outputs(&result.unwrap(), case, &cell, &projection),
    }
}
