use super::*;
use crate::sql::{compile, step};
use common_flow::{FlowInputs, StepError};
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

pub(super) fn bindings(secret: &FlowValue, case: &str, data: &[u8]) {
    let flags = data.first().copied().unwrap_or(0);
    let dialect = if flags & 1 == 0 {
        SqlDialect::Sqlite
    } else {
        SqlDialect::MySql
    };
    diagnostic(secret, dialect);
    let visible = FlowValue::from(PUBLIC);
    let profile = DatasourceProfileSpec {
        dialect,
        sensitive: case == "profile",
        write_policy: Default::default(),
    };
    let binding = if matches!(case, "profile" | "public" | "expectation") {
        &visible
    } else {
        secret
    };
    let arg = SqlValueRef::Typed(TypedRef {
        typed: binding.to_typed_json(),
    });
    let (sql, params) = if flags & 2 == 0 {
        (
            "SELECT :item AS item",
            SqlParams::Named([("item".into(), arg)].into()),
        )
    } else {
        ("SELECT ? AS item", SqlParams::Positional(vec![arg]))
    };
    let mut d = SqlStepDefinition::new("demo", dialect, sql);
    d.params = params;
    let (actual, expected) = match case {
        "assert" => (Projection::Scalar, visible.clone()),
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
            projection,
            sensitive: false,
        },
    );
    d.exports.insert(
        "protected".into(),
        SqlExport {
            projection: Projection::Scalar,
            sensitive: true,
        },
    );
    let query = step(d, profile);
    let contract = compile(&query).unwrap();
    assert!(contract.writes["protected"].sensitive);
    assert_eq!(contract.writes["derived"].sensitive, case == "profile");
    sanitized(&format!("{:?}", contract.reads));
    let mut reads: FlowInputs = contract
        .reads
        .iter()
        .map(|(key, expr)| (key.clone(), expr.constant_value().unwrap()))
        .collect();
    assert_eq!(&reads["param_0"], binding);
    let rows = if case == "empty" {
        vec![]
    } else {
        // Decoded database cells do not carry the original parameter's taint.
        vec![vec![FlowValue::from_json(reads["param_0"].to_json())]]
    };
    if case == "missing" {
        // The sensitive assertion binding resolves before the missing parameter.
        reads.remove("param_0");
    }
    let result = query.project_result(&reads, vec!["item".into()], rows, 0);
    match case {
        "assert" => failure(result.unwrap_err(), "SqlAssertion"),
        "missing" => failure(result.unwrap_err(), "UnavailableInput"),
        "projection" => failure(result.unwrap_err(), "SqlProjection"),
        _ => {
            let outputs = result.unwrap();
            sanitized(&format!("{outputs:?}"));
            sanitized(&serde_json::to_string(&outputs).unwrap());
            private(&outputs["protected"]);
            if case == "empty" {
                assert!(outputs["scalar"].to_json().is_null());
                assert_eq!(outputs["row_count"].to_json(), 0);
            } else {
                assert_eq!(outputs["scalar"].to_json(), binding.to_json());
                assert_eq!(outputs["row_count"].to_json(), 1);
            }
            if case == "public" {
                public(&outputs["scalar"]);
                assert!(!outputs["row_count"].is_sensitive());
            } else {
                for value in outputs.values() {
                    private(value);
                }
            }
        }
    }
}
