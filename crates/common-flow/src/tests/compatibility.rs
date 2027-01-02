use super::*;

async fn legacy(flow: &FlowDefinition) -> (Vec<FlowEvent>, RunReport) {
    let plan = compile_legacy_flow(flow, &CompileEnvironment::default()).unwrap();
    let mut stream = execute_flow(plan, FlowSessionEnvironment::default()).unwrap();
    let events = stream.by_ref().collect().await;
    (events, stream.report().unwrap().clone())
}

#[tokio::test]
async fn legacy_large_calculations_compile_and_run_without_typed_analysis_limits() {
    let source = std::iter::repeat_n("1", 2000)
        .collect::<Vec<_>>()
        .join(" + ");
    let expr = calc::Expression::parse(&source).unwrap();
    let body = ValueReference::object(
        (0..26).map(|i| (format!("field{i}"), ValueReference::Calc(expr.clone()))),
    );
    let mut flow = definition(vec![echo("body", body.clone())]);
    output(
        &mut flow,
        "result",
        ValueReference::step_output("body", "value"),
    );
    let (_, report) = legacy(&flow).await;
    let result = report.outputs["result"].to_legacy_json();
    assert_eq!(result.as_object().unwrap().len(), 26);
    assert!(result
        .as_object()
        .unwrap()
        .values()
        .all(|value| value.as_f64() == Some(2000.0)));

    // The same AST on the typed path must still obey the aggregate budget.
    let errors = compile_flow(&flow, &CompileEnvironment::default())
        .err()
        .expect("typed compilation must enforce its analysis budget");
    assert!(errors
        .iter()
        .any(|error| error.message.contains("expression operation budget")));

    // Observation has its own bounded analysis, even on an unused branch.
    // Neither that guard nor the large body consumes a v1 execution budget.
    use ValueReference as V;
    flow.steps[0].when = Some(ConditionExpr::Or(vec![
        ConditionExpr::Eq(V::literal(true), V::literal(true)),
        ConditionExpr::Eq(body, V::input("$randomInt")),
    ]));
    let plan = compile_legacy_flow(&flow, &Default::default()).unwrap();
    let random = Arc::new(TestRandom::default());
    let mut env = environment();
    env.random = random.clone();
    let ((_, report), records) = observed_plan(plan, env).await;
    assert_eq!(report.outputs["result"].to_legacy_json(), result);
    assert_eq!(random.next.load(Ordering::Relaxed), 0);
    assert!(records.iter().any(|o| matches!(
        o,
        Observation::Decision {
            field: Field::When,
            result: DecisionResult::Redacted,
            ..
        }
    )));
    assert!(records
        .iter()
        .any(|o| matches!(o, Observation::Omitted { decisions: 2, .. })));
}

#[tokio::test]
async fn legacy_private_guard_protects_the_absent_output_and_fallback() {
    use ValueReference as V;
    let mut flow = definition(vec![
        echo("guarded", V::literal(1_i64))
            .when(ConditionExpr::Eq(V::input("flag"), V::literal(true))),
        echo(
            "consumer",
            V::coalesce([V::step_output("guarded", "value"), V::literal(2_i64)]),
        ),
    ]);
    flow.inputs.push(FlowInputSpec::required("flag"));
    let plan = compile_legacy_flow(&flow, &Default::default()).unwrap();
    let mut env = environment();
    env.inputs
        .insert("flag".into(), FlowValue::from(false).sensitive());
    let ((events, report), records) = observed_plan(plan, env).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(events.iter().any(|e| matches!(e, FlowEvent::OutputExported {step_id, value, ..}
        if step_id == "consumer" && value.to_legacy_json() == json!(2) && !value.is_legacy_sensitive())));
    assert!(records.iter().any(|o| matches!(
        o,
        Observation::Decision {
            field: Field::When,
            result: DecisionResult::Redacted,
            ..
        }
    )));
    assert!(!records.iter().any(|o| matches!(
        o,
        Observation::Read { .. }
            | Observation::Decision {
                operator: Operator::Coalesce,
                ..
            }
    )));
}

