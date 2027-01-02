use super::*;
use Expected::{Unbound, Value};

macro_rules! seed {
    ($name:literal) => {
        include_bytes!(concat!("../../corpus/calc_differential/", $name, ".txt"))
    };
}

fn expected(data: &[u8]) -> Option<Expected> {
    let (_, tree, vars) = generate(data)?;
    reference(&tree, &vars)
}

#[test]
fn precedence_grouping_and_swaps_reach_the_engine() {
    let mut calls = Vec::new();
    check(seed!("precedence"), |source, vars| {
        calls.push(source.to_owned());
        evaluate(source, vars)
    });
    {
        for source in ["2 + 3 * 4", "(\t2 + (\t3 * 4 ) )", "4 * 3 + 2"] {
            assert!(calls.contains(&source.to_owned()));
        }
    }
    assert_eq!(expected(seed!("precedence")), Some(Value(14 * UNIT)));
}

#[test]
#[should_panic(expected = "transformation=Original")]
fn comparison_catches_a_successful_but_wrong_answer() {
    check(seed!("precedence"), |_, _| Ok(BigDecimal::from(20)));
}

#[test]
fn swapping_addition_and_multiplication_preserves_zero() {
    let data = seed!("signed_zero");
    assert_eq!(expected(data), Some(Value(0)));
    let mut sources = Vec::new();
    check(data, |source, vars| {
        {
            sources.push(source.to_owned());
        }
        evaluate(source, vars)
    });
    assert_eq!(
        sources,
        [
            "(-x + 0) * -1",
            "(\t(\t(\t-x ) + 0 ) * (\t-1 ) )",
            "-1 * (0 + -x)",
            "(-fresh + 0) * -1",
        ]
    );
}

#[test]
#[should_panic(expected = "observed=Err(ParseError")]
fn a_parse_failure_cannot_stand_in_for_a_lookup_error() {
    check(seed!("unbound"), |_, _| {
        Err(CalcError::ParseError("rejected".into()))
    });
}

#[test]
fn signed_binding_is_preserved_in_decimal_transformations() {
    let data = seed!("binding");
    assert_eq!(expected(data), Some(Value(-125_000)));
    let mut calls = 0;
    check(data, |source, vars| {
        assert_eq!(vars.get("x").or_else(|| vars.get("fresh")), Some(&-5));
        calls += 1;
        evaluate(source, vars)
    });
    assert_eq!(calls, 4);
    assert!(generate(b"x=2147483648 x").is_none());
}

#[test]
fn rename_moves_only_x_and_keeps_backticks_and_unrelated_names() {
    assert_eq!(expected(seed!("rename")), Some(Value(47 * UNIT)));
    let mut renamed = Vec::new();
    check(seed!("rename"), |source, vars| {
        if vars.contains_key("fresh") {
            assert_eq!(source, r"fresh - x1 + `x\`rate` + fresh * 茶");
            assert_eq!(vars["fresh"], 7);
            assert!(!vars.contains_key("x"));
            renamed.push(source.to_owned());
        }
        evaluate(source, vars)
    });
    assert_eq!(renamed.len(), 1);
}

#[test]
fn unary_signs_right_grouping_and_lookup_errors() {
    let (_, tree, vars) = generate(seed!("unary")).unwrap();
    assert_eq!(tree.render(Variant::Original, 0), "+(5 - -(8 - 3))");
    assert_eq!(reference(&tree, &vars), Some(Value(10 * UNIT)));
    calc_differential(seed!("unary"));
    {
        assert_eq!(expected(b"5 8 3 - -"), Some(Value(0)));
        assert_eq!(expected(seed!("unbound")), Some(Unbound));
        assert_eq!(
            evaluate("x + missing", &vars),
            Err(CalcError::EvalError("unbound missing".into()))
        );
    }
    calc_differential(b"5 8 3 - -");
    calc_differential(seed!("unbound"));
}

#[test]
fn exact_ranges_are_checked_at_every_node() {
    assert_eq!(expected(seed!("fixed")), Some(Value(300_000)));
    assert_eq!(
        expected(seed!("decimal_limit")),
        Some(Value(999_999_999_999_999_998))
    );
    assert_eq!(expected(b"0.25 0.004 *"), Some(Value(1000)));
    for data in [
        seed!("fixed").as_slice(),
        seed!("decimal_limit"),
        b"0.25 0.004 *",
    ] {
        calc_differential(data);
    }
    for data in [
        b"999999999999.999999 0.000001 + 1 -".as_slice(),
        b"0.0000001",
        b"0.000001 0.1 * 10 *",
        b"1e9",
        b"? 0.0000001 +",
        b"170141183460469231731687303715884105727",
    ] {
        assert_eq!(expected(data), None);
    }
}

#[test]
fn malformed_or_oversized_programs_are_rejected_whole() {
    for data in [b"".as_slice(), b"x 1", b"+", b"neg", b"x\xff", &[b'1'; 257]] {
        assert!(generate(data).is_none());
    }
    let deepest = format!("1{}", " neg".repeat(MAX_DEPTH - 1));
    assert!(generate(deepest.as_bytes()).is_some());
    assert!(generate(format!("{deepest} neg").as_bytes()).is_none());
    let mut full = "1".to_owned();
    for _ in 0..5 {
        full = format!("{full} {full} +");
    }
    assert_eq!(expected(full.as_bytes()), Some(Value(32 * UNIT)));
    assert!(generate(format!("{full} neg").as_bytes()).is_none());
}
