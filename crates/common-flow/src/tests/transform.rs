use super::*;
use crate::ValueReference as V;

fn literal(value: serde_json::Value) -> V {
    V::literal(FlowValue::from_json(value))
}
fn field(value: V, key: &str) -> V {
    V::get(value, [ValuePathSegment::Key(key.into())], None)
}
fn truth(value: bool) -> ConditionExpr {
    ConditionExpr::Eq(V::literal(value), V::literal(true))
}
fn map(items: V, value: V) -> V {
    V::map(items, "item", Some("index".into()), 1000, value)
}

#[test]
fn transforms_preserve_native_types_order_duplicates_and_null_positions() {
    let values = vec![
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "12.340000000000000001"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::from(true),
        FlowValue::null(),
        FlowValue::from_json(json!({"a":[1,null]})),
        FlowValue::new(FlowValueKind::Bytes(vec![1, 2])),
        FlowValue::from(true),
    ];
    let input = FlowValue::new(FlowValueKind::Array(values));
    let before = input.to_typed_json();
    for expr in [
        map(V::literal(input.clone()), V::input("item")),
        V::filter(V::literal(input.clone()), "item", 7, truth(true)),
    ] {
        assert_eq!(expr.constant_value().unwrap().to_typed_json(), before);
    }
    assert_eq!(input.to_typed_json(), before);
    for expr in [
        map(literal(json!([])), V::input("item")),
        V::filter(literal(json!([1, 2])), "item", 2, truth(false)),
    ] {
        assert_eq!(expr.constant_value().unwrap().to_json(), json!([]));
    }
    assert_eq!(
        map(literal(json!([1, 2, 3])), V::literal(FlowValue::null()))
            .constant_value()
            .unwrap()
            .to_json(),
        json!([null, null, null])
    );
    assert_eq!(
        map(
            literal(json!([10, 20])),
            V::object([
                ("index", V::input("index")),
                ("value", V::array([V::input("item")]))
            ])
        )
        .constant_value()
        .unwrap()
        .to_json(),
        json!([{"index":0,"value":[10]},{"index":1,"value":[20]}])
    );
}

#[test]
fn filter_reuses_compound_comparisons_without_changing_elements() {
    let items = literal(json!([
        {"selected":true,"stock":2,"quantity":2},
        {"selected":false,"stock":4,"quantity":2},
        {"selected":true,"stock":1,"quantity":2},
        {"selected":true,"stock":2,"quantity":2}
    ]));
    let condition = ConditionExpr::And(vec![
        ConditionExpr::Or(vec![
            truth(false),
            ConditionExpr::Eq(field(V::input("item"), "selected"), V::literal(true)),
        ]),
        ConditionExpr::Gte(
            field(V::input("item"), "stock"),
            field(V::input("item"), "quantity"),
        ),
    ]);
    assert_eq!(
        V::filter(items, "item", 4, condition)
            .constant_value()
            .unwrap()
            .to_json(),
        json!([{"selected":true,"stock":2,"quantity":2},{"selected":true,"stock":2,"quantity":2}])
    );
}

#[tokio::test]
async fn nested_bindings_shadow_like_for_each_and_only_apply_to_the_body() {
    let expr = map(
        V::input("item"),
        V::object([
            ("outer", V::input("item")),
            (
                "inner",
                map(
                    V::input("item"),
                    V::array([V::input("item"), V::input("index")]),
                ),
            ),
        ]),
    );
    let mut flow = definition(vec![echo("read", expr)]);
    flow.inputs.push(FlowInputSpec::with_default(
        "item",
        FlowValue::from_json(json!([[7, 8], [9]])),
    ));
    output(&mut flow, "result", V::step_output("read", "value"));
    output(&mut flow, "original", V::input("item"));
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(
        report.outputs["result"].to_json(),
        json!([
            {"outer":[7,8],"inner":[[7,0],[8,1]]}, {"outer":[9],"inner":[[9,0]]}
        ])
    );
    assert_eq!(report.outputs["original"].to_json(), json!([[7, 8], [9]]));
    let scoped = V::Scope {
        bindings: [("rows".into(), literal(json!([3, 4])))].into(),
        value: Box::new(map(
            V::input("rows"),
            V::Scope {
                bindings: [("n".into(), V::input("item"))].into(),
                value: Box::new(V::input("n")),
            },
        )),
    };
    assert_eq!(scoped.constant_value().unwrap().to_json(), json!([3, 4]));
    let outer = V::map(
        literal(json!([3, 4])),
        "outer",
        None,
        2,
        map(
            literal(json!([1])),
            V::array([V::input("outer"), V::input("item")]),
        ),
    );
    assert_eq!(
        outer.constant_value().unwrap().to_json(),
        json!([[[3, 1]], [[4, 1]]])
    );
}

