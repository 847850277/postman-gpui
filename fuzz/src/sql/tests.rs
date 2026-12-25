use super::*;

#[test]
fn generated_writes_cover_both_catalog_and_step_guards() {
    for dialect in DIALECTS {
        for variant in 0..128 {
            for flags in [0, 0xff, 17, 34, 52, 51, 57, 58] {
                known_write(dialect, variant, flags);
            }
        }
    }
}

macro_rules! seed {
    ($name:literal) => {
        include_str!(concat!("../../corpus/sql_policy/", $name, ".sql"))
    };
}

#[test]
fn corpus_pins_read_write_and_rejection_outcomes() {
    use ExecutionMode::{ReadOnly, Write};
    let full = policy(0xff);
    let pg = SqlDialect::Postgres;
    check(
        &raw(pg, "-- named\nSELECT :id::bigint, :id::bigint"),
        ReadOnly,
        &full,
        None,
    )
    .unwrap();
    for sql in [
        seed!("named"),
        seed!("positional"),
        "SELECT $1",
        "SELECT * FROM pg_catalog.pg_class",
    ] {
        assert!(check(&raw(pg, sql), ReadOnly, &full, None).is_err());
    }
    for dialect in [SqlDialect::Sqlite, SqlDialect::MySql] {
        for sql in [
            seed!("read"),
            seed!("nested_read"),
            seed!("named"),
            seed!("positional"),
        ] {
            let d = raw(dialect, sql);
            check(&d, ReadOnly, &WritePolicy::default(), None).unwrap();
            sql_policy(sql.as_bytes());
        }
        for sql in [
            seed!("insert"),
            seed!("qualified"),
            seed!("update"),
            seed!("delete"),
        ] {
            let d = raw(dialect, sql);
            check(&d, Write, &full, None).unwrap();
            assert_eq!(check(&d, ReadOnly, &full, None).unwrap_err(), "SqlReadOnly");
            assert_eq!(
                check(&d, Write, &WritePolicy::default(), Some(&full)).unwrap_err(),
                "SqlWriteDenied"
            );
            assert_eq!(
                check(&d, Write, &full, Some(&WritePolicy::default())).unwrap_err(),
                "SqlWriteDenied"
            );
        }
        for (sql, code) in [
            (seed!("mixed"), "SqlParameters"),
            (seed!("missing"), "SqlParameters"),
            (seed!("unused"), "SqlParameters"),
            (seed!("numbered"), "SqlParameters"),
            (seed!("escaped"), "SqlUnsafeSyntax"),
            (seed!("wrong_table"), "SqlTableDenied"),
            (seed!("quoted_dot"), "SqlTableDenied"),
            (seed!("update_unscoped"), "SqlWhereRequired"),
            (seed!("delete_unscoped"), "SqlWhereRequired"),
            (seed!("multiple"), "SqlStatementCount"),
            (seed!("unsupported"), "SqlUnsafeSyntax"),
            (seed!("comment"), "SqlUnsafeSyntax"),
            (seed!("interpolation"), "SqlInterpolation"),
            (seed!("malformed"), "SqlSyntax"),
            (seed!("unterminated"), "SqlSyntax"),
            (seed!("locking"), "SqlUnsafeSyntax"),
        ] {
            let d = raw(dialect, sql);
            assert_eq!(
                check(&d, Write, &full, None).unwrap_err(),
                code,
                "{dialect:?} {sql}"
            );
            assert!(check(&d, ReadOnly, &full, None).is_err());
        }
        let nested = raw(dialect, seed!("nested_write"));
        for mode in [ReadOnly, Write] {
            assert!(check(&nested, mode, &full, None).is_err());
        }
        let case = raw(dialect, seed!("case"));
        assert_eq!(
            check(&case, Write, &full, None).is_ok(),
            dialect == SqlDialect::Sqlite
        );
    }
    check(
        &raw(SqlDialect::MySql, seed!("mysql_comment")),
        ReadOnly,
        &full,
        None,
    )
    .unwrap();
}

#[test]
fn inputs_are_bounded_and_dialect_mismatches_fail_closed() {
    sql_policy(&[b' '; LIMIT + 1]);
    let definition = raw(SqlDialect::MySql, "SELECT 1");
    let profile = DatasourceProfileSpec {
        dialect: SqlDialect::Sqlite,
        write_policy: policy(0xff),
        sensitive: false,
    };
    let errors = compile(&step(definition, profile)).err().unwrap();
    assert_eq!(
        errors[0].code,
        DiagnosticCode::Domain("SqlDatasource".into())
    );
}
