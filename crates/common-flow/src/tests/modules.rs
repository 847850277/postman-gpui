use super::*;
use futures::FutureExt;

#[test]
fn qualification_preserves_lexical_parameter_names_and_literal_data() {
    let mut value = ValueReference::Scope {
        bindings: BTreeMap::from([("part.value".into(), ValueReference::literal(4_i64))]),
        value: Box::new(ValueReference::Calc(
            calc::Expression::parse_decimal("part.value + 1", Default::default()).unwrap(),
        )),
    };
    value.namespace_outputs("call::");
    assert_eq!(
        value.constant_value().unwrap().to_json(),
        json!({"$flow":"decimal","value":"5"})
    );
    let mut value = ValueReference::object([
        ("literal", ValueReference::literal("step.value")),
        ("reference", ValueReference::step_output("step", "value")),
    ]);
    value.namespace_outputs("call::");
    let ValueReference::Object(fields) = value else {
        unreachable!()
    };
    assert_eq!(fields["literal"], ValueReference::literal("step.value"));
    assert_eq!(
        fields["reference"],
        ValueReference::step_output("call::step", "value")
    );
}

#[tokio::test]
async fn cancellation_unwinds_both_call_scopes_without_exposing_ambient_inputs() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let make_cleanup = |id: &str, input: &str| {
        let observed = observed.clone();
        let id = id.to_owned();
        mock(
            &id.clone(),
            BTreeMap::from([("value".into(), ValueReference::input(input))]),
            &[],
            move |cx| {
                let observed = observed.clone();
                let id = id.clone();
                Box::pin(async move {
                    observed
                        .lock()
                        .unwrap()
                        .push((id, cx.inputs["value"].to_json()));
                    Ok(BTreeMap::new())
                })
            },
        )
    };
    let mut call = StepDefinition::new(
        "call",
        StepAction::Subflow(SubflowDefinition {
            inputs: vec![TypedBinding {
                name: "parameter".into(),
                value: ValueReference::input("caller"),
                value_type: ValueType::Int,
                sensitive: true,
            }],
            body: GroupDefinition {
                steps: vec![mock("call::pending", BTreeMap::new(), &[], |_| {
                    Box::pin(futures::future::pending())
                })],
                outputs: vec![],
            },
            output_types: BTreeMap::new(),
            finally: Some(CleanupDefinition::new(vec![make_cleanup(
                "callee_cleanup",
                "parameter",
            )])),
        }),
    );
    call.finally = Some(CleanupDefinition::new(vec![make_cleanup(
        "caller_cleanup",
        "caller",
    )]));
    let mut flow = definition(vec![call]);
    flow.inputs
        .push(FlowInputSpec::with_default("caller", 7_i64));
    let mut stream = execute_flow(plan(&flow), environment()).unwrap();
    let cancel = stream.cancellation_token();
    while stream.next().now_or_never().is_some() {}
    cancel.cancel();
    while stream.next().await.is_some() {}
    assert_eq!(stream.report().unwrap().outcome, RunOutcome::Cancelled);
    assert_eq!(
        *observed.lock().unwrap(),
        [
            ("callee_cleanup".into(), json!(7)),
            ("caller_cleanup".into(), json!(7))
        ]
    );
    let StepAction::Subflow(call) = &mut flow.steps[0].action else {
        unreachable!()
    };
    call.body.steps = vec![echo("leak", ValueReference::input("caller"))];
    assert!(compile_flow(&flow, &Default::default())
        .err()
        .unwrap()
        .iter()
        .any(|d| d.code == DiagnosticCode::UnknownInput));
}

#[tokio::test]
async fn call_cleanup_reads_only_validated_successful_exports_before_publication() {
    for scenario in [
        "success",
        "body_failure",
        "blocked",
        "type_failure",
        "callee_cleanup_failure",
        "caller_cleanup_failure",
    ] {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let values = observed.clone();
        let mut body = echo(
            "child",
            ValueReference::literal(FlowValue::from(7_i64).sensitive()),
        );
        if scenario == "body_failure" {
            body = fail("child");
        }
        if scenario == "blocked" {
            body.precondition = Some(Precondition {
                condition: ConditionExpr::Eq(
                    ValueReference::literal(false),
                    ValueReference::literal(true),
                ),
                reason: "Required sample".into(),
            });
        }
        let value = if scenario == "body_failure" {
            ValueReference::literal(7_i64)
        } else {
            ValueReference::step_output("child", "value")
        };
        let mut call = StepDefinition::new(
            "call",
            StepAction::Subflow(SubflowDefinition {
                inputs: vec![],
                body: GroupDefinition {
                    steps: vec![body],
                    outputs: vec![FlowOutputSpec {
                        name: "result".into(),
                        value,
                    }],
                },
                output_types: BTreeMap::from([(
                    "result".into(),
                    if scenario == "type_failure" {
                        ValueType::String
                    } else {
                        ValueType::Int
                    },
                )]),
                finally: (scenario == "callee_cleanup_failure")
                    .then(|| CleanupDefinition::new(vec![fail("callee_cleanup")])),
            }),
        );
        let mut cleanup = vec![mock(
            "observe",
            BTreeMap::from([(
                "value".into(),
                ValueReference::Coalesce(vec![
                    ValueReference::step_output("call", "result"),
                    ValueReference::literal(0_i64),
                ]),
            )]),
            &[],
            move |cx| {
                values.lock().unwrap().push(cx.inputs["value"].clone());
                Box::pin(async { Ok(BTreeMap::new()) })
            },
        )];
        if scenario == "caller_cleanup_failure" {
            cleanup.push(fail("caller_cleanup"));
        }
        call.finally = Some(CleanupDefinition::new(cleanup));
        let (events, report) = run(&definition(vec![call]), environment()).await;
        let available = matches!(scenario, "success" | "caller_cleanup_failure");
        let observed = observed.lock().unwrap();
        assert_eq!(observed.len(), 1, "{scenario}");
        assert_eq!(
            observed[0].to_json(),
            json!(if available { 7 } else { 0 }),
            "{scenario}"
        );
        if available {
            assert!(observed[0].is_sensitive());
        }
        let published = events.iter().position(
            |e| matches!(e, FlowEvent::OutputExported { step_id, .. } if step_id == "call"),
        );
        assert_eq!(published.is_some(), scenario == "success", "{scenario}");
        if let Some(published) = published {
            let cleaned = events.iter().rposition(|e| matches!(e, FlowEvent::CleanupFinished { step_id, success: true, .. } if step_id == "call")).unwrap();
            assert!(published > cleaned);
            assert_eq!(report.outcome, RunOutcome::Succeeded);
        }
    }
}
