use super::*;
use crate::ValuePathSegment::{Index, Key};

fn key(name: &str) -> ValuePathSegment {
    Key(name.into())
}
fn literal(value: serde_json::Value) -> ValueReference {
    ValueReference::literal(FlowValue::from_json(value))
}
fn get(value: ValueReference, path: Vec<ValuePathSegment>) -> ValueReference {
    ValueReference::get(value, path, None)
}
fn division_by_zero() -> ValueReference {
    ValueReference::Calc(calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap())
}

#[test]
fn get_keeps_native_types_special_keys_and_empty_paths() {
    let values = [
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "1234567890.000000000000000000123400"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::from(true),
        FlowValue::null(),
        FlowValue::from("text"),
        FlowValue::new(FlowValueKind::Bytes(vec![0, 255])),
        FlowValue::from_json(json!([1, false])),
        FlowValue::from_json(json!({"nested": [null]})),
    ];
    for expected in values {
        let source = ValueReference::object([(
            "a.b/c",
            ValueReference::array([
                ValueReference::literal(expected.clone()),
                ValueReference::literal(expected.clone()),
            ]),
        )]);
        for index in [0, 1] {
            let actual = get(source.clone(), vec![key("a.b/c"), Index(index)])
                .constant_value()
                .unwrap();
            assert_eq!(actual.to_typed_json(), expected.to_typed_json());
        }
        assert_eq!(
            get(source.clone(), vec![]).constant_value(),
            source.constant_value()
        );
    }
    assert_eq!(
        get(literal(json!({"0": {"": 42}})), vec![key("0"), key("")])
            .constant_value()
            .unwrap()
            .value(),
        &FlowValueKind::Int(42)
    );
    // Nested get and arbitrary computed sources use the same typed evaluator.
    let computed = get(
        ValueReference::object([(
            "n",
            ValueReference::Calc(
                calc::Expression::parse_decimal("0.1 + 0.2", Default::default()).unwrap(),
            ),
        )]),
        vec![key("n")],
    );
    assert_eq!(
        get(computed, vec![]).constant_value().unwrap().value(),
        &FlowValueKind::Decimal("0.3".parse().unwrap())
    );
}

#[test]
fn get_defaults_are_lazy_and_null_is_available_to_both_get_and_coalesce() {
    for path in [vec![], vec![key("present")]] {
        let source = literal(json!({"present": null}));
        let expr = ValueReference::get(source.clone(), path.clone(), Some(division_by_zero()));
        assert_eq!(expr.constant_value(), get(source, path).constant_value());
    }
    let null = ValueReference::get(
        literal(json!({"present": null})),
        [key("present")],
        Some(literal(json!("fallback"))),
    );
    assert_eq!(
        ValueReference::coalesce([null, literal(json!("next"))])
            .constant_value()
            .unwrap(),
        FlowValue::null()
    );
    for (source, path) in [
        (json!({}), vec![key("missing"), key("nested")]),
        (json!([1]), vec![Index(1)]),
        (json!([]), vec![Index(u64::MAX)]),
    ] {
        let default = ValueReference::object([("answer", literal(json!(false)))]);
        assert_eq!(
            ValueReference::get(literal(source), path, Some(default.clone())).constant_value(),
            default.constant_value()
        );
    }
}

#[tokio::test]
async fn get_distinguishes_missing_bounds_and_types_without_disclosing_values() {
    for (source, path, expected) in [
        (json!({}), vec![key("missing")], "missing object key"),
        (json!([]), vec![Index(0)], "array index out of bounds"),
        (
            json!({"0": 1}),
            vec![Index(0)],
            "expected Array, got Object",
        ),
        (json!([1]), vec![key("0")], "expected Object, got Array"),
        (
            json!({"nested": null}),
            vec![key("nested"), key("id")],
            "expected Object, got Null",
        ),
        (
            json!({"nested": "sensitive-canary"}),
            vec![key("nested"), Index(0)],
            "expected Array, got String",
        ),
        (json!(42), vec![key("id")], "expected Object, got Int"),
    ] {
        for default in [None, Some(literal(json!("fallback")))] {
            if default.is_some() && !expected.starts_with("expected") {
                continue;
            }
            let flow = definition(vec![echo(
                "read",
                ValueReference::object([(
                    "selected",
                    ValueReference::get(literal(source.clone()), path.clone(), default),
                )]),
            )]);
            let (events, report) = run(&flow, environment()).await;
            assert_eq!(report.outcome, RunOutcome::Failed);
            let failure = &report.failures[0];
            assert_eq!(failure.failed_step, "read");
            assert!(
                failure
                    .message
                    .contains("reads.value: object.selected: get.path["),
                "{}",
                failure.message
            );
            assert!(failure.message.contains(expected), "{}", failure.message);
            assert!(!format!("{events:?}").contains("sensitive-canary"));
        }
    }
}

