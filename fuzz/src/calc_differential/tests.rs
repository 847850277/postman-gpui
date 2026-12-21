use super::*;
use ArithmeticMode::LegacyF64;
use Expected::{NegativeZero, Unbound, Value};

macro_rules! seed {
    ($name:literal) => {
        include_bytes!(concat!("../../corpus/calc_differential/", $name, ".txt"))
    };
}

fn expected(data: &[u8], mode: ArithmeticMode) -> Option<Expected> {
    let (_, tree, vars) = generate(data)?;
    reference(&tree, &vars, mode)
}

#[test]
fn precedence_grouping_and_swaps_reach_both_engines() {
    let mut calls = Vec::new();
    check(seed!("precedence"), |source, vars, mode| {
        calls.push((mode, source.to_owned()));
        evaluate(source, vars, mode)
    });
    for mode in [LegacyF64, decimal_mode()] {
        for source in ["2 + 3 * 4", "(\t2 + (\t3 * 4 ) )", "4 * 3 + 2"] {
            assert!(calls.contains(&(mode, source.to_owned())));
        }
    }
    assert_eq!(expected(seed!("precedence"), LegacyF64), Some(Value(14)));
    assert_eq!(
        expected(seed!("precedence"), decimal_mode()),
        Some(Value(14 * UNIT))
    );
}

#[test]
#[should_panic(expected = "expected=Ok(Legacy(14.0)) observed=Ok(Legacy(20.0))")]
fn comparison_catches_a_successful_but_wrong_answer() {
    check(seed!("precedence"), |_, _, _| Ok(Answer::Legacy(20.0)));
}

#[test]
fn legacy_zero_signs_survive_each_operation() {
    for (input, zero) in [
        ("0", Value(0)),
        ("x=-0 x", Value(0)),
        ("0 neg", NegativeZero),
        ("0 neg pos", NegativeZero),
        ("0 neg neg", Value(0)),
        ("0 0 +", Value(0)),
        ("0 neg 0 +", Value(0)),
        ("0 0 neg +", Value(0)),
        ("0 neg 0 neg +", NegativeZero),
        ("x x neg +", Value(0)),
        ("0 0 -", Value(0)),
        ("0 neg 0 -", NegativeZero),
        ("0 0 neg -", Value(0)),
        ("0 neg 0 neg -", Value(0)),
        ("x1 x1 -", Value(0)),
        ("0 0 *", Value(0)),
        ("0 0 neg *", NegativeZero),
        ("0 neg 0 *", NegativeZero),
        ("0 neg 0 neg *", Value(0)),
        ("0 1 neg *", NegativeZero),
        ("0 neg 1 *", NegativeZero),
        ("0 neg 1 neg *", Value(0)),
        ("0 x1 *", NegativeZero),
    ] {
        let data = input.as_bytes();
        assert_eq!(expected(data, LegacyF64), Some(zero), "{input}");
        assert_eq!(expected(data, decimal_mode()), Some(Value(0)), "{input}");
        calc_differential(data);
    }
}

#[test]
fn swapping_addition_and_multiplication_preserves_negative_zero() {
    let data = seed!("signed_zero");
    assert_eq!(expected(data, LegacyF64), Some(NegativeZero));
    let mut sources = Vec::new();
    check(data, |source, vars, mode| {
        if mode == LegacyF64 {
            sources.push(source.to_owned());
        }
        evaluate(source, vars, mode)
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
#[should_panic(expected = "input=\"0 neg\\n\" expected=Ok(Legacy(-0.0))")]
fn comparison_catches_lost_negative_zero_and_reports_the_input() {
    check(b"0 neg\n", |_, _, _| Ok(Answer::Legacy(0.0)));
}

#[test]
#[should_panic(expected = "observed=Err(ParseError")]
fn a_parse_failure_cannot_stand_in_for_a_lookup_error() {
    check(seed!("unbound"), |_, _, _| {
        Err(CalcError::ParseError("rejected".into()))
    });
}

#[test]
fn signed_binding_is_preserved_in_decimal_transformations() {
    let data = seed!("binding");
    assert_eq!(expected(data, LegacyF64), None);
    assert_eq!(expected(data, decimal_mode()), Some(Value(-125_000)));
    let mut calls = 0;
    check(data, |source, vars, mode| {
        assert_eq!(mode, decimal_mode());
        assert_eq!(vars.get("x").or_else(|| vars.get("fresh")), Some(&-5));
        calls += 1;
        evaluate(source, vars, mode)
    });
    assert_eq!(calls, 4);
    assert!(generate(b"x=2147483648 x").is_none());
}

#[test]
fn rename_moves_only_x_and_keeps_backticks_and_unrelated_names() {
    assert_eq!(expected(seed!("rename"), LegacyF64), Some(Value(47)));
    let mut renamed = Vec::new();
    check(seed!("rename"), |source, vars, mode| {
        if vars.contains_key("fresh") {
            assert_eq!(source, r"fresh - x1 + `x\`rate` + fresh * 茶");
            assert_eq!(vars["fresh"], 7);
            assert!(!vars.contains_key("x"));
            renamed.push(mode);
        }
        evaluate(source, vars, mode)
    });
    assert_eq!(renamed, [LegacyF64, decimal_mode()]);
}

#[test]
fn unary_signs_right_grouping_and_lookup_errors() {
    let (_, tree, vars) = generate(seed!("unary")).unwrap();
    assert_eq!(tree.render(Variant::Original, 0), "+(5 - -(8 - 3))");
    assert_eq!(reference(&tree, &vars, LegacyF64), Some(Value(10)));
    calc_differential(seed!("unary"));
    for mode in [LegacyF64, decimal_mode()] {
        assert_eq!(expected(b"5 8 3 - -", mode), Some(Value(0)));
        assert_eq!(expected(seed!("unbound"), mode), Some(Unbound));
        assert_eq!(
            evaluate("x + missing", &vars, mode),
            Err(CalcError::EvalError("unbound missing".into()))
        );
    }
    calc_differential(b"5 8 3 - -");
    calc_differential(seed!("unbound"));
}

#[test]
fn exact_ranges_are_checked_at_every_node() {
    assert_eq!(
        expected(seed!("legacy_limit"), LegacyF64),
        Some(Value(1 << 53))
    );
    assert_eq!(expected(seed!("legacy_limit"), decimal_mode()), None);
    assert_eq!(expected(b"9007199254740992 1 + 1 -", LegacyF64), None);
    assert_eq!(expected(seed!("fixed"), LegacyF64), None);
    assert_eq!(
        expected(seed!("fixed"), decimal_mode()),
        Some(Value(300_000))
    );
    assert_eq!(
        expected(seed!("decimal_limit"), decimal_mode()),
        Some(Value(999_999_999_999_999_998))
    );
    assert_eq!(expected(b"0.25 0.004 *", decimal_mode()), Some(Value(1000)));
    for data in [
        seed!("fixed").as_slice(),
        seed!("legacy_limit"),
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
        assert_eq!(expected(data, decimal_mode()), None);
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
    assert_eq!(expected(full.as_bytes(), LegacyF64), Some(Value(32)));
    assert!(generate(format!("{full} neg").as_bytes()).is_none());
}
