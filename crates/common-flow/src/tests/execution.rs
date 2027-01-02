use super::*;

#[tokio::test]
async fn when_short_circuit_coalesce_and_typed_comparisons() {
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
async fn credential_named_loop_bindings_protect_the_scope_and_runtime_value() {
    for binding in ["item", "index", "carry"] {
        let check = mock(
            "check",
            [("bound".into(), ValueReference::input("password"))].into(),
            &[],
            |cx| {
                Box::pin(async move {
                    let value = &cx.inputs["bound"];
                    assert!(value.is_sensitive());
                    assert!(cx.contains_secret(&value.as_text()));
                    Ok(FlowOutputs::new())
                })
            },
        );
        let body = vec![check, echo("independent", ValueReference::literal(8_i64))];
        let step = if binding == "carry" {
            let mut step = repeat(
                body,
                ConditionExpr::Eq(
                    ValueReference::input("password"),
                    ValueReference::literal(8_i64),
                ),
                2,
            );
            let StepAction::RepeatUntil(config) = &mut step.action else {
                unreachable!()
            };
            config.carry.push(LoopCarry {
                name: "password".into(),
                initial: ValueReference::literal(503_i64),
                step_id: "independent".into(),
                output: "value".into(),
            });
            step
        } else {
            let mut step = each(body, LoopErrorPolicy::FailFast, 2);
            let StepAction::ForEach(config) = &mut step.action else {
                unreachable!()
            };
            config.items = ValueReference::array([ValueReference::literal(503_i64)]);
            if binding == "item" {
                config.item_name = "password".into();
            } else {
                config.index_name = Some("password".into());
            }
            step
        };
        let flow = definition(vec![step]);
        assert!(plan(&flow).steps[0].sensitive, "{binding}");
        let (events, report) = run(&flow, environment()).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(events.iter().any(|event| matches!(event,
            FlowEvent::OutputExported { step_id, value, .. }
                if step_id == "independent" && value.is_sensitive()
        )));
    }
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

#[tokio::test]
async fn repeat_evidence_keeps_the_completed_iteration_and_previous_carry_producer() {
    use ValueReference as V;
    let mut polling = repeat(
        vec![echo(
            "increment",
            V::Calc(calc::Expression::parse("counter + 1").unwrap()),
        )],
        ConditionExpr::Eq(V::step_output("increment", "value"), V::literal(2_i64)),
        3,
    );
    let StepAction::RepeatUntil(config) = &mut polling.action else {
        unreachable!()
    };
    config.fail_when = Some(ConditionExpr::Lt(V::input("counter"), V::literal(0_i64)));
    config.carry.push(LoopCarry {
        name: "counter".into(),
        initial: V::literal(0_i64),
        step_id: "increment".into(),
        output: "value".into(),
    });
    let flow = definition(vec![polling]);
    let (result, records) = observed(&flow, environment()).await;
    assert_eq!(result, run(&flow, environment()).await);
    let starts: Vec<_> = records
        .iter()
        .filter_map(|o| match o {
            Observation::Started { site, .. } => Some(site.invocation),
            _ => None,
        })
        .collect();
    let [root, poll, first, increment, second, increment2] = starts[..] else {
        panic!("{records:?}")
    };
    assert_ne!(increment, increment2);
    for (index, iteration, body, producer) in [
        (0, first, increment, poll),
        (1, second, increment2, increment),
    ] {
        let end = records
            .iter()
            .position(
                |o| matches!(o, Observation::Finished {invocation, ..} if *invocation == iteration),
            )
            .unwrap();
        let site = Site {
            invocation: poll,
            iteration: Some(Iteration {
                id: iteration,
                index,
            }),
        };
        let after = &records[end + 1..];
        for (field, matched) in [(Field::FailWhen, false), (Field::Until, index == 1)] {
            assert!(after.iter().any(|o| matches!(o, Observation::Decision {
                site: actual, field: f, result: DecisionResult::Boolean(b), offset_ms, ..
            } if *actual == site && *f == field && *b == matched && *offset_ms == index as u64 * 10)));
        }
        assert!(records.iter().any(|o| matches!(o, Observation::Read {
            site, source: Binding {kind: BindingKind::Carry, producer: Some(p), ..}, field: Field::Read(0), ..
        } if site.invocation == body && *p == producer)));
    }
    assert!(records.contains(&Observation::Finished {
        invocation: root,
        duration_ms: 10
    }));
    assert!(records.contains(&Observation::Finished {
        invocation: poll,
        duration_ms: 10
    }));
    assert!(records.iter().any(|o| matches!(
        o,
        Observation::Decision {
            field: Field::CarryInitial(0),
            ..
        }
    )));
    assert_eq!(
        records
            .iter()
            .filter(|o| matches!(
                o,
                Observation::Decision {
                    field: Field::CarryUpdate(0),
                    ..
                }
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn polling_termination_and_shortened_wait_have_distinct_evidence() {
    use ValueReference as V;
    for reason in [
        LoopFinishReason::Timeout,
        LoopFinishReason::MaxIterations,
        LoopFinishReason::FailureCondition,
    ] {
        let mut polling = repeat(
            vec![echo("body", V::literal(true))],
            ConditionExpr::Eq(V::literal(false), V::literal(true)),
            2,
        );
        let StepAction::RepeatUntil(config) = &mut polling.action else {
            unreachable!()
        };
        config.timeout_ms = if reason == LoopFinishReason::Timeout {
            4
        } else {
            100
        };
        config.fail_when = Some(ConditionExpr::Eq(
            V::literal(reason == LoopFinishReason::FailureCondition),
            V::literal(true),
        ));
        let flow = definition(vec![polling]);
        let ((events, _), records) = observed(&flow, environment()).await;
        assert!(events.iter().any(
            |e| matches!(e, FlowEvent::LoopFinished { reason: actual, .. } if *actual == reason)
        ));
        if reason == LoopFinishReason::FailureCondition {
            assert!(!records.iter().any(|o| matches!(
                o,
                Observation::Decision {
                    field: Field::Until,
                    ..
                } | Observation::Wait { .. }
            )));
            continue;
        }
        let (ms, error) = if reason == LoopFinishReason::Timeout {
            (4, DecisionError::Timeout)
        } else {
            (10, DecisionError::MaxIterations)
        };
        assert!(records.iter().any(|o| matches!(o, Observation::Wait {interval_ms: 10, offset_ms: 0, elapsed_ms, ..} if *elapsed_ms == ms)));
        assert!(records.iter().any(|o| matches!(o, Observation::Decision {
            field: Field::Termination, result: DecisionResult::Error(e), offset_ms, ..
        } if *e == error && *offset_ms == ms)));
        let mut env = environment();
        env.normalize_durations = true;
        let ((_, report), normalized) = observed(&flow, env).await;
        assert_eq!(report.elapsed_ms, 0);
        assert!(normalized.iter().all(|o| match o {
            Observation::Started { offset_ms, .. } | Observation::Decision { offset_ms, .. } =>
                *offset_ms == 0,
            Observation::Finished { duration_ms, .. } => *duration_ms == 0,
            Observation::Wait {
                offset_ms,
                elapsed_ms,
                ..
            } => *offset_ms == 0 && *elapsed_ms == 0,
            _ => true,
        }));
    }
}

#[tokio::test]
async fn lazy_resolve_observes_only_declared_and_actually_used_bindings() {
    struct Lazy;
    impl DomainStep for Lazy {
        fn compile(&self, _: &DiagnosticLocation) -> Result<StepContract, Vec<Diagnostic>> {
            Ok(StepContract {
                reads: [
                    (
                        "one".into(),
                        ValueReference::step_output("producer", "value"),
                    ),
                    ("unused".into(), ValueReference::input("$randomInt")),
                ]
                .into(),
                writes: Default::default(),
                executor: Arc::new(Lazy),
            })
        }
    }
    impl StepExecutor for Lazy {
        fn lazy_reads(&self) -> bool {
            true
        }
        fn execute<'a>(
            &'a self,
            cx: StepContext<'a>,
        ) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
            Box::pin(async move {
                assert!(cx.inputs.is_empty());
                assert!(cx.resolve("producer.value").is_err());
                assert_eq!(cx.resolve("one").unwrap(), true.into());
                Ok(Default::default())
            })
        }
    }
    let flow = definition(vec![
        echo("producer", ValueReference::literal(true)),
        StepDefinition::new("lazy", StepAction::Domain(Arc::new(Lazy))),
    ]);
    let ((_, report), records) = observed(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    let reads: Vec<_> = records
        .iter()
        .filter(|o| matches!(o, Observation::Read { .. }))
        .collect();
    assert!(matches!(
        &reads[..],
        [Observation::Read {
            source: Binding {
                kind: BindingKind::Output,
                producer: Some(_),
                ..
            },
            field: Field::Read(0),
            available: Some(true),
            ..
        }]
    ));
}

#[tokio::test]
async fn observation_never_resolves_an_extra_builtin_or_a_short_circuited_branch() {
    use ValueReference as V;
    struct CountingClock(AtomicU64);
    impl Clock for CountingClock {
        fn unix_time_ms(&self) -> u64 {
            self.0.fetch_add(1, Ordering::SeqCst)
        }
        fn monotonic_ms(&self) -> u64 {
            21
        }
        fn sleep(&self, _: u64) -> BoxFuture<'static, ()> {
            unreachable!()
        }
    }
    let flow = definition(vec![echo(
        "read",
        V::array([
            V::input("$timestamp_ms"),
            V::input("$uuid"),
            V::input("$randomInt"),
        ]),
    )
    .when(ConditionExpr::Or(vec![
        ConditionExpr::Eq(V::input("$timestamp"), V::literal(0_i64)),
        ConditionExpr::Eq(V::input("$guid"), V::input("$timestamp_ms")),
    ]))]);
    let clock = Arc::new(CountingClock(AtomicU64::new(0)));
    let random = Arc::new(TestRandom::default());
    let env = FlowSessionEnvironment {
        clock: clock.clone(),
        random: random.clone(),
        ..Default::default()
    };
    let ((_, report), observations) = observed(&flow, env).await;
    assert_eq!(report.outcome, RunOutcome::Succeeded);
    assert_eq!(clock.0.load(Ordering::SeqCst), 2);
    assert_eq!(random.next.load(Ordering::SeqCst), 2);
    assert_eq!(
        observations
            .iter()
            .filter(|o| matches!(
                o,
                Observation::Read {
                    source: Binding {
                        kind: BindingKind::Builtin,
                        producer: None,
                        ..
                    },
                    ..
                }
            ))
            .count(),
        4
    );
}

#[tokio::test]
async fn only_the_responsible_repeat_reports_a_limit_or_timeout() {
    use ValueReference as V;
    for (limit, pending, reason) in [
        (1, false, DecisionError::MaxIterations),
        (2, false, DecisionError::Timeout),
        (2, true, DecisionError::Timeout),
    ] {
        let body = if pending {
            mock("body", Reads::new(), &[], |_| {
                Box::pin(futures::future::pending())
            })
        } else {
            echo("body", V::literal(true))
        };
        let never = ConditionExpr::Eq(V::literal(false), V::literal(true));
        let mut inner = repeat(vec![body], never.clone(), limit);
        inner.id = "inner".into();
        let StepAction::RepeatUntil(config) = &mut inner.action else {
            unreachable!()
        };
        config.timeout_ms = 4;
        let flow = definition(vec![repeat(vec![inner], never, 3)]);
        let ((_, report), records) = observed(&flow, environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        let inner = records
            .iter()
            .find_map(|o| match o {
                Observation::Started {
                    site,
                    operation: Operation::Loop(_, _),
                    ..
                } if site.iteration.is_some() => Some(site.invocation),
                _ => None,
            })
            .unwrap();
        let terminations: Vec<_> = records
            .iter()
            .filter_map(|o| match o {
                Observation::Decision {
                    site,
                    field: Field::Termination,
                    result,
                    ..
                } => Some((site.invocation, *result)),
                _ => None,
            })
            .collect();
        assert_eq!(terminations, [(inner, DecisionResult::Error(reason))]);
    }
}

#[tokio::test]
async fn carry_availability_respects_declared_privacy_even_when_skipped() {
    use ValueReference as V;
    for private in [false, true] {
        let never = ConditionExpr::Eq(V::literal(false), V::literal(true));
        let source = mock(
            "source",
            Reads::new(),
            &[("value", private)],
            |_| unreachable!(),
        )
        .when(never.clone());
        let mut poll = repeat(vec![source], never, 2);
        let StepAction::RepeatUntil(config) = &mut poll.action else {
            unreachable!()
        };
        config.carry.push(LoopCarry {
            name: "previous".into(),
            initial: V::literal(0_i64),
            step_id: "source".into(),
            output: "value".into(),
        });
        let ((_, report), records) = observed(&definition(vec![poll]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert!(records.iter().any(|o| matches!(o, Observation::Read {
            field: Field::CarryUpdate(0), source: Binding { producer: Some(_), .. }, available, ..
        } if *available == (!private).then_some(false))));
        let expected = if private {
            DecisionResult::Redacted
        } else {
            DecisionResult::Error(DecisionError::Unavailable)
        };
        assert!(records.iter().any(|o| matches!(o, Observation::Decision {
            field: Field::CarryUpdate(0), result, ..
        } if *result == expected)));
    }
}

#[tokio::test]
async fn collection_availability_is_private_for_runtime_sensitive_sources() {
    use ValueReference as V;
    for present in [false, true] {
        // Only runtime sensitivity of the declared read protects the skipped
        // producer. Both the guard and the output declaration are public.
        let source = echo("source", V::input("payload"))
            .when(ConditionExpr::Eq(V::literal(present), V::literal(true)));
        let mut group = each(vec![source], LoopErrorPolicy::FailFast, 2);
        let StepAction::ForEach(config) = &mut group.action else {
            unreachable!()
        };
        config.collect.push(LoopCollection {
            name: "values".into(),
            step_id: "source".into(),
            output: "value".into(),
        });
        let mut flow = definition(vec![group]);
        flow.inputs.push(FlowInputSpec::required("payload"));
        let mut env = environment();
        env.inputs
            .insert("payload".into(), FlowValue::from(true).sensitive());
        let ((_, report), records) = observed(&flow, env).await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert_eq!(
            records
                .iter()
                .filter(|o| matches!(
                    o,
                    Observation::Read {
                        field: Field::Collect(0),
                        source: Binding {
                            producer: Some(_),
                            ..
                        },
                        available: None,
                        ..
                    }
                ))
                .count(),
            2
        );
        assert_eq!(
            records
                .iter()
                .filter(|o| matches!(
                    o,
                    Observation::Decision {
                        field: Field::Collect(0),
                        result: DecisionResult::Redacted,
                        ..
                    }
                ))
                .count(),
            2
        );
    }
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
    let (events, _) = run(&flow, environment()).await;
    assert!(events.iter().any(|e| matches!(e,FlowEvent::OutputExported {step_id,value,..} if step_id=="scope" && value.to_json()==json!(42))));
    let mut invalid = flow.clone();
    invalid.steps[1] = echo(
        "scope",
        ValueReference::Scope {
            bindings: BTreeMap::from([("unused".into(), ValueReference::input("undeclared"))]),
            value: Box::new(ValueReference::literal(1_i64)),
        },
    );
    assert!(compile_flow(&invalid, &CompileEnvironment::default()).is_err());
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
            assert_eq!(cx.resolve("ok").unwrap().to_json(), json!(7));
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
    let (events, report) = run(&flow, environment()).await;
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
async fn inspection_context_tracks_loop_scope_and_taint_in_unused_branches() {
    let mut flow = definition(vec![StepDefinition::new(
        "each",
        StepAction::ForEach(ForEachDefinition {
            items: ValueReference::coalesce([
                ValueReference::literal(FlowValue::from_json(json!(["selected"]))),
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
        FlowInputSpec::with_default("private", FlowValue::from_json(json!(["unused"]))).sensitive(),
    );
    let hooks = Arc::new(InspectionRecorder::default());
    let plan = compile_flow(&flow, &CompileEnvironment::default()).unwrap();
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
    assert!(events.iter().any(|event| matches!(event,FlowEvent::OutputExported {step_id,value,..} if step_id=="echo" && value.is_sensitive())));
    let contexts = hooks.0.lock().unwrap();
    assert!(contexts
        .iter()
        .any(|scope| scope.get("item").is_some_and(FlowValue::is_sensitive)));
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
}

#[tokio::test]
async fn repeat_continuation_taint_applies_to_later_iterations_without_an_observer() {
    for fail_when in [false, true] {
        for compiled in [false, true] {
            let predicate =
                ConditionExpr::Eq(ValueReference::input("stop"), ValueReference::literal(true));
            let mut step = repeat(
                vec![echo("body", ValueReference::literal(7_i64))],
                predicate.clone(),
                2,
            );
            if fail_when {
                let StepAction::RepeatUntil(def) = &mut step.action else {
                    unreachable!()
                };
                def.fail_when = Some(predicate);
                def.until = ConditionExpr::Eq(
                    ValueReference::literal(1_i64),
                    ValueReference::literal(2_i64),
                );
            }
            let mut flow = definition(vec![step]);
            let mut env = environment();
            if compiled {
                flow.inputs.push(FlowInputSpec::with_default(
                    "stop",
                    FlowValue::from(false).sensitive(),
                ));
                env.inputs.insert("stop".into(), false.into());
            } else {
                flow.inputs.push(FlowInputSpec::required("stop"));
                env.inputs
                    .insert("stop".into(), FlowValue::from(false).sensitive());
            }
            let (events, report) = run(&flow, env).await;
            assert_eq!(report.failures[0].code, "MaxIterations");
            let protected: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    FlowEvent::OutputExported { value, .. } => Some(value.is_sensitive()),
                    _ => None,
                })
                .collect();
            assert_eq!(protected, [false, true]);
        }
    }
}

#[tokio::test]
async fn step_context_distinguishes_compiled_privacy_and_remembered_secrets() {
    let check = mock(
        "check",
        [("v".into(), ValueReference::input("v"))].into(),
        &[],
        |cx| {
            Box::pin(async move {
                assert!(!cx.inputs["v"].is_sensitive());
                assert!(cx.is_sensitive());
                assert!(cx.contains_secret("prefix [REDACTED] suffix"));
                assert!(!cx.contains_secret("unrelated"));
                Ok(FlowOutputs::new())
            })
        },
    );
    let private_write = mock("write", Reads::new(), &[("item", true)], |cx| {
        Box::pin(async move {
            assert!(cx.is_sensitive());
            Ok([("item".into(), FlowValue::null())].into())
        })
    });
    let mut flow = definition(vec![check, private_write]);
    flow.inputs.push(FlowInputSpec::with_default(
        "v",
        FlowValue::from(true).sensitive(),
    ));
    flow.inputs
        .push(FlowInputSpec::with_default("mask", "[REDACTED]").sensitive());
    let mut env = environment();
    env.inputs.insert("v".into(), true.into());
    assert_eq!(run(&flow, env).await.1.outcome, RunOutcome::Succeeded);
}