#[tokio::test]
async fn get_preserves_input_output_and_nested_scope_bindings() {
    let source = ValueReference::Scope {
        bindings: [("outer".into(), ValueReference::input("payload"))].into(),
        value: Box::new(ValueReference::Scope {
            bindings: [(
                "inner".into(),
                get(ValueReference::input("outer"), vec![key("nested")]),
            )]
            .into(),
            value: Box::new(get(ValueReference::input("inner"), vec![key("id")])),
        }),
    };
    let mut flow = definition(vec![
        echo("first", source),
        echo(
            "second",
            get(ValueReference::step_output("first", "value"), vec![]),
        ),
    ]);
    flow.inputs.push(FlowInputSpec::with_default(
        "payload",
        FlowValue::from_json(json!({"nested":{"id":17}})),
    ));
    output(
        &mut flow,
        "id",
        ValueReference::step_output("second", "value"),
    );
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(report.outputs["id"].value(), &FlowValueKind::Int(17));
}

#[test]
fn unused_get_defaults_and_empty_loop_bodies_still_validate_references_and_structure() {
    for invalid in [
        ValueReference::input("undeclared"),
        ValueReference::step_output("later", "value"),
        ValueReference::coalesce([]),
        ValueReference::Scope {
            bindings: BTreeMap::new(),
            value: Box::new(get(ValueReference::input("item"), vec![])),
        },
    ] {
        let expr = ValueReference::get(literal(json!({"id":1})), [key("id")], Some(invalid));
        let child = echo("read", expr.clone());
        let mut empty = each(vec![child.clone()], LoopErrorPolicy::FailFast, 1);
        let StepAction::ForEach(body) = &mut empty.action else {
            unreachable!()
        };
        body.items = literal(json!([]));
        for steps in [vec![child], vec![empty]] {
            let flow = definition([steps, vec![echo("later", literal(json!(42)))]].concat());
            assert!(compile_flow(&flow, &Default::default()).is_err());
        }
        assert!(expr.constant_value().is_none());
    }
    // A loop binding cannot escape through get's unused default branch.
    let flow = definition(vec![
        each(
            vec![echo("inside", literal(json!(0)))],
            LoopErrorPolicy::FailFast,
            2,
        ),
        echo(
            "outside",
            ValueReference::get(literal(json!({})), [], Some(ValueReference::input("item"))),
        ),
    ]);
    assert!(compile_flow(&flow, &Default::default()).is_err());
}

#[test]
fn get_value_and_default_share_the_existing_depth_limit() {
    for in_default in [false, true] {
        let mut expr = literal(json!(null));
        for _ in 0..65 {
            expr = if in_default {
                ValueReference::get(literal(json!({})), [], Some(expr))
            } else {
                get(expr, vec![])
            };
        }
        let errors = compile_flow(&definition(vec![echo("read", expr)]), &Default::default())
            .err()
            .unwrap();
        assert!(errors.iter().any(|e| e.message.contains("64 levels")));
    }
}

#[tokio::test]
async fn get_taints_selected_siblings_empty_paths_and_both_default_branches() {
    let private = ValueReference::literal(
        FlowValue::from_json(json!({"public": 1, "private": "secret-canary"})).sensitive(),
    );
    for expr in [
        get(private.clone(), vec![key("public")]),
        get(private.clone(), vec![]),
        ValueReference::get(private, [key("missing")], Some(literal(json!(42)))),
        ValueReference::get(
            literal(json!({"public":1})),
            [key("public")],
            Some(ValueReference::literal(
                FlowValue::from("secret-canary").sensitive(),
            )),
        ),
        get(
            literal(json!({"public":1,"password":"secret-canary"})),
            vec![key("public")],
        ),
    ] {
        let value = expr.constant_value().unwrap();
        assert!(value.is_sensitive());
        let mut flow = definition(vec![echo("read", expr)]);
        output(
            &mut flow,
            "result",
            ValueReference::step_output("read", "value"),
        );
        assert_eq!(plan(&flow).output_is_sensitive("result"), Some(true));
        let (events, report) = run(&flow, environment()).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(report.outputs["result"].is_sensitive());
        assert!(!format!("{events:?}").contains("secret-canary"));
    }
    let mut flow = definition(vec![echo(
        "read",
        get(ValueReference::input("source"), vec![key("public")]),
    )]);
    flow.inputs.push(FlowInputSpec::required("source"));
    output(
        &mut flow,
        "result",
        ValueReference::step_output("read", "value"),
    );
    let mut session = environment();
    session.inputs.insert(
        "source".into(),
        FlowValue::from_json(json!({"public":false})).sensitive(),
    );
    let (_, report) = run(&flow, session).await;
    assert!(report.outputs["result"].is_sensitive());
}

