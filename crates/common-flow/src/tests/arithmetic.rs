use super::*;
use bigdecimal::{BigDecimal, RoundingMode};
use calc::{DecimalContext, Expression};
fn decimal(source: &str) -> BigDecimal {
    Expression::parse_decimal(source, DecimalContext::default())
        .unwrap()
        .evaluate_decimal(|_| unreachable!())
        .unwrap()
}
#[test]
fn decimal_arithmetic_is_exact_with_even_rounding() {
    assert_eq!(decimal("0.1 + 0.2"), "0.3".parse::<BigDecimal>().unwrap());
    assert_eq!(decimal("round(-2.5)"), BigDecimal::from(-2));
}
#[test]
fn decimal_division_precision_and_round_scale_contract() {
    let expression =
        Expression::parse_decimal("round(max / current, 4)", DecimalContext::default()).unwrap();
    assert_eq!(
        expression.variables().collect::<Vec<_>>(),
        vec!["max", "current"]
    );
    assert_eq!(
        expression
            .evaluate_decimal(|name| Ok(BigDecimal::from(if name == "max" { 1 } else { 3 })))
            .unwrap()
            .to_string(),
        "0.3333"
    );
    for (source, expected) in [
        ("round(1.23455, 4)", "1.2346"),
        ("round(1.23445, 4)", "1.2344"),
        ("round(-1.23455, 4)", "-1.2346"),
        ("round(1250, -2)", "1200"),
        ("1/3", "0.333333333333333333"),
        ("floor(-1.1)+ceil(1.1)", "0"),
    ] {
        assert_eq!(
            decimal(source),
            expected.parse::<BigDecimal>().unwrap(),
            "{source}"
        );
    }
    for mode in [
        RoundingMode::Up,
        RoundingMode::Down,
        RoundingMode::Ceiling,
        RoundingMode::Floor,
        RoundingMode::HalfUp,
        RoundingMode::HalfDown,
        RoundingMode::HalfEven,
    ] {
        for source in ["1.25", "-1.25", "1.251", "-1.249", "1.35"] {
            let context = DecimalContext {
                division_scale: 1,
                rounding: mode,
                ..Default::default()
            };
            let quotient = Expression::parse_decimal(&format!("{source}/1"), context)
                .unwrap()
                .evaluate_decimal(|_| unreachable!())
                .unwrap();
            assert_eq!(
                quotient,
                source
                    .parse::<BigDecimal>()
                    .unwrap()
                    .with_scale_round(1, mode)
            );
        }
    }
    for expression in ["1/0", "round(1, 1.5)", "round(1, 1001)"] {
        assert!(
            Expression::parse_decimal(expression, DecimalContext::default())
                .unwrap()
                .evaluate_decimal(|_| unreachable!())
                .is_err()
        );
    }
    let ctx = DecimalContext {
        precision: 3,
        ..Default::default()
    };
    assert!(Expression::parse_decimal("999+2", ctx)
        .unwrap()
        .evaluate_decimal(|_| unreachable!())
        .is_err());
    assert!(Expression::parse_decimal("1e999999", ctx).is_err());
    assert!(Expression::parse_decimal(
        "1",
        DecimalContext {
            precision: 0,
            ..ctx
        }
    )
    .is_err());
}

#[tokio::test]
async fn decimal_text_formatting_and_dotted_input_precedence_are_preserved() {
    let mut flow = definition(vec![
        echo(
            "text",
            ValueReference::String(TextTemplate::parts([TemplatePart::Calc(
                Expression::parse("1e-8").unwrap(),
            )])),
        ),
        echo(
            "number",
            ValueReference::Calc(Expression::parse("a.b + 1").unwrap()),
        ),
    ]);
    flow.inputs
        .push(FlowInputSpec::with_default("a.b", decimal("2.5")));
    output(
        &mut flow,
        "text",
        ValueReference::step_output("text", "value"),
    );
    output(
        &mut flow,
        "number",
        ValueReference::step_output("number", "value"),
    );
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outputs["text"].to_json(), json!("1E-8"));
    assert_eq!(
        report.outputs["number"].value(),
        FlowValue::from("3.5".parse::<BigDecimal>().unwrap()).value()
    );
    let mut flow = definition(vec![echo(
        "decimal",
        ValueReference::Calc(
            Expression::parse_decimal("amount + 1", DecimalContext::default()).unwrap(),
        ),
    )]);
    flow.inputs
        .push(FlowInputSpec::with_default("amount", "2.5"));
    assert_eq!(
        run(&flow, environment()).await.1.outcome,
        RunOutcome::Failed
    );
}
