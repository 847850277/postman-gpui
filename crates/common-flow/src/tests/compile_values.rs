use super::*;
use crate::FlowValueKind::*;

#[test]
fn constant_evaluation_preserves_scope_and_excludes_all_runtime_dependencies() {
    let scoped = |value| ValueReference::Scope {
        bindings: [("piece".into(), value)].into(),
        value: Box::new(ValueReference::String(TextTemplate::parts([
            TemplatePart::Literal("prefix-".into()),
            TemplatePart::input("piece"),
        ]))),
    };
    let constant = scoped(ValueReference::literal(
        FlowValue::from("private").sensitive(),
    ))
    .constant_value()
    .unwrap();
    assert_eq!(constant.to_json(), "prefix-private");
    assert!(constant.is_sensitive());

    for dynamic in [
        ValueReference::input("supplied"),
        ValueReference::input("$timestamp_ms"),
        ValueReference::step_output("previous", "result"),
        ValueReference::IterationFailures,
        ValueReference::Calc(
            calc::Expression::parse_decimal("$randomInt + 1", Default::default()).unwrap(),
        ),
        ValueReference::coalesce([
            ValueReference::input("supplied"),
            ValueReference::literal("fallback"),
        ]),
    ] {
        assert!(dynamic.constant_value().is_none());
        assert!(scoped(dynamic).constant_value().is_none());
    }
    let direct_failures = ValueReference::Scope {
        bindings: BTreeMap::new(),
        value: Box::new(ValueReference::IterationFailures),
    };
    assert!(direct_failures.constant_value().is_none());
    assert!(ValueReference::Calc(
        calc::Expression::parse_decimal("1 / 0", Default::default()).unwrap()
    )
    .constant_value()
    .is_none());
}