#[test]
fn legacy_json_preserves_numeric_spelling_and_native_projection_stays_tagged() {
    let raw =
        json!([u64::MAX, i64::MIN, 1.0, -0.0, 1e-9, 0.1 + 0.2, {"$flow":"int","value":"literal"}]);
    let value = FlowValue::from_legacy_json(raw.clone());
    assert_eq!(value.to_legacy_json().to_string(), raw.to_string());
    assert!(value.to_json()[0].is_object());
    assert!(value.to_json()[2].is_object());
    assert_eq!(value.legacy_text(), raw.to_string());
    assert_eq!(
        FlowValue::from_legacy_json(json!(1.0)).to_typed_json(),
        FlowValue::from_typed_json(FlowValue::from_legacy_json(json!(1.0)).to_typed_json())
            .unwrap()
            .to_typed_json()
    );
}

#[test]
fn legacy_objects_keep_the_callers_json_order_across_typed_storage() {
    let raw: serde_json::Value =
        serde_json::from_str(r#"{"z":[{"y":0,"b":1}],"a":false}"#).unwrap();
    let value = FlowValue::from_legacy_json(raw.clone());
    let restored = FlowValue::from_typed_json(value.to_typed_json()).unwrap();
    assert_eq!(restored.legacy_text(), raw.to_string());
    assert_eq!(
        restored.to_json().to_string(),
        r#"{"a":false,"z":[{"b":1,"y":0}]}"#
    );

    let mut wire = value.to_typed_json();
    for invalid in [json!(["a"]), json!(["z", "z"]), json!(["a", "unknown"])] {
        wire["legacy_key_order"] = invalid;
        assert!(FlowValue::from_typed_json(wire.clone()).is_err());
    }
}

#[tokio::test]
async fn legacy_calculation_projection_rounding_and_shadowed_builtins_are_explicit() {
    let mut flow = definition(vec![echo(
        "calc",
        ValueReference::Calc(calc::Expression::parse("round($timestamp_ms) + 0.1 + 0.2").unwrap()),
    )]);
    flow.inputs.push(FlowInputSpec::with_default(
        "$timestamp_ms",
        FlowValue::from_legacy_json(json!(2.5)),
    ));
    output(
        &mut flow,
        "answer",
        ValueReference::step_output("calc", "value"),
    );
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
    let (_, report) = legacy(&flow).await;
    assert_eq!(
        report.outputs["answer"].to_legacy_json(),
        json!(3.3000000000000003)
    );
    assert!(calc::Expression::parse("round(2.5,1)").is_err());
    assert!(
        calc::Expression::parse_decimal("round(2.5,1)", calc::DecimalContext::default()).is_ok()
    );
}

#[tokio::test]
async fn legacy_continue_skips_rest_of_iteration_and_discards_partial_collections() {
    let counter = Arc::new(AtomicU64::new(0));
    let seen = counter.clone();
    let flow = definition(vec![StepDefinition::new(
        "batch",
        StepAction::ForEach(ForEachDefinition {
            items: ValueReference::literal(FlowValue::from_legacy_json(json!([1, 2]))),
            item_name: "item".into(),
            index_name: None,
            max_iterations: 2,
            on_error: LoopErrorPolicy::Continue,
            steps: vec![
                echo("early", ValueReference::input("item")),
                fail("fail"),
                mock("later", BTreeMap::new(), &[], move |_| {
                    let seen = seen.clone();
                    Box::pin(async move {
                        seen.fetch_add(1, Ordering::Relaxed);
                        Ok(BTreeMap::new())
                    })
                }),
            ],
            collect: vec![LoopCollection {
                name: "values".into(),
                step_id: "early".into(),
                output: "value".into(),
            }],
        }),
    )]);
    let (events, report) = legacy(&flow).await;
    assert_eq!(counter.load(Ordering::Relaxed), 0);
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(report.failures.len(), 2);
    assert!(events.iter().any(|e| matches!(e,FlowEvent::OutputExported {name,value,..} if name=="values" && value.to_legacy_json()==json!([]))));
    let plan = compile_legacy_flow(&flow, &Default::default()).unwrap();
    let ((_, observed), records) = observed_plan(plan, environment()).await;
    assert_eq!(observed.outcome, report.outcome);
    assert!(!records.iter().any(|o| matches!(
        o,
        Observation::Read {
            field: Field::Collect(_),
            ..
        } | Observation::Decision {
            field: Field::Collect(_),
            ..
        }
    )));
    let (_, report) = run(&flow, FlowSessionEnvironment::default()).await;
    assert_eq!(counter.load(Ordering::Relaxed), 2);
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
}

#[tokio::test]
async fn scoped_bindings_are_lazy_typed_and_validated_in_caller_scope() {
    let skipped = echo("skipped", ValueReference::literal("never")).when(ConditionExpr::Eq(
        ValueReference::literal(false),
        ValueReference::literal(true),
    ));
    let scope = ValueReference::Scope {
        bindings: BTreeMap::from([(
            "parameter".into(),
            ValueReference::step_output("skipped", "value"),
        )]),
        value: Box::new(ValueReference::coalesce([
            ValueReference::input("parameter"),
            ValueReference::literal(42_i64),
        ])),
    };
    let flow = definition(vec![skipped, echo("scope", scope)]);
    let (events, _) = legacy(&flow).await;
    assert!(events.iter().any(|e| matches!(e,FlowEvent::OutputExported {step_id,value,..} if step_id=="scope" && value.to_legacy_json()==json!(42))));
    let mut invalid = flow.clone();
    invalid.steps[1] = echo(
        "scope",
        ValueReference::Scope {
            bindings: BTreeMap::from([("unused".into(), ValueReference::input("undeclared"))]),
            value: Box::new(ValueReference::literal(1_i64)),
        },
    );
    assert!(compile_legacy_flow(&invalid, &CompileEnvironment::default()).is_err());
}

#[derive(Clone)]
struct Lazy;
impl DomainStep for Lazy {
    fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
        Ok(StepContract {
            reads: BTreeMap::from([
                (
                    "bad".into(),
                    ValueReference::Calc(calc::Expression::parse("1/0").unwrap()),
                ),
                ("ok".into(), ValueReference::literal(7_i64)),
            ]),
            writes: BTreeMap::new(),
            executor: Arc::new(Lazy),
        })
    }
}
impl StepExecutor for Lazy {
    fn lazy_reads(&self) -> bool {
        true
    }
    fn execute<'a>(&'a self, cx: StepContext<'a>) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            assert!(cx.inputs.is_empty());
            assert!(cx.resolve("ambient").is_err());
            assert!(cx.resolve("bad").is_err());
            assert_eq!(cx.resolve("ok").unwrap().to_legacy_json(), json!(7));
            assert!(cx.remaining_ms.is_some_and(|v| v <= 1000));
            Ok(BTreeMap::new())
        })
    }
}
#[tokio::test]
async fn lazy_reads_are_restricted_and_receive_the_enclosing_deadline() {
    let flow = definition(vec![StepDefinition::new(
        "poll",
        StepAction::RepeatUntil(RepeatUntilDefinition {
            max_iterations: 1,
            interval_ms: 1,
            timeout_ms: 1000,
            until: ConditionExpr::Eq(ValueReference::literal(true), ValueReference::literal(true)),
            fail_when: None,
            carry: vec![],
            steps: vec![StepDefinition::new(
                "lazy",
                StepAction::Domain(Arc::new(Lazy)),
            )],
        }),
    )]);
    let (events, report) = legacy(&flow).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert!(events.iter().any(|e| matches!(
        e,
        FlowEvent::LoopStarted {
            kind: LoopKind::RepeatUntil,
            limit: 1,
            ..
        }
    )));
}