#[tokio::test]
async fn output_failure_respects_runtime_sensitivity_and_keeps_public_diagnostics() {
    let mut flow = definition(vec![echo("copy", ValueReference::input("source"))]);
    flow.inputs.push(FlowInputSpec::required("source"));
    output(&mut flow, "label", ValueReference::literal("visible"));
    output(
        &mut flow,
        "last",
        get(
            ValueReference::step_output("copy", "value"),
            vec![key("missing")],
        ),
    );
    assert_eq!(plan(&flow).output_is_sensitive("last"), Some(false));
    for sensitive in [false, true] {
        let mut session = environment();
        let input = FlowValue::from("synthetic");
        session.inputs.insert(
            "source".into(),
            if sensitive { input.sensitive() } else { input },
        );
        let (events, report) = run(&flow, session).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.outputs["label"].inspection(), "visible");
        assert!(!report.outputs.contains_key("last"));
        let failure = &report.failures[0];
        assert_eq!(failure.code, "UnavailableOutput");
        if sensitive {
            assert_eq!(failure.message, "[REDACTED]");
            assert!(!serde_json::to_string(&events).unwrap().contains("missing"));
        } else {
            assert!(failure.message.contains("missing"));
        }
    }
}

#[tokio::test]
async fn get_failure_retains_input_iteration_index_and_field_path() {
    let mut each = each(
        vec![echo(
            "read",
            get(ValueReference::input("item"), vec![key("skuId")]),
        )],
        LoopErrorPolicy::Continue,
        2,
    );
    let StepAction::ForEach(body) = &mut each.action else {
        unreachable!()
    };
    body.items = literal(json!([{"skuId":1}, {}]));
    let (_, report) = run(&definition(vec![each]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].iteration[0].index, 1);
    assert!(report.failures[0].message.contains("$[\"skuId\"]"));
}

#[tokio::test]
async fn fallback_observation_preserves_short_circuit_and_suppresses_sensitive_choices() {
    use ValueReference as V;
    let present = V::get(
        literal(json!({"x": null})),
        [key("x")],
        Some(V::input("$uuid")),
    );
    let missing = V::get(literal(json!({})), [key("x")], Some(V::input("$randomInt")));
    let mut flow = definition(vec![
        echo(
            "public",
            V::array([V::coalesce([present, V::input("$uuid")]), missing]),
        ),
        echo(
            "private",
            V::coalesce([V::input("protected"), V::input("$guid")]),
        )
        .when(ConditionExpr::Eq(
            V::input("protected"),
            V::literal("privateValue"),
        )),
    ]);
    flow.inputs
        .push(FlowInputSpec::with_default("protected", "privateValue").sensitive());
    let random = Arc::new(TestRandom::default());
    let mut env = environment();
    env.random = random.clone();
    let (result, records) = observed(&flow, env).await;
    assert_eq!(result, run(&flow, environment()).await);
    assert_eq!(random.next.load(Ordering::SeqCst), 1);
    let decisions: Vec<_> = records
        .iter()
        .filter_map(|o| match o {
            Observation::Decision {
                operator, result, ..
            } => Some((*operator, *result)),
            _ => None,
        })
        .collect();
    assert_eq!(
        decisions,
        [
            (Operator::Get, DecisionResult::Found),
            (Operator::Coalesce, DecisionResult::Selected(0)),
            (Operator::Get, DecisionResult::Default),
            (Operator::Eq, DecisionResult::Redacted),
        ]
    );
    let debug = format!("{records:?}");
    assert!(!debug.contains("protected") && !debug.contains("privateValue"));
}

#[tokio::test]
async fn skipped_private_output_still_protects_the_fallback_selection() {
    use ValueReference as V;
    let producer = mock(
        "source",
        Reads::new(),
        &[("hidden", true)],
        |_| unreachable!(),
    )
    .when(ConditionExpr::Eq(V::literal(false), V::literal(true)));
    let consumer = echo(
        "consumer",
        V::coalesce([V::step_output("source", "hidden"), V::literal(10_i64)]),
    );
    let ((_, report), observations) =
        observed(&definition(vec![producer, consumer]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(!observations.iter().any(|o| matches!(
        o,
        Observation::Decision {
            operator: Operator::Coalesce,
            ..
        } | Observation::Read { .. }
    )));
}
