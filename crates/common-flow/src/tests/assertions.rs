use super::*;

fn get(value: ValueReference, path: Vec<AccessKey>) -> ValueReference {
    ValueReference::Get {
        value: Box::new(value),
        path,
    }
}
fn len(value: ValueReference) -> ValueReference {
    ValueReference::Len(Box::new(value))
}
fn assertion(id: &str, condition: ConditionExpr) -> StepDefinition {
    StepDefinition::new(id, StepAction::Assert(condition))
}

#[tokio::test]
async fn pure_assertions_distinguish_false_from_evaluation_and_capture_loop_failures() {
    let true_case = ConditionExpr::Eq(
        ValueReference::literal(1_i64),
        ValueReference::literal(1_i64),
    );
    let false_case = ConditionExpr::Eq(
        ValueReference::literal(FlowValue::from("synthetic-operand").sensitive()),
        ValueReference::literal("other"),
    );
    let bad_case = ConditionExpr::Eq(
        len(ValueReference::literal(FlowValue::null())),
        ValueReference::literal(0_i64),
    );
    for (condition, code) in [
        (true_case, None),
        (false_case, Some("AssertionFailed")),
        (bad_case, Some("AssertionEvaluation")),
    ] {
        let flow = definition(vec![assertion("check", condition)]);
        let (events, report) = run(&flow, environment()).await;
        assert_eq!(
            report.outcome,
            if code.is_some() {
                RunOutcome::Failed
            } else {
                RunOutcome::Succeeded
            }
        );
        assert_eq!(report.failures.first().map(|f| f.code.as_str()), code);
        assert!(!serde_json::to_string(&events)
            .unwrap()
            .contains("synthetic-operand"));
    }
    let flow = definition(vec![each(
        vec![
            echo("before", ValueReference::input("item")),
            assertion(
                "check",
                ConditionExpr::Lt(
                    ValueReference::step_output("before", "value"),
                    ValueReference::literal(0_i64),
                ),
            ),
            echo("failures", ValueReference::IterationFailures),
        ],
        LoopErrorPolicy::Continue,
        2,
    )]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 2);
    assert!(events
        .iter()
        .any(|e| matches!(e,FlowEvent::OutputExported{step_id,..} if step_id=="failures")));
}

#[test]
fn collection_access_and_unicode_length_are_bounded_and_preserve_null_and_taint() {
    for (value, expected) in [
        (serde_json::json!(""), 0),
        (serde_json::json!("aé👩‍💻"), 5),
        (serde_json::json!([]), 0),
        (serde_json::json!([null, 1]), 2),
        (serde_json::json!({"a":1}), 1),
    ] {
        assert_eq!(
            len(ValueReference::literal(FlowValue::from_json(value)))
                .constant_value()
                .unwrap()
                .to_json(),
            serde_json::json!(expected)
        );
    }
    let root = ValueReference::literal(
        FlowValue::from_json(serde_json::json!({"items":[null,{"id":7}]})).sensitive(),
    );
    let key = |s: &str| AccessKey::Field(s.into());
    let found = get(
        root.clone(),
        vec![key("items"), AccessKey::Index(1), key("id")],
    )
    .constant_value()
    .unwrap();
    assert_eq!(found.to_json(), serde_json::json!(7));
    assert!(found.is_sensitive());
    let null = get(root.clone(), vec![key("items"), AccessKey::Index(0)]);
    let missing = get(root.clone(), vec![key("absent")]);
    for (value, is_null) in [(null, true), (missing, false)] {
        let fallback = ValueReference::coalesce([value, ValueReference::literal(9_i64)])
            .constant_value()
            .unwrap();
        assert_eq!(fallback.to_json().is_null(), is_null);
        assert!(fallback.is_sensitive());
    }
    for invalid in [
        get(root.clone(), vec![AccessKey::Index(0)]),
        get(root.clone(), vec![key("items"), AccessKey::Index(2)]),
        len(ValueReference::literal(2_i64)),
        len(ValueReference::literal("x".repeat(1_048_577))),
        len(ValueReference::array(vec![
            ValueReference::literal(0_i64);
            100_001
        ])),
    ] {
        assert!(invalid.constant_value().is_none());
    }
    let mut deep = ValueReference::literal(0_i64);
    for _ in 0..65 {
        deep = len(deep);
    }
    for invalid in [
        deep,
        get(root, vec![key("x"); 65]),
        ValueReference::array(vec![ValueReference::literal(0_i64); 10_001]),
    ] {
        assert!(
            compile_flow(&definition(vec![echo("bad", invalid)]), &Default::default()).is_err()
        );
    }
}

#[tokio::test]
async fn assertion_short_circuit_and_reference_validation_are_shared_with_conditions() {
    let skipped = echo("skipped", ValueReference::literal(1_i64)).when(ConditionExpr::Eq(
        ValueReference::literal(0_i64),
        ValueReference::literal(1_i64),
    ));
    let condition = ConditionExpr::Or(vec![
        ConditionExpr::Eq(ValueReference::literal(true), ValueReference::literal(true)),
        ConditionExpr::Eq(
            ValueReference::step_output("skipped", "value"),
            ValueReference::literal(0_i64),
        ),
    ]);
    assert_eq!(
        run(
            &definition(vec![skipped, assertion("check", condition)]),
            environment()
        )
        .await
        .1
        .outcome,
        RunOutcome::Succeeded
    );
    let bad = definition(vec![assertion(
        "check",
        ConditionExpr::Eq(
            ValueReference::input("undeclared"),
            ValueReference::literal(0_i64),
        ),
    )]);
    assert!(compile_flow(&bad, &Default::default()).is_err());
}
