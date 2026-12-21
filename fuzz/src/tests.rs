use super::*;

#[test]
fn inputs_are_never_truncated_or_decoded_lossily() {
    assert_eq!(text("茶".as_bytes(), 3), Some("茶"));
    assert_eq!(text("茶".as_bytes(), 2), None);
    assert_eq!(text(b"1+\xff", 3), None);
    for check in [
        versioned_document,
        file_includes,
        sql_policy,
        sensitive_values,
        calc,
        calc_differential,
        typed_expression,
        http_condition,
        http_body,
        http_text,
        json_path,
        json_path_differential,
    ] {
        check(b"");
        check(b" \t\n");
        check(b"\xf0\x9f\x8d");
    }
}

#[test]
fn arithmetic_limits_apply_to_both_modes() {
    let chain = include_str!("../corpus/calc/token_limit.txt");
    let deep = include_str!("../corpus/calc/depth.txt");
    let padded = format!("{}1", " ".repeat(65535));
    for source in [chain, deep, &padded] {
        calc(source.as_bytes());
        assert!(Expression::parse(source).is_ok());
        assert!(Expression::parse_decimal(source, DecimalContext::default()).is_ok());
        // A leading unary plus adds one token, one level and one byte respectively.
        let over = format!("+{source}");
        calc(over.as_bytes());
        assert!(Expression::parse(&over).is_err());
        assert!(Expression::parse_decimal(&over, DecimalContext::default()).is_err());
    }
}

#[test]
fn decimal_and_legacy_seeds_have_distinct_expected_outcomes() {
    let decimal = |source| {
        Expression::parse_decimal(source, DecimalContext::default())
            .and_then(|expr| expr.evaluate_decimal(|name| binding(name).map(Into::into)))
    };
    let legacy = |source| {
        Expression::parse(source)
            .and_then(|expr| expr.evaluate(|name| binding(name).map(f64::from)))
    };
    let names = include_str!("../corpus/calc/references.txt");
    assert_eq!(legacy(names), Ok(0.0));
    assert_eq!(decimal(names).unwrap(), 0);
    let large = include_str!("../corpus/calc/integer.txt");
    assert_eq!(decimal(large).unwrap().to_string(), "9007199254740993.125");
    let overflow = include_str!("../corpus/calc/overflow.txt");
    assert!(legacy(overflow).is_err());
    assert!(decimal(overflow).is_ok());
    assert!(decimal(include_str!("../corpus/calc/scale.txt")).is_ok());
    assert!(decimal(include_str!("../corpus/calc/invalid_scale.txt")).is_err());
    for source in [
        include_str!("../corpus/calc/unclosed.txt"),
        include_str!("../corpus/calc/division.txt"),
    ] {
        assert!(legacy(source).is_err());
        assert!(decimal(source).is_err());
    }
}

#[test]
fn typed_rows_accept_crlf_and_preserve_literal_carriage_returns() {
    let expected = json!(["1:茶", "2:a\rb", "3:"]);
    for source in ["index+1\n茶\na\rb\n", "index+1\r\n茶\r\na\rb\r\n"] {
        assert_eq!(render_rows(source).unwrap().to_json(), expected);
    }
}

#[test]
fn typed_rows_bind_locals_and_share_an_evaluation_budget() {
    let rows = include_str!("../corpus/typed_expression/rows.txt");
    assert_eq!(
        render_rows(rows).unwrap().to_json(),
        json!(["1:一点", "2:二点", "3:three"])
    );
    assert!(render_rows(include_str!("../corpus/typed_expression/unbound.txt")).is_none());

    // Same legal formula, first below and then above 100,000 cumulative operations.
    let formula = include_str!("../corpus/calc/token_limit.txt");
    assert!(render_rows(&format!("{formula}\nx")).is_some());
    let many = format!("{formula}{}", "\nx".repeat(32));
    assert!(render_rows(&many).is_none());
    typed_expression(many.as_bytes());
}

#[test]
fn field_seeds_reach_the_writers_and_the_rejection_paths() {
    let condition = include_str!("../corpus/http_condition/nested.json");
    let body = include_str!("../corpus/http_body/object.json");
    let template = include_str!("../corpus/http_text/concat.json");
    assert!(parse_condition_expression(condition).unwrap().is_some());
    assert!(parse_body_expression(body).is_ok());
    assert!(parse_text_expression(template).is_ok());
    http_condition(condition.as_bytes());
    http_body(body.as_bytes());
    http_text(template.as_bytes());
    assert!(
        parse_condition_expression(include_str!("../corpus/http_condition/unfinished.txt"))
            .is_err()
    );
    assert!(parse_body_expression(include_str!("../corpus/http_body/malformed.txt")).is_err());
    assert!(parse_text_expression(include_str!("../corpus/http_text/malformed_ref.txt")).is_err());
}

#[test]
fn paths_distinguish_missing_values_from_invalid_syntax() {
    for (path, root, expected) in [
        (include_str!("../corpus/json_path/indexed.txt"), 0, json!(7)),
        (
            include_str!("../corpus/json_path/unicode.txt"),
            0,
            json!(false),
        ),
        (
            include_str!("../corpus/json_path/array.txt"),
            1,
            json!("first"),
        ),
    ] {
        assert_eq!(
            JsonPath::compile(path).unwrap().resolve(&ROOTS[root]),
            Ok(&expected)
        );
    }
    let missing = JsonPath::compile(include_str!("../corpus/json_path/missing.txt")).unwrap();
    assert!(missing.resolve(&ROOTS[0]).is_err());
    assert!(JsonPath::compile(include_str!("../corpus/json_path/large_index.txt")).is_err());
    assert!(JsonPath::compile(include_str!("../corpus/json_path/wildcard.txt")).is_err());
}
