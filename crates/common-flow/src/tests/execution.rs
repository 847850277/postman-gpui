use super::*;

#[tokio::test]
async fn when_short_circuit_coalesce_and_typed_comparisons_match_v1() {
    let one = ValueReference::literal(1_i64);
    let mut flow = definition(vec![
        echo("skipped", one.clone()).when(ConditionExpr::Eq(
            one.clone(),
            ValueReference::literal(2_i64),
        )),
        echo(
            "fallback",
            ValueReference::coalesce([
                ValueReference::step_output("skipped", "value"),
                ValueReference::literal("fallback"),
            ]),
        ),
        echo("string_number", one.clone()).when(ConditionExpr::And(vec![
            ConditionExpr::Eq(ValueReference::literal("1"), one.clone()),
            ConditionExpr::In(
                ValueReference::literal(2_i64),
                ValueReference::array([one.clone(), ValueReference::literal(2_i64)]),
            ),
        ])),
        echo("short", one.clone()).when(ConditionExpr::Or(vec![
            ConditionExpr::Eq(one.clone(), one.clone()),
            ConditionExpr::Eq(ValueReference::step_output("skipped", "value"), one),
        ])),
    ]);
    output(
        &mut flow,
        "result",
        ValueReference::step_output("fallback", "value"),
    );
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(
        report.outputs["result"].value(),
        FlowValue::from("fallback").value()
    );
    assert!(events
        .iter()
        .any(|e| matches!(e,FlowEvent::StepSkipped{step_id} if step_id=="skipped")));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FlowEvent::StepFinished { success: true, .. }))
            .count(),
        3
    );
}
#[tokio::test]
async fn continue_captures_failures_for_later_steps_and_run_summary() {
    let observed = Arc::new(Mutex::new(vec![]));
    let saved = observed.clone();
    let observe = mock(
        "recover",
        BTreeMap::from([
            ("failures".into(), ValueReference::IterationFailures),
            ("index".into(), ValueReference::input("index")),
        ]),
        &[("value", false)],
        move |cx| {
            let saved = saved.clone();
            Box::pin(async move {
                assert_eq!(cx.failures.len(), 1);
                assert_eq!(cx.failures[0].failed_step, "bad");
                assert_eq!(cx.failures[0].code, "MockFailure");
                assert_eq!(cx.failures[0].message, "controlled failure");
                assert_eq!(cx.inputs["failures"].to_json()[0]["failed_step"], "bad");
                saved.lock().unwrap().push(cx.failures[0].clone());
                Ok(BTreeMap::from([(
                    "value".into(),
                    cx.inputs["index"].clone(),
                )]))
            })
        },
    );
    let mut loop_step = each(vec![fail("bad"), observe], LoopErrorPolicy::Continue, 2);
    if let StepAction::ForEach(l) = &mut loop_step.action {
        l.collect.push(LoopCollection {
            name: "recovered".into(),
            step_id: "recover".into(),
            output: "value".into(),
        });
    }
    let mut flow = definition(vec![loop_step]);
    output(
        &mut flow,
        "values",
        ValueReference::step_output("each", "recovered"),
    );
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 2);
    assert_eq!(report.outputs["values"].to_json(), json!([0, 1]));
    assert_eq!(report.failures, *observed.lock().unwrap());
    assert_eq!(
        report.failures[0].iteration,
        vec![IterationLocation {
            step_id: "each".into(),
            index: 0
        }]
    );
    assert_eq!(report.failures[1].iteration[0].index, 1);
}
#[tokio::test]
async fn bounded_for_each_fail_fast_and_no_stale_iteration_outputs() {
    let mut loop_step = each(
        vec![
            echo("body", ValueReference::input("item")).when(ConditionExpr::Eq(
                ValueReference::input("index"),
                ValueReference::literal(0_i64),
            )),
        ],
        LoopErrorPolicy::Continue,
        2,
    );
    if let StepAction::ForEach(l) = &mut loop_step.action {
        l.collect.push(LoopCollection {
            name: "values".into(),
            step_id: "body".into(),
            output: "value".into(),
        });
    }
    let mut flow = definition(vec![loop_step]);
    output(
        &mut flow,
        "values",
        ValueReference::step_output("each", "values"),
    );
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outputs["values"].to_json(), json!([10]));
    let flow = definition(vec![each(
        vec![echo("body", ValueReference::input("item"))],
        LoopErrorPolicy::Continue,
        1,
    )]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "MaxIterations");
    assert!(events.iter().any(|e| matches!(
        e,
        FlowEvent::LoopFinished {
            total_executed: 1,
            reason: LoopFinishReason::MaxIterations,
            ..
        }
    )));
    let flow = definition(vec![each(
        vec![
            fail("bad"),
            echo("unreached", ValueReference::literal("never")),
        ],
        LoopErrorPolicy::FailFast,
        2,
    )]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.failures.len(), 1);
    assert!(!events
        .iter()
        .any(|e| matches!(e,FlowEvent::StepStarted{step_id} if step_id=="unreached")));
}
#[tokio::test]
async fn repeat_carry_success_limits_failure_condition_and_virtual_timeout() {
    let mut loop_step = repeat(
        vec![echo(
            "increment",
            ValueReference::Calc(calc::Expression::parse("count + 1").unwrap()),
        )],
        ConditionExpr::Gte(
            ValueReference::step_output("increment", "value"),
            ValueReference::literal(3_i64),
        ),
        5,
    );
    if let StepAction::RepeatUntil(l) = &mut loop_step.action {
        l.carry.push(LoopCarry {
            name: "count".into(),
            initial: ValueReference::literal(0_i64),
            step_id: "increment".into(),
            output: "value".into(),
        });
    }
    let flow = definition(vec![loop_step]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(report.elapsed_ms, 20);
    assert!(events.iter().any(|e| matches!(
        e,
        FlowEvent::LoopFinished {
            total_executed: 3,
            reason: LoopFinishReason::ConditionMet,
            ..
        }
    )));
    let never = ConditionExpr::Eq(
        ValueReference::literal(0_i64),
        ValueReference::literal(1_i64),
    );
    let loop_step = repeat(
        vec![echo("body", ValueReference::literal("ok"))],
        never.clone(),
        2,
    );
    let (_, report) = run(&definition(vec![loop_step.clone()]), environment()).await;
    assert_eq!(report.failures[0].code, "MaxIterations");
    let mut failure = loop_step.clone();
    if let StepAction::RepeatUntil(l) = &mut failure.action {
        l.fail_when = Some(ConditionExpr::Eq(
            ValueReference::literal(1_i64),
            ValueReference::literal(1_i64),
        ));
    }
    let (_, report) = run(&definition(vec![failure]), environment()).await;
    assert_eq!(report.failures[0].code, "FailureCondition");
    let mut timeout = loop_step;
    if let StepAction::RepeatUntil(l) = &mut timeout.action {
        l.timeout_ms = 5;
    }
    let (_, report) = run(&definition(vec![timeout]), environment()).await;
    assert_eq!(report.failures[0].code, "Timeout");
    assert_eq!(report.failures[0].kind, StepErrorKind::Timeout);
    let pending = mock("pending", BTreeMap::new(), &[], |_| {
        Box::pin(futures::future::pending())
    });
    let (_, report) = run(
        &definition(vec![repeat(vec![pending], never, 2)]),
        environment(),
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "Timeout");
    assert_eq!(report.failures[0].kind, StepErrorKind::Timeout);
    assert_eq!(report.elapsed_ms, 100);
}
#[tokio::test]
async fn nested_continue_failures_are_visible_to_parent_iteration() {
    let mut inner = each(vec![fail("inner_bad")], LoopErrorPolicy::Continue, 2);
    inner.id = "inner".into();
    let observe = mock("observe", BTreeMap::new(), &[], |cx| {
        Box::pin(async move {
            assert_eq!(cx.failures.len(), 2);
            assert_eq!(cx.failures[0].iteration.len(), 2);
            Ok(BTreeMap::new())
        })
    });
    let (_, report) = run(
        &definition(vec![each(
            vec![inner, observe],
            LoopErrorPolicy::Continue,
            2,
        )]),
        environment(),
    )
    .await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 4);
}
#[tokio::test]
async fn output_contract_cannot_be_bypassed_and_input_validation_is_eager() {
    for writes in [vec![], vec![("declared", false)]] {
        let step = mock("wrong", BTreeMap::new(), &writes, |_| {
            Box::pin(async { Ok(BTreeMap::from([("undeclared".into(), true.into())])) })
        });
        let (_, report) = run(&definition(vec![step]), environment()).await;
        assert_eq!(report.failures[0].code, "OutputContractViolation");
    }
    let mut flow = definition(vec![echo("echo", ValueReference::input("required"))]);
    flow.inputs.push(FlowInputSpec::required("required"));
    assert!(execute_flow(plan(&flow), environment()).is_err());
    let mut env = environment();
    env.inputs.insert("extra".into(), true.into());
    assert!(execute_flow(plan(&flow), env).is_err());
}
#[tokio::test]
async fn reports_are_bit_for_bit_reproducible_with_ordered_maps_and_providers() {
    let values = ValueReference::object([
        ("z", ValueReference::input("$uuid")),
        ("a", ValueReference::input("$timestamp")),
        ("m", ValueReference::input("$timestamp_ms")),
        ("r", ValueReference::input("$randomInt")),
        ("g", ValueReference::input("$guid")),
    ]);
    let mut flow = definition(vec![
        echo("vars", values),
        each(
            vec![
                fail("failure"),
                echo("capture", ValueReference::IterationFailures),
            ],
            LoopErrorPolicy::Continue,
            2,
        ),
    ]);
    output(&mut flow, "z", ValueReference::step_output("vars", "value"));
    output(&mut flow, "a", ValueReference::literal("first"));
    let first = run(&flow, environment()).await;
    let second = run(&flow, environment()).await;
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    assert_eq!(
        first
            .1
            .outputs
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["a", "z"]
    );
    let vars = first.1.outputs["z"].to_json();
    assert_eq!(vars["a"], 1_700_000_000_i64);
    assert_eq!(vars["m"], 1_700_000_000_123_i64);
    assert_eq!(vars["r"], 1);
    assert_eq!(vars["z"], uuid::Uuid::from_u128(2).to_string());
    let mut env = environment();
    env.normalize_durations = true;
    let polling = definition(vec![repeat(
        vec![echo("body", ValueReference::literal(true))],
        ConditionExpr::Eq(
            ValueReference::literal(1_i64),
            ValueReference::literal(0_i64),
        ),
        2,
    )]);
    let (_, report) = run(&polling, env).await;
    assert_eq!(report.elapsed_ms, 0);
}