#[test]
fn credential_policy_exempts_cors_without_losing_secret_names() {
    for name in [
        "Access-Control-Allow-Credentials",
        "Access-Control-Allow-Origin",
        "Access-Control-Allow-Headers",
        "Access-Control-Allow-Methods",
    ] {
        assert!(!sensitive_name(name));
    }
    for name in [
        "Authorization",
        "Set-Cookie",
        "apiToken",
        "secret",
        "api_key",
    ] {
        assert!(sensitive_name(name));
    }
}

#[tokio::test]
async fn legacy_errors_retain_type_details_and_redact_escaped_values() {
    let mut flow = definition(vec![fail("fail")]);
    flow.inputs
        .push(FlowInputSpec::with_default("credential", "sensitive-value").sensitive());
    flow.steps[0] = mock("fail", BTreeMap::new(), &[], |_| {
        Box::pin(async { Err(StepError::new("Failure", "message sensitive-value")) })
    });
    let (events, report) = legacy(&flow).await;
    assert_eq!(report.failures[0].message, "message [REDACTED]");
    assert!(events
        .iter()
        .any(|e| matches!(e,FlowEvent::StepFailed {failure} if failure.failed_step=="fail")));
}

#[tokio::test]
async fn legacy_projection_does_not_declassify_kernel_serialization() {
    let mut flow = definition(vec![
        echo(
            "calc",
            ValueReference::Calc(calc::Expression::parse("token + 1").unwrap()),
        ),
        echo(
            "text",
            ValueReference::String(TextTemplate::parts([TemplatePart::input("token")])),
        ),
    ]);
    flow.inputs.push(FlowInputSpec::with_default(
        "token",
        FlowValue::from_legacy_json(json!(5232)),
    ));
    output(
        &mut flow,
        "value",
        ValueReference::step_output("text", "value"),
    );
    let (events, report) = legacy(&flow).await;
    let serialized = serde_json::to_string(&events).unwrap();
    assert!(!serialized.contains("5232"));
    assert!(!serialized.contains("5233"));
    assert!(report.outputs["value"].is_sensitive());
    assert!(!report.outputs["value"].is_legacy_sensitive());
    assert_eq!(report.outputs["value"].to_legacy_json(), json!("5232"));
    let raw = FlowValue::from_legacy_json(json!({"password":"synthetic","safe":true}));
    assert!(raw.is_sensitive());
    assert!(!raw.is_legacy_sensitive());
    assert!(!serde_json::to_string(&raw).unwrap().contains("synthetic"));
}

