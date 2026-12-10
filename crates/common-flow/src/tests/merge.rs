use super::*;
use crate::ValueReference as V;

fn literal(value: serde_json::Value) -> V {
    V::literal(FlowValue::from_json(value))
}

#[test]
fn merge_is_ordered_shallow_and_preserves_exact_native_values() {
    let original = FlowValue::from_json(json!({
        "delivery":{"city":"成都","zip":"610000"}, "items":[1,2], "coupon":7, "keep":true
    }));
    let before = original.to_typed_json();
    let merged = V::merge([
        V::literal(original.clone()),
        literal(json!({"delivery":{"city":"重庆"},"items":[3],"coupon":null})),
        literal(json!({"items":[]})),
    ])
    .constant_value()
    .unwrap();
    assert_eq!(
        merged.to_json(),
        json!({"delivery":{"city":"重庆"},"items":[],"coupon":null,"keep":true})
    );
    assert_eq!(original.to_typed_json(), before);
    assert_eq!(V::merge([]).constant_value().unwrap().to_json(), json!({}));
    assert_eq!(
        V::merge([V::literal(original.clone())]).constant_value(),
        Some(original)
    );
    for expected in [
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "12.3400000000000000000001"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::from(true),
        FlowValue::null(),
        FlowValue::new(FlowValueKind::Bytes(vec![1, 2])),
    ] {
        let merged = V::merge([
            literal(json!({"n":"old"})),
            V::object([("n", V::literal(expected.clone()))]),
        ]);
        let selected = V::get(merged, [ValuePathSegment::Key("n".into())], None)
            .constant_value()
            .unwrap();
        assert_eq!(selected.to_typed_json(), expected.to_typed_json());
    }
}

#[tokio::test]
async fn merge_composes_with_get_input_output_and_nested_scopes_without_mutation() {
    let base = FlowValue::from_json(
        json!({"delivery":{"city":"成都","zip":"610000"},"remark":"ordinary"}),
    );
    let merge = V::Scope {
        bindings: [("outer".into(), V::input("base"))].into(),
        value: Box::new(V::Scope {
            bindings: [("inner".into(), V::input("outer"))].into(),
            value: Box::new(V::merge([
                V::input("inner"),
                V::object([(
                    "delivery",
                    V::merge([
                        V::get(
                            V::input("inner"),
                            [ValuePathSegment::Key("delivery".into())],
                            None,
                        ),
                        literal(json!({"city":"重庆"})),
                    ]),
                )]),
            ])),
        }),
    };
    let mut flow = definition(vec![
        echo("first", merge),
        echo(
            "second",
            V::merge([
                V::step_output("first", "value"),
                literal(json!({"remark":null})),
            ]),
        ),
    ]);
    flow.inputs
        .push(FlowInputSpec::with_default("base", base.clone()));
    output(&mut flow, "original", V::input("base"));
    output(&mut flow, "result", V::step_output("second", "value"));
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(report.outputs["original"], base);
    assert_eq!(
        report.outputs["result"].to_json(),
        json!({"delivery":{"city":"重庆","zip":"610000"},"remark":null})
    );
}