#[test]
fn rejects_undeclared_self_forward_missing_and_out_of_scope_references() {
    for invalid in [
        ValueReference::input("missing"),
        ValueReference::step_output("consumer", "value"),
        ValueReference::step_output("later", "value"),
        ValueReference::step_output("earlier", "missing"),
    ] {
        let flow = definition(vec![
            echo("earlier", ValueReference::literal(1_i64)),
            echo("consumer", invalid),
            echo("later", ValueReference::literal(2_i64)),
        ]);
        let errors = compile_flow(&flow, &CompileEnvironment::default())
            .err()
            .unwrap();
        assert!(errors.iter().any(|e| matches!(
            e.code,
            DiagnosticCode::UnknownInput | DiagnosticCode::UnavailableOutput
        )));
        assert!(errors
            .iter()
            .all(|e| e.location.step_id.is_some() && e.hint.is_some()));
    }
    let flow = definition(vec![
        each(
            vec![echo("inner", ValueReference::input("item"))],
            LoopErrorPolicy::Continue,
            2,
        ),
        echo("outside", ValueReference::step_output("inner", "value")),
    ]);
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
    let flow = definition(vec![echo(
        "calc",
        ValueReference::Calc(calc::Expression::parse("missing + 1").unwrap()),
    )]);
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
}
#[test]
fn validates_all_ast_branches_domains_and_bounds() {
    struct Invalid;
    impl DomainStep for Invalid {
        fn compile(&self, at: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
            Err(vec![Diagnostic {
                code: DiagnosticCode::Domain("BadQuery".into()),
                location: at.child("query"),
                message: "invalid domain syntax".into(),
                hint: Some("fix query".into()),
            }])
        }
    }
    let flow = definition(vec![StepDefinition::new(
        "bad",
        StepAction::Domain(Arc::new(Invalid)),
    )]);
    let errors = compile_flow(&flow, &CompileEnvironment::default())
        .err()
        .unwrap();
    assert_eq!(errors[0].code, DiagnosticCode::Domain("BadQuery".into()));
    assert_eq!(errors[0].location.field, "flow.steps[0].query");
    for expression in [
        ValueReference::coalesce([]),
        ValueReference::coalesce([
            ValueReference::literal("available"),
            ValueReference::input("undeclared"),
        ]),
        ValueReference::String(TextTemplate::parts([TemplatePart::Coalesce(vec![])])),
    ] {
        assert!(compile_flow(
            &definition(vec![echo("bad", expression)]),
            &CompileEnvironment::default()
        )
        .is_err());
    }
    for limit in [0, 10_001] {
        assert!(compile_flow(
            &definition(vec![each(
                vec![fail("body")],
                LoopErrorPolicy::Continue,
                limit
            )]),
            &CompileEnvironment::default()
        )
        .is_err());
    }
    assert!(compile_flow(
        &definition(vec![fail("one"), fail("one")]),
        &CompileEnvironment::default()
    )
    .is_err());
    assert!(compile_flow(
        &definition(vec![fail("one"), fail("two")]),
        &CompileEnvironment { max_steps: Some(1) }
    )
    .is_err());
    let mut expr = ValueReference::literal(1_i64);
    for _ in 0..66 {
        expr = ValueReference::array([expr]);
    }
    assert!(compile_flow(
        &definition(vec![echo("deep", expr)]),
        &CompileEnvironment::default()
    )
    .is_err());
}
#[tokio::test]
async fn taint_crosses_templates_conditions_calc_outputs_logs_and_errors() {
    let mut flow = definition(vec![
        echo(
            "first",
            ValueReference::String(TextTemplate::parts([
                TemplatePart::Literal("prefix-".into()),
                TemplatePart::input("secret"),
            ])),
        ),
        echo("second", ValueReference::step_output("first", "value")),
        mock(
            "error",
            BTreeMap::from([("v".into(), ValueReference::step_output("second", "value"))]),
            &[],
            |mut cx| {
                Box::pin(async move {
                    cx.log("echo prefix-credential");
                    Err(StepError::new("BadValue", "echo prefix-credential"))
                })
            },
        ),
    ]);
    flow.inputs
        .push(FlowInputSpec::with_default("secret", "credential").sensitive());
    output(
        &mut flow,
        "result",
        ValueReference::step_output("second", "value"),
    );
    assert_eq!(plan(&flow).output_is_sensitive("result"), Some(true));
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].message, "[REDACTED]");
    let serialized = serde_json::to_string(&events).unwrap();
    assert!(!serialized.contains("credential"));
    assert!(!format!("{events:?}").contains("credential"));

    let mut flow = definition(vec![
        echo("guard", ValueReference::literal("derived")).when(ConditionExpr::Eq(
            ValueReference::input("private"),
            ValueReference::literal(true),
        )),
        echo(
            "calc",
            ValueReference::Calc(calc::Expression::parse("amount + 1").unwrap()),
        ),
    ]);
    flow.inputs = vec![
        FlowInputSpec::with_default("private", true).sensitive(),
        FlowInputSpec::with_default("amount", 3_i64).sensitive(),
    ];
    output(
        &mut flow,
        "a",
        ValueReference::step_output("guard", "value"),
    );
    output(&mut flow, "b", ValueReference::step_output("calc", "value"));
    let compiled = plan(&flow);
    assert_eq!(compiled.output_is_sensitive("a"), Some(true));
    assert_eq!(compiled.output_is_sensitive("b"), Some(true));
    let (_, report) = run(&flow, environment()).await;
    assert!(report.outputs.values().all(FlowValue::is_sensitive));
}
#[tokio::test]
async fn runtime_sensitive_inputs_and_sibling_aliases_are_protected() {
    let mut flow = definition(vec![echo("step", ValueReference::input("input"))]);
    flow.inputs.push(FlowInputSpec::required("input"));
    output(
        &mut flow,
        "output",
        ValueReference::step_output("step", "value"),
    );
    let mut env = environment();
    env.inputs.insert(
        "input".into(),
        FlowValue::from("runtime-secret").sensitive(),
    );
    let (events, report) = run(&flow, env).await;
    assert!(report.outputs["output"].is_sensitive());
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("runtime-secret"));
    let flow = definition(vec![mock(
        "siblings",
        BTreeMap::new(),
        &[("a_alias", false), ("z_secret", true)],
        |mut cx| {
            Box::pin(async move {
                cx.log("hidden-value");
                Ok(BTreeMap::from([
                    ("a_alias".into(), "hidden-value".into()),
                    ("z_secret".into(), "hidden-value".into()),
                ]))
            })
        },
    )]);
    let (events, _) = run(&flow, environment()).await;
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("hidden-value"));
}
#[test]
fn output_aliases_match_escaped_secrets_inside_nested_text() {
    for secret in ["synthetic\"quote", "synthetic\\path", "synthetic\nline"] {
        let nested = json!([{"note": format!("prefix-{secret}-suffix")}]);
        let outputs = protect_output_aliases(FlowOutputs::from([
            ("echo".into(), FlowValue::from_json(nested.clone())),
            (
                "label".into(),
                FlowValue::from_json(json!(["visible\ntext"])),
            ),
            ("private".into(), FlowValue::from(secret).sensitive()),
        ]));
        assert_eq!(outputs["echo"].inspection(), "[REDACTED]");
        assert_eq!(outputs["echo"].to_json(), nested);
        assert_eq!(outputs["label"].inspection(), json!(["visible\ntext"]));
        assert!(!serde_json::to_string(&outputs)
            .unwrap()
            .contains("synthetic"));
    }
}