#[tokio::test]
async fn transform_errors_include_types_nested_indices_and_never_run_the_domain() {
    for value in [
        json!(null),
        json!(true),
        json!(2),
        json!(1.5),
        json!({}),
        json!("transform-secret-canary"),
    ] {
        for expr in [
            map(literal(value.clone()), V::input("item")),
            V::filter(literal(value.clone()), "item", 1, truth(true)),
        ] {
            let (events, report) = run(&definition(vec![echo("send", expr)]), environment()).await;
            assert_eq!(report.outcome, RunOutcome::Failed);
            assert!(report.failures[0]
                .message
                .contains("items: expected Array, got"));
            assert!(events
                .iter()
                .all(|e| !matches!(e, FlowEvent::OutputExported { .. } | FlowEvent::Log { .. })));
            assert!(!format!("{events:?}").contains("transform-secret-canary"));
        }
    }
    for (expr, context) in [
        (
            map(literal(json!([{"n":1},{}])), field(V::input("item"), "n")),
            "map.value[1]: get.path[0]",
        ),
        (
            V::filter(
                literal(json!([{"n":1},{}])),
                "item",
                2,
                ConditionExpr::Eq(field(V::input("item"), "n"), V::literal(1i64)),
            ),
            "filter.where[1]: get.path[0]",
        ),
        (
            map(
                literal(json!([[{"n":1}],[{"n":1},{}]])),
                map(V::input("item"), field(V::input("item"), "n")),
            ),
            "map.value[1]: map.value[1]: get.path[0]",
        ),
    ] {
        let (_, report) = run(
            &definition(vec![echo("send", V::object([("quantity", expr)]))]),
            environment(),
        )
        .await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures[0].failed_step, "send");
        assert!(
            report.failures[0]
                .message
                .contains(&format!("reads.value: object.quantity: {context}")),
            "{}",
            report.failures[0].message
        );
    }
}

#[test]
fn transforms_check_unexecuted_branches_and_do_not_leak_bindings() {
    for invalid in [
        V::input("missing"),
        V::step_output("later", "value"),
        V::coalesce([]),
        V::Scope {
            bindings: BTreeMap::new(),
            value: Box::new(V::input("item")),
        },
    ] {
        for expr in [
            map(literal(json!([])), invalid.clone()),
            map(
                literal(json!([1])),
                V::coalesce([V::literal(true), invalid.clone()]),
            ),
            map(
                V::filter(literal(json!([1])), "candidate", 1, truth(false)),
                invalid.clone(),
            ),
            V::filter(
                literal(json!([])),
                "item",
                1,
                ConditionExpr::And(vec![
                    truth(false),
                    ConditionExpr::Eq(invalid.clone(), V::literal(true)),
                ]),
            ),
            map(
                literal(json!([])),
                V::get(literal(json!({})), [], Some(invalid)),
            ),
        ] {
            assert!(compile_flow(
                &definition(vec![
                    echo("read", expr.clone()),
                    echo("later", V::literal(true))
                ]),
                &Default::default()
            )
            .is_err());
            assert!(expr.constant_value().is_none());
        }
    }
    for expr in [
        map(V::input("item"), V::literal(true)),
        V::array([map(literal(json!([])), V::input("item")), V::input("item")]),
        V::map(
            literal(json!([])),
            "item",
            Some("item".into()),
            1,
            V::input("item"),
        ),
        V::map(literal(json!([])), "$timestamp", None, 1, V::literal(true)),
        V::map(literal(json!([])), " ", None, 1, V::literal(true)),
        V::filter(literal(json!([])), "item", 0, truth(true)),
    ] {
        assert!(compile_flow(&definition(vec![echo("read", expr)]), &Default::default()).is_err());
    }
    let mut deep = V::literal(true);
    for _ in 0..65 {
        deep = map(literal(json!([])), deep);
    }
    let errors = compile_flow(&definition(vec![echo("read", deep)]), &Default::default())
        .err()
        .unwrap();
    assert!(errors.iter().any(|e| e.message.contains("64 levels")));
}