#[tokio::test]
async fn merge_rejects_every_non_object_and_reports_operand_without_values() {
    for (value, kind) in [
        (FlowValue::null(), "Null"),
        (FlowValue::from(false), "Bool"),
        (FlowValue::from(7i64), "Int"),
        (
            FlowValue::from("1.5".parse::<bigdecimal::BigDecimal>().unwrap()),
            "Decimal",
        ),
        (FlowValue::from("merge-secret-canary"), "String"),
        (FlowValue::from_json(json!([])), "Array"),
        (FlowValue::new(FlowValueKind::Bytes(vec![0])), "Bytes"),
    ] {
        let expr = V::object([(
            "body",
            V::merge([literal(json!({})), V::literal(value), literal(json!({}))]),
        )]);
        let (events, report) = run(&definition(vec![echo("send", expr)]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures[0].failed_step, "send");
        assert!(report.failures[0].message.contains(&format!(
            "reads.value: object.body: merge[1]: expected Object, got {kind}"
        )));
        assert!(!format!("{events:?}").contains("merge-secret-canary"));
    }
    let failing = V::merge([
        V::object([(
            "field",
            V::Calc(calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap()),
        )]),
        literal(json!({"field":true})),
    ]);
    let (_, report) = run(&definition(vec![echo("read", failing)]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert!(report.failures[0]
        .message
        .contains("merge[0]: object.field"));
}

#[tokio::test]
async fn merge_never_clears_sensitivity_when_fields_or_entire_objects_are_replaced() {
    for override_value in [
        json!({"private":"public"}),
        json!({"private":null}),
        json!({"private":{}}),
    ] {
        let original =
            FlowValue::from_json(json!({"private":{"value":"merge-secret-canary"}})).sensitive();
        let mut flow = definition(vec![echo(
            "merged",
            V::merge([V::input("base"), literal(override_value)]),
        )]);
        flow.inputs.push(FlowInputSpec::required("base"));
        output(&mut flow, "result", V::step_output("merged", "value"));
        output(&mut flow, "original", V::input("base"));
        let mut session = environment();
        session.inputs.insert("base".into(), original.clone());
        let (events, report) = run(&flow, session).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(report.outputs["result"].is_sensitive());
        assert_eq!(report.outputs["original"], original);
        assert!(!format!("{events:?}").contains("merge-secret-canary"));
    }
    let expr = V::merge([
        literal(json!({"password":"merge-secret-canary"})),
        literal(json!({"password":null})),
    ]);
    assert!(expr.constant_value().unwrap().is_sensitive());
    let mut flow = definition(vec![echo("merged", expr)]);
    output(&mut flow, "result", V::step_output("merged", "value"));
    assert_eq!(plan(&flow).output_is_sensitive("result"), Some(true));
}

#[test]
fn merge_checks_overwritten_fields_unused_defaults_empty_loops_and_scope() {
    for invalid in [
        V::input("missing"),
        V::step_output("later", "value"),
        V::coalesce([]),
        V::Scope {
            bindings: BTreeMap::new(),
            value: Box::new(V::input("item")),
        },
    ] {
        let expr = V::merge([
            V::object([("field", invalid)]),
            literal(json!({"field":true})),
        ]);
        let unused = V::get(literal(json!({})), [], Some(expr.clone()));
        for value in [expr, unused] {
            let child = echo("read", value.clone());
            let mut empty = each(vec![child.clone()], LoopErrorPolicy::FailFast, 1);
            let StepAction::ForEach(body) = &mut empty.action else {
                unreachable!()
            };
            body.items = literal(json!([]));
            for steps in [vec![child], vec![empty]] {
                assert!(compile_flow(
                    &definition([steps, vec![echo("later", literal(json!({})))]].concat()),
                    &Default::default()
                )
                .is_err());
            }
            assert!(value.constant_value().is_none());
        }
    }
    let mut deep = literal(json!({}));
    for _ in 0..65 {
        deep = V::merge([deep]);
    }
    let errors = compile_flow(&definition(vec![echo("read", deep)]), &Default::default())
        .err()
        .unwrap();
    assert!(errors.iter().any(|e| e.message.contains("64 levels")));
}

#[tokio::test]
async fn merge_errors_keep_loop_indices_and_budget_exhaustion_prevents_domain_execution() {
    let mut loop_step = each(
        vec![echo("read", V::merge([V::input("item")]))],
        LoopErrorPolicy::Continue,
        2,
    );
    let StepAction::ForEach(body) = &mut loop_step.action else {
        unreachable!()
    };
    body.items = literal(json!([{}, null]));
    let (_, report) = run(&definition(vec![loop_step]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures[0].iteration[0].index, 1);
    assert!(report.failures[0]
        .message
        .contains("merge[0]: expected Object, got Null"));
    let huge = V::merge((0..100_000).map(|_| V::merge([])));
    let (events, report) = run(&definition(vec![echo("read", huge)]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert!(report.failures[0]
        .message
        .contains("expression operation budget exceeded"));
    assert!(events
        .iter()
        .all(|e| !matches!(e, FlowEvent::OutputExported { .. } | FlowEvent::Log { .. })));
}