#[test]
fn typed_round_trip_and_json_projection_are_unambiguous() {
    let timestamp =
        chrono::DateTime::parse_from_rfc3339("2026-12-01T08:30:00.123456789+08:00").unwrap();
    let values = vec![
        FlowValue::null(),
        true.into(),
        (-9_i64).into(),
        FlowValue::from(i128::MAX),
        FlowValue::from(i128::MIN),
        FlowValue::from("123.4500".parse::<bigdecimal::BigDecimal>().unwrap()),
        "123.4500".into(),
        FlowValue::new(Bytes(vec![0, 1, 255])),
        FlowValue::new(Timestamp {
            value: timestamp,
            timezone: Some("Asia/Shanghai".into()),
        }),
        FlowValue::new(Array(vec![
            "nested".into(),
            FlowValue::from("protected").sensitive(),
        ])),
        FlowValue::new(Object(BTreeMap::from([
            ("$flow".into(), "decimal".into()),
            ("value".into(), "12".into()),
        ]))),
    ];
    for value in values {
        let restored = FlowValue::from_typed_json(value.to_typed_json()).unwrap();
        assert_eq!(value, restored);
        if value.is_sensitive() {
            assert_eq!(serde_json::to_value(&value).unwrap(), json!("[REDACTED]"));
        }
    }
    assert_eq!(
        FlowValue::from(9_007_199_254_740_991_i128).to_json(),
        json!(9_007_199_254_740_991_i64)
    );
    assert_eq!(
        FlowValue::from(9_007_199_254_740_992_i128).to_json(),
        json!({"$flow":"int","value":"9007199254740992"})
    );
    assert_eq!(
        FlowValue::new(Bytes(vec![0, 255])).to_json(),
        json!({"$flow":"bytes","encoding":"hex","value":"00ff"})
    );
    assert_eq!(
        FlowValue::from("1.00".parse::<bigdecimal::BigDecimal>().unwrap()).to_json(),
        json!({"$flow":"decimal","value":"1.00"})
    );
    assert!(matches!(
        FlowValue::from_json(json!("2026-12-01T00:00:00Z")).value(),
        String(_)
    ));
    assert!(matches!(
        FlowValue::from_json(json!({"$flow":"decimal","value":"1"})).value(),
        Object(_)
    ));
    let value = FlowValue::new(Timestamp {
        value: timestamp,
        timezone: Some("Asia/Shanghai".into()),
    });
    assert_eq!(
        value.to_json()["value"],
        "2026-12-01T08:30:00.123456789+08:00"
    );
    assert_eq!(value.to_json()["timezone"], "Asia/Shanghai");
    assert!(FlowValue::new(Object(BTreeMap::from([(
        "accessToken".into(),
        "sensitive".into()
    )])))
    .is_sensitive());
}

