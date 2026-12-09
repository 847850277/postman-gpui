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