#[tokio::test]
async fn max_items_checks_the_input_before_filtering_and_never_truncates() {
    for expr in [
        V::map(literal(json!([1, 2])), "item", None, 1, V::input("item")),
        V::filter(literal(json!([1, 2])), "item", 1, truth(false)),
    ] {
        let (_, report) = run(&definition(vec![echo("read", expr)]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert!(report.failures[0]
            .message
            .contains("input length 2 exceeds max_items 1"));
    }
    assert_eq!(
        V::filter(literal(json!([1, 2])), "item", 2, truth(true))
            .constant_value()
            .unwrap()
            .to_json(),
        json!([1, 2])
    );
}

#[tokio::test]
async fn transforms_keep_source_and_external_dependency_taint_even_when_empty() {
    for items in [json!([]), json!([{"ordinary":1}])] {
        for sensitive_source in [true, false] {
            let input = FlowValue::from_json(items.clone()).taint(sensitive_source);
            let external = FlowValue::from("transform-secret-canary").sensitive();
            let dependency = V::get(literal(json!({})), [], Some(V::input("private")));
            for (expr, external_taint) in [
                (map(V::input("rows"), V::literal(FlowValue::null())), false),
                (map(V::input("rows"), dependency.clone()), true),
                (
                    map(
                        V::input("rows"),
                        V::coalesce([V::literal(true), V::input("private")]),
                    ),
                    true,
                ),
                (
                    V::filter(
                        V::input("rows"),
                        "item",
                        2,
                        ConditionExpr::And(vec![
                            truth(false),
                            ConditionExpr::Eq(dependency.clone(), literal(json!({}))),
                        ]),
                    ),
                    true,
                ),
            ] {
                let mut flow = definition(vec![echo("read", expr)]);
                flow.inputs.extend([
                    FlowInputSpec::required("rows"),
                    FlowInputSpec::required("private"),
                ]);
                output(&mut flow, "result", V::step_output("read", "value"));
                let mut session = environment();
                session.inputs = [
                    ("rows".into(), input.clone()),
                    ("private".into(), external.clone()),
                ]
                .into();
                let (events, report) = run(&flow, session).await;
                assert_eq!(report.outcome, RunOutcome::Succeeded);
                assert_eq!(
                    report.outputs["result"].is_sensitive(),
                    sensitive_source || external_taint
                );
                assert!(!format!("{events:?}").contains("transform-secret-canary"));
            }
        }
    }
    let expr = map(
        literal(json!([])),
        V::literal(FlowValue::from("transform-secret-canary").sensitive()),
    );
    assert!(expr.constant_value().unwrap().is_sensitive());
}

#[tokio::test]
async fn cached_dependencies_respect_local_and_parameter_shadowing() {
    for rows in [json!([]), json!([1, 2])] {
        let local = V::Scope {
            bindings: [("item".into(), V::input("item"))].into(),
            value: Box::new(V::coalesce([
                V::input("item"),
                V::Calc(calc::Expression::parse("item + 1").unwrap()),
            ])),
        };
        let mut flow = definition(vec![echo("read", map(literal(rows.clone()), local))]);
        flow.inputs.push(FlowInputSpec::required("item"));
        output(&mut flow, "result", V::step_output("read", "value"));
        let mut session = environment();
        session.inputs.insert(
            "item".into(),
            FlowValue::from("unused outer secret").sensitive(),
        );
        let (_, report) = run(&flow, session).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert_eq!(report.outputs["result"].to_json(), rows);
        assert!(
            !report.outputs["result"].is_sensitive(),
            "locals shadow the unrelated outer secret"
        );
    }
}
