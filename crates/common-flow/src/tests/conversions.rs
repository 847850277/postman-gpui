use super::*;
use bigdecimal::BigDecimal;

fn convert(value: impl Into<FlowValue>, kind: ValueConversion) -> ValueReference {
    ValueReference::Convert {
        value: Box::new(ValueReference::literal(value)),
        kind,
    }
}
fn encoded(text: impl Into<FlowValue>, mode: UrlEncoding) -> ValueReference {
    ValueReference::UrlEncode {
        value: Box::new(ValueReference::literal(text)),
        mode,
    }
}

#[test]
fn exact_casts_preserve_identifiers_and_reject_invalid_or_lossy_conversions() {
    for integer in [
        i128::MIN,
        i128::MAX,
        9_007_199_254_740_993,
        9_223_372_036_854_775_807,
    ] {
        let text = convert(integer, ValueConversion::String)
            .constant_value()
            .unwrap();
        assert_eq!(text.value(), &FlowValueKind::String(integer.to_string()));
        assert_eq!(
            convert(text, ValueConversion::Int)
                .constant_value()
                .unwrap(),
            FlowValue::from(integer)
        );
        let decimal = convert(integer, ValueConversion::Decimal)
            .constant_value()
            .unwrap();
        assert_eq!(
            decimal.value(),
            &FlowValueKind::Decimal(BigDecimal::from(integer))
        );
        assert_eq!(
            convert(decimal, ValueConversion::Int)
                .constant_value()
                .unwrap(),
            FlowValue::from(integer)
        );
    }
    assert_eq!(
        convert("00042", ValueConversion::String)
            .constant_value()
            .unwrap()
            .to_json(),
        serde_json::json!("00042")
    );
    assert_eq!(
        convert("+00042", ValueConversion::Int)
            .constant_value()
            .unwrap(),
        42_i64.into()
    );
    let exact = "12345678901234567890.000000000000000001";
    let decimal = convert(exact, ValueConversion::Decimal)
        .constant_value()
        .unwrap();
    assert_eq!(
        convert(decimal, ValueConversion::String)
            .constant_value()
            .unwrap()
            .to_json(),
        serde_json::json!(exact)
    );
    for bad in [
        "170141183460469231731687303715884105728",
        "-170141183460469231731687303715884105729",
        "1.0",
        "1e2",
        " 1",
        "1 ",
        "NaN",
        "inf",
        "",
    ] {
        assert!(
            convert(bad, ValueConversion::Int)
                .constant_value()
                .is_none(),
            "{bad}"
        );
    }
    for bad in [
        "1e4097",
        "1e-4097",
        "1e99999999999999999",
        "NaN",
        "Infinity",
        "1_000",
        "0x10",
        " 1.0",
        "1e2e3",
    ] {
        assert!(
            convert(bad, ValueConversion::Decimal)
                .constant_value()
                .is_none(),
            "{bad}"
        );
    }
    assert!(convert("9".repeat(4097), ValueConversion::Decimal)
        .constant_value()
        .is_none());
    for value in [
        BigDecimal::from(1).with_scale(4097),
        "1.5".parse().unwrap(),
        "1e39".parse().unwrap(),
    ] {
        assert!(convert(value, ValueConversion::Int)
            .constant_value()
            .is_none());
    }
    for value in [
        FlowValue::null(),
        FlowValue::from_json(serde_json::json!([])),
        FlowValue::from_json(serde_json::json!({})),
    ] {
        assert!(convert(value, ValueConversion::String)
            .constant_value()
            .is_none());
    }
    for text in ["1e4096", "1e-4096", ".5", "1.", "-0.000"] {
        assert!(
            convert(text, ValueConversion::Decimal)
                .constant_value()
                .is_some(),
            "{text}"
        );
    }
}

#[test]
fn percent_encoding_has_explicit_component_and_form_semantics_and_taint() {
    let raw = "a +%&=/é~*";
    for (mode, expected) in [
        (UrlEncoding::Component, "a%20%2B%25%26%3D%2F%C3%A9~%2A"),
        (UrlEncoding::Form, "a+%2B%25%26%3D%2F%C3%A9%7E*"),
    ] {
        let value = encoded(FlowValue::from(raw).sensitive(), mode)
            .constant_value()
            .unwrap();
        assert!(value.is_sensitive());
        assert_eq!(value.to_json(), serde_json::json!(expected));
        assert!(!serde_json::to_string(&value).unwrap().contains(expected));
        assert_eq!(
            encoded("", mode).constant_value().unwrap().to_json(),
            serde_json::json!("")
        );
        assert_eq!(
            encoded("%20", mode).constant_value().unwrap().to_json(),
            serde_json::json!("%2520")
        );
    }
    assert!(encoded(1_i64, UrlEncoding::Component)
        .constant_value()
        .is_none());
    assert!(encoded("x".repeat(1_048_577), UrlEncoding::Form)
        .constant_value()
        .is_none());
    for kind in [
        ValueConversion::String,
        ValueConversion::Int,
        ValueConversion::Decimal,
    ] {
        assert!(convert(FlowValue::from("42").sensitive(), kind)
            .constant_value()
            .unwrap()
            .is_sensitive());
    }
}

#[tokio::test]
async fn conversion_errors_never_echo_operands_and_references_remain_checked() {
    let flow = definition(vec![echo(
        "cast",
        ValueReference::Convert {
            value: Box::new(ValueReference::literal(
                FlowValue::from("synthetic-conversion-secret").sensitive(),
            )),
            kind: ValueConversion::Int,
        },
    )]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("synthetic-conversion-secret"));
    let invalid = definition(vec![echo(
        "cast",
        ValueReference::Convert {
            value: Box::new(ValueReference::input("missing")),
            kind: ValueConversion::Int,
        },
    )]);
    assert!(compile_flow(&invalid, &Default::default()).is_err());
}