#[derive(Default)]
struct InspectionRecorder(Mutex<Vec<FlowInputs>>);
impl RunHooks for InspectionRecorder {
    fn on_inspection_context(
        &self,
        inputs: &FlowInputs,
        _: &BTreeMap<(String, String), FlowValue>,
    ) {
        self.0.lock().unwrap().push(inputs.clone());
    }
}
#[tokio::test]
async fn inspection_context_tracks_loop_scope_and_legacy_taint_in_unused_branches() {
    let mut flow = definition(vec![StepDefinition::new(
        "each",
        StepAction::ForEach(ForEachDefinition {
            items: ValueReference::coalesce([
                ValueReference::literal(FlowValue::from_legacy_json(json!(["selected"]))),
                ValueReference::input("private"),
            ]),
            item_name: "item".into(),
            index_name: None,
            max_iterations: 1,
            on_error: LoopErrorPolicy::FailFast,
            steps: vec![echo("echo", ValueReference::input("item"))],
            collect: vec![],
        }),
    )]);
    flow.inputs.push(
        FlowInputSpec::with_default("private", FlowValue::from_legacy_json(json!(["unused"])))
            .sensitive(),
    );
    let hooks = Arc::new(InspectionRecorder::default());
    let plan = compile_legacy_flow(&flow, &CompileEnvironment::default()).unwrap();
    let events = execute_flow(
        plan,
        FlowSessionEnvironment {
            hooks: hooks.clone(),
            ..Default::default()
        },
    )
    .unwrap()
    .collect::<Vec<_>>()
    .await;
    assert!(events.iter().any(|event| matches!(event,FlowEvent::OutputExported {step_id,value,..} if step_id=="echo" && value.is_legacy_sensitive())));
    let contexts = hooks.0.lock().unwrap();
    assert!(contexts.iter().any(|scope| scope
        .get("item")
        .is_some_and(FlowValue::is_legacy_sensitive)));
    assert!(!contexts.last().unwrap().contains_key("item"));
}
#[test]
fn nested_lexical_scopes_cannot_bypass_expression_bounds() {
    let mut value = ValueReference::literal(1_i64);
    for _ in 0..65 {
        value = ValueReference::Scope {
            bindings: BTreeMap::new(),
            value: Box::new(value),
        };
    }
    let flow = definition(vec![echo("scope", value)]);
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
    assert!(compile_legacy_flow(&flow, &CompileEnvironment::default()).is_err());
}