#[tokio::test]
async fn carry_taint_reaches_earlier_body_steps_without_tainting_clean_cycles() {
    for sensitive in [false, true] {
        let source = mock("source", BTreeMap::new(), &[("value", sensitive)], |_| {
            Box::pin(async { Ok(BTreeMap::from([("value".into(), FlowValue::from(7_i64))])) })
        });
        let mut loop_step = repeat(
            vec![echo("previous", ValueReference::input("carry")), source],
            ConditionExpr::Eq(ValueReference::literal(true), ValueReference::literal(true)),
            2,
        );
        if let StepAction::RepeatUntil(l) = &mut loop_step.action {
            l.carry.push(LoopCarry {
                name: "carry".into(),
                initial: ValueReference::literal(0_i64),
                step_id: "source".into(),
                output: "value".into(),
            });
        }
        let (events, report) = run(&definition(vec![loop_step]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        let value = events
            .iter()
            .find_map(|e| match e {
                FlowEvent::OutputExported { step_id, value, .. } if step_id == "previous" => {
                    Some(value)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(value.is_sensitive(), sensitive);
    }
}
#[tokio::test]
async fn compiled_snapshot_survives_source_edits() {
    let mut flow = definition(vec![echo("step", ValueReference::literal("original"))]);
    output(
        &mut flow,
        "value",
        ValueReference::step_output("step", "value"),
    );
    let compiled = plan(&flow);
    flow.steps[0] = echo("step", ValueReference::literal("edited"));
    flow.outputs.clear();
    let events: Vec<_> = execute_flow(compiled, environment())
        .unwrap()
        .collect()
        .await;
    let FlowEvent::FlowFinished { report } = events.last().unwrap() else {
        panic!()
    };
    assert_eq!(report.outputs["value"].to_json(), json!("original"));
}

#[test]
fn typed_decimal_round_trip_preserves_coefficient_and_negative_scale() {
    for text in ["1e3", "1.2300", "0.000", "-1.2e-100"] {
        let original = text.parse::<bigdecimal::BigDecimal>().unwrap();
        let restored =
            FlowValue::from_typed_json(FlowValue::from(original.clone()).to_typed_json()).unwrap();
        let FlowValueKind::Decimal(restored) = restored.value() else {
            panic!()
        };
        assert_eq!(
            original.as_bigint_and_exponent(),
            restored.as_bigint_and_exponent()
        );
    }
}

#[tokio::test]
async fn sensitive_errors_protect_buffered_logs_and_later_aliases() {
    for message in ["new-private-value", "driver detail: new-private-value"] {
        let flow = definition(vec![each(
            vec![
                mock("error", BTreeMap::new(), &[], move |mut cx| {
                    Box::pin(async move {
                        cx.log("remote detail: new-private-value");
                        Err(StepError::new(
                            "RemoteFailure",
                            FlowValue::from(message).sensitive(),
                        ))
                    })
                }),
                echo("alias", ValueReference::literal(message)),
                echo("public", ValueReference::literal("public progress")),
            ],
            LoopErrorPolicy::Continue,
            2,
        )]);
        let (events, report) = run(&flow, environment()).await;
        assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
        assert_eq!(report.failures.len(), 2);
        assert!(report.failures.iter().all(|f| f.message == "[REDACTED]"));
        assert!(!serde_json::to_string(&events)
            .unwrap()
            .contains("new-private-value"));
        assert!(!format!("{events:?}").contains("new-private-value"));
        let public = events
            .iter()
            .filter_map(|event| match event {
                FlowEvent::OutputExported { step_id, value, .. } if step_id == "public" => {
                    Some(value)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(public.len(), 2);
        assert!(public.iter().all(|value| !value.is_sensitive()));
    }
}

#[tokio::test]
async fn runtime_guard_sensitivity_survives_unavailable_outputs() {
    for sensitive in [false, true] {
        for flag in [false, true] {
            for loop_guard in [false, true] {
                let mut guarded = if loop_guard {
                    let mut step = each(
                        vec![echo("body", ValueReference::literal("executed"))],
                        LoopErrorPolicy::FailFast,
                        2,
                    );
                    if let StepAction::ForEach(l) = &mut step.action {
                        l.collect.push(LoopCollection {
                            name: "value".into(),
                            step_id: "body".into(),
                            output: "value".into(),
                        });
                    }
                    step
                } else {
                    echo("guarded", ValueReference::literal("executed"))
                };
                let source = guarded.id.clone();
                guarded.when = Some(ConditionExpr::Eq(
                    ValueReference::input("flag"),
                    ValueReference::literal(true),
                ));
                let fallback = ValueReference::coalesce([
                    ValueReference::step_output(&source, "value"),
                    ValueReference::literal("branch-was-skipped"),
                ]);
                let mut flow = definition(vec![guarded, echo("derived", fallback.clone())]);
                flow.inputs.push(FlowInputSpec::required("flag"));
                output(&mut flow, "direct", fallback);
                output(
                    &mut flow,
                    "derived",
                    ValueReference::step_output("derived", "value"),
                );
                let mut env = environment();
                env.inputs
                    .insert("flag".into(), FlowValue::from(flag).taint(sensitive));
                let (events, report) = run(&flow, env).await;
                assert_eq!(report.outcome, RunOutcome::Succeeded);
                assert!(report
                    .outputs
                    .values()
                    .all(|value| value.is_sensitive() == sensitive));
                if !flag {
                    assert_eq!(
                        report.outputs["direct"].to_json(),
                        json!("branch-was-skipped")
                    );
                    assert!(!events.iter().any(|event| matches!(event,
                        FlowEvent::OutputExported { step_id, .. } if step_id == &source)));
                    assert_eq!(
                        serde_json::to_string(&events)
                            .unwrap()
                            .contains("branch-was-skipped"),
                        !sensitive
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn skipped_output_taint_is_iteration_scoped_and_reaches_empty_collections() {
    let source = mock(
        "source",
        BTreeMap::from([("index".into(), ValueReference::input("index"))]),
        &[("value", false)],
        |cx| {
            Box::pin(async move {
                let sensitive = cx.inputs["index"].to_json() == json!(0);
                Ok(BTreeMap::from([(
                    "value".into(),
                    FlowValue::from(if sensitive { "private-no" } else { "public-no" })
                        .taint(sensitive),
                )]))
            })
        },
    );
    let guarded = echo("guarded", ValueReference::literal("unreached")).when(ConditionExpr::Eq(
        ValueReference::step_output("source", "value"),
        ValueReference::literal("yes"),
    ));
    let fallback = echo(
        "fallback",
        ValueReference::coalesce([
            ValueReference::step_output("guarded", "value"),
            ValueReference::input("item"),
        ]),
    );
    let mut each_step = each(
        vec![source, guarded, fallback],
        LoopErrorPolicy::FailFast,
        2,
    );
    if let StepAction::ForEach(l) = &mut each_step.action {
        l.collect.push(LoopCollection {
            name: "values".into(),
            step_id: "guarded".into(),
            output: "value".into(),
        });
    }
    let mut flow = definition(vec![each_step]);
    output(
        &mut flow,
        "values",
        ValueReference::step_output("each", "values"),
    );
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    let sensitivity = events
        .iter()
        .filter_map(|event| match event {
            FlowEvent::OutputExported { step_id, value, .. } if step_id == "fallback" => {
                Some(value.is_sensitive())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(sensitivity, vec![true, false]);
    assert_eq!(report.outputs["values"].to_json(), json!([]));
    assert!(report.outputs["values"].is_sensitive());
}

#[test]
fn shared_api_arguments_keep_scope_and_sensitivity_when_cloned() {
    let bindings = Arc::new(BTreeMap::from([(
        "arg".into(),
        ValueReference::literal(FlowValue::from("private").sensitive()),
    )]));
    let read = |name| ValueReference::SharedScope {
        bindings: Arc::clone(&bindings),
        value: Box::new(ValueReference::input(name)),
    };
    let first = read("arg");
    let second = first.clone();
    assert_eq!(Arc::strong_count(&bindings), 3);
    let value = second.constant_value().unwrap();
    assert_eq!(value.to_json(), "private");
    assert!(value.is_sensitive());
    let mut flow = definition(vec![echo("call", first)]);
    output(
        &mut flow,
        "result",
        ValueReference::step_output("call", "value"),
    );
    assert_eq!(plan(&flow).output_is_sensitive("result"), Some(true));
    flow.steps = vec![echo("invalid", read("other"))];
    flow.inputs.push(FlowInputSpec::required("other"));
    let errors = compile_flow(&flow, &Default::default()).err().unwrap();
    assert_eq!(errors[0].code, DiagnosticCode::InvalidExpression);
}

#[test]
fn legacy_authoring_sensitivity_does_not_change_executable_writes() {
    let flow = definition(vec![
        mock(
            "send",
            BTreeMap::new(),
            &[("token", false), ("plain", false), ("explicit", true)],
            |_| unreachable!(),
        ),
        echo("derived", ValueReference::step_output("send", "token")),
    ]);
    let mut info = authoring::AuthoringInfo::default();
    let plan = compile_for_authoring(&flow, &Default::default(), true, &mut info).unwrap();
    let plan::ActionPlan::Domain { writes, .. } = &plan.steps[0].action else {
        panic!("expected a domain contract");
    };
    assert!(!writes["token"].sensitive);
    assert!(!writes["plain"].sensitive);
    assert!(writes["explicit"].sensitive);
    let facts = &info.steps["send"].writes;
    assert!(facts["token"]);
    assert!(facts["explicit"]);
    assert!(!facts["plain"]);
    assert!(info.steps["derived"].writes["value"]);
    let plan::ActionPlan::Domain { writes, .. } = &plan.steps[1].action else {
        panic!("expected a domain contract");
    };
    assert!(!plan.steps[1].sensitive);
    assert!(!writes["value"].sensitive);
}

#[test]
fn bounded_authoring_diagnostics_retain_a_late_structural_failure() {
    let flow = definition(vec![
        echo("first", ValueReference::input("x")),
        echo("second", ValueReference::input("y")),
        echo("first", ValueReference::literal(1_i64)),
    ]);
    let mut info = authoring::AuthoringInfo {
        diagnostic_limit: std::num::NonZeroUsize::new(2),
        ..Default::default()
    };
    let errors = compile_for_authoring(&flow, &Default::default(), false, &mut info)
        .err()
        .unwrap();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].code, DiagnosticCode::UnknownInput);
    assert_eq!(errors[1].code, DiagnosticCode::DuplicateName);
    assert_eq!(
        compile_flow(&flow, &Default::default())
            .err()
            .unwrap()
            .len(),
        3
    );
}