#[tokio::test]
async fn domain_cancellation_unwinds_continue_but_domain_timeout_is_an_ordinary_failure() {
    for cancelled in [false, true] {
        let step = mock("domain", BTreeMap::new(), &[], move |_| {
            Box::pin(async move {
                Err(if cancelled {
                    StepError::cancelled()
                } else {
                    StepError::new("Timeout", "domain request timed out")
                })
            })
        });
        let (events, report) = run(
            &definition(vec![each(
                vec![step, echo("later", ValueReference::IterationFailures)],
                LoopErrorPolicy::Continue,
                2,
            )]),
            environment(),
        )
        .await;
        if cancelled {
            assert_eq!(report.outcome, RunOutcome::Cancelled);
            assert_eq!(report.failures.len(), 1);
            assert!(!events
                .iter()
                .any(|e| matches!(e,FlowEvent::StepStarted{step_id} if step_id=="later")));
        } else {
            assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
            assert_eq!(report.failures.len(), 2);
        }
    }
}
#[tokio::test]
async fn ordinary_writes_have_no_implicit_transaction_and_share_run_resources() {
    struct Counter(usize);
    impl RunResource for Counter {
        fn on_run_drop(&mut self) {}
    }
    let first = mock("first", BTreeMap::new(), &[], |cx| {
        Box::pin(async move {
            assert!(cx.resources.get_mut::<Counter>().is_none());
            cx.resources.insert(Counter(1));
            Ok(BTreeMap::new())
        })
    });
    let second = mock("second", BTreeMap::new(), &[], |cx| {
        Box::pin(async move {
            assert_eq!(cx.resources.get_mut::<Counter>().unwrap().0, 1);
            Ok(BTreeMap::new())
        })
    });
    let flow = definition(vec![first, second]);
    assert_eq!(
        run(&flow, environment()).await.1.outcome,
        RunOutcome::Succeeded
    );
    assert_eq!(
        run(&flow, environment()).await.1.outcome,
        RunOutcome::Succeeded
    );
}
