use super::*;
use futures::FutureExt;

fn group(id: &str, steps: Vec<StepDefinition>) -> StepDefinition {
    StepDefinition::new(
        id,
        StepAction::Group(GroupDefinition {
            steps,
            outputs: vec![],
        }),
    )
}
fn record(id: &str, order: &Arc<Mutex<Vec<String>>>) -> StepDefinition {
    let order = order.clone();
    let name = id.to_owned();
    mock(id, BTreeMap::new(), &[], move |_| {
        let order = order.clone();
        let name = name.clone();
        Box::pin(async move {
            order.lock().unwrap().push(name);
            Ok(BTreeMap::new())
        })
    })
}
fn pending(id: &str) -> StepDefinition {
    mock(id, BTreeMap::new(), &[], |_| {
        Box::pin(futures::future::pending())
    })
}

#[tokio::test]
async fn nested_cleanup_is_ordered_and_never_clears_body_failures() {
    for body_fails in [false, true] {
        for cleanup_fails in [false, true] {
            let order = Arc::new(Mutex::new(vec![]));
            let mut body = if body_fails {
                fail("body")
            } else {
                record("body", &order)
            };
            body.finally = Some(CleanupDefinition::new(vec![record("step_cleanup", &order)]));
            let mut scoped = group("scope", vec![body]);
            let mut cleanup = vec![record("group_cleanup", &order)];
            if cleanup_fails {
                cleanup.push(fail("cleanup_failure"));
            }
            scoped.finally = Some(CleanupDefinition::new(cleanup));
            let mut flow = definition(vec![scoped]);
            flow.finally = Some(CleanupDefinition::new(vec![record("flow_cleanup", &order)]));
            let (events, report) = run(&flow, environment()).await;
            assert_eq!(
                report.outcome,
                if body_fails || cleanup_fails {
                    RunOutcome::Failed
                } else {
                    RunOutcome::Succeeded
                }
            );
            assert_eq!(
                report.failures.iter().any(|f| f.failed_step == "body"),
                body_fails
            );
            assert_eq!(
                report
                    .failures
                    .iter()
                    .any(|f| f.failed_step == "cleanup_failure"
                        && f.origin == FailureOrigin::Cleanup),
                cleanup_fails
            );
            let order = order.lock().unwrap();
            assert_eq!(
                &order[order.len() - 3..],
                ["step_cleanup", "group_cleanup", "flow_cleanup"]
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, FlowEvent::CleanupFinished { .. }))
                    .count(),
                3
            );
        }
    }
}

#[tokio::test]
async fn cancellation_drains_nested_cleanup_but_drop_does_not_start_it() {
    for drop_directly in [false, true] {
        let order = Arc::new(Mutex::new(vec![]));
        let mut body = pending("pending");
        body.finally = Some(CleanupDefinition::new(vec![record("step_cleanup", &order)]));
        let mut scoped = group("scope", vec![body]);
        scoped.finally = Some(CleanupDefinition::new(vec![record(
            "group_cleanup",
            &order,
        )]));
        let mut flow = definition(vec![scoped]);
        flow.finally = Some(CleanupDefinition::new(vec![record("flow_cleanup", &order)]));
        let mut stream = execute_flow(plan(&flow), environment()).unwrap();
        while stream.next().now_or_never().is_some() {}
        if drop_directly {
            drop(stream);
            assert!(order.lock().unwrap().is_empty());
        } else {
            let report = stream.cancel().await;
            assert_eq!(report.outcome, RunOutcome::Cancelled);
            assert!(report.failures.is_empty());
            assert_eq!(
                *order.lock().unwrap(),
                ["step_cleanup", "group_cleanup", "flow_cleanup"]
            );
        }
    }
}

#[tokio::test]
async fn cancellation_at_group_start_runs_only_its_entered_cleanup() {
    let order = Arc::new(Mutex::new(vec![]));
    let mut scoped = group("scope", vec![record("body", &order)]);
    scoped.finally = Some(CleanupDefinition::new(vec![record("cleanup", &order)]));
    let mut stream = execute_flow(plan(&definition(vec![scoped])), environment()).unwrap();
    while let Some(event) = stream.next().await {
        if matches!(event, FlowEvent::StepStarted { ref step_id } if step_id == "scope") {
            break;
        }
    }
    assert_eq!(stream.cancel().await.outcome, RunOutcome::Cancelled);
    assert_eq!(*order.lock().unwrap(), ["cleanup"]);
}

#[tokio::test]
async fn cleanup_time_and_step_budgets_bound_pending_and_repeated_work() {
    for time_limit in [true, false] {
        let mut flow = definition(vec![echo("body", ValueReference::literal(1_i64))]);
        flow.finally = Some(CleanupDefinition {
            steps: if time_limit {
                vec![pending("cleanup")]
            } else {
                vec![each(
                    vec![echo("item", ValueReference::literal(1_i64))],
                    LoopErrorPolicy::Continue,
                    2,
                )]
            },
            timeout_ms: 1,
            max_steps: 1,
        });
        let (events, report) = run(&flow, environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert!(report
            .failures
            .iter()
            .any(|f| f.origin == FailureOrigin::Cleanup
                && f.code
                    == if time_limit {
                        "CleanupTimeout"
                    } else {
                        "CleanupStepLimit"
                    }));
        assert!(events
            .iter()
            .any(|e| matches!(e, FlowEvent::CleanupFinished { success: false, .. })));
    }
}

#[tokio::test]
async fn skipped_scopes_do_not_clean_and_continue_cleans_each_started_iteration() {
    let order = Arc::new(Mutex::new(vec![]));
    let mut skipped = group("skip", vec![record("never", &order)]).when(ConditionExpr::Eq(
        ValueReference::literal(1_i64),
        ValueReference::literal(2_i64),
    ));
    skipped.finally = Some(CleanupDefinition::new(vec![record("never_clean", &order)]));
    let mut body = fail("failure");
    body.finally = Some(CleanupDefinition::new(vec![record("cleanup", &order)]));
    let flow = definition(vec![
        skipped,
        each(
            vec![body, record("after", &order)],
            LoopErrorPolicy::Continue,
            2,
        ),
    ]);
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(
        *order.lock().unwrap(),
        ["cleanup", "after", "cleanup", "after"]
    );
    assert_eq!(report.failures.len(), 2);
}

#[tokio::test]
async fn group_exports_are_isolated_typed_and_sensitive_even_after_failure() {
    let secret = FlowValue::from("synthetic-secret").sensitive();
    let mut scoped = group("scope", vec![echo("inner", ValueReference::input("value"))]);
    if let StepAction::Group(g) = &mut scoped.action {
        g.outputs.push(FlowOutputSpec {
            name: "value".into(),
            value: ValueReference::step_output("inner", "value"),
        });
    }
    scoped.finally = Some(CleanupDefinition::new(vec![echo(
        "cleanup",
        ValueReference::step_output("inner", "value"),
    )]));
    let mut flow = definition(vec![scoped.clone()]);
    flow.inputs.push(FlowInputSpec::required("value"));
    output(
        &mut flow,
        "result",
        ValueReference::step_output("scope", "value"),
    );
    let env = FlowSessionEnvironment {
        inputs: BTreeMap::from([("value".into(), secret)]),
        ..environment()
    };
    let (events, report) = run(&flow, env).await;
    assert!(report.outputs["result"].is_sensitive());
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("synthetic-secret"));
    flow.outputs[0].value = ValueReference::step_output("inner", "value");
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
    flow.outputs[0].value = ValueReference::step_output("cleanup", "value");
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
}

#[test]
fn group_and_cleanup_depth_and_expanded_step_budgets_are_checked() {
    let mut step = echo("leaf", ValueReference::literal(1_i64));
    for i in 0..8 {
        step = group(&format!("g{i}"), vec![step]);
    }
    assert!(compile_flow(
        &definition(vec![step.clone()]),
        &CompileEnvironment::default()
    )
    .is_ok());
    let mut flow = definition(vec![step]);
    flow.finally = Some(CleanupDefinition::new(vec![echo(
        "cleanup",
        ValueReference::literal(1_i64),
    )]));
    assert!(compile_flow(&flow, &CompileEnvironment { max_steps: Some(9) }).is_err());
    assert!(compile_flow(
        &flow,
        &CompileEnvironment {
            max_steps: Some(10)
        }
    )
    .is_ok());
    flow.finally.as_mut().unwrap().timeout_ms = 0;
    assert!(compile_flow(&flow, &CompileEnvironment::default()).is_err());
    let mut deep = echo("end", ValueReference::literal(1_i64));
    for i in 0..65 {
        deep = group(&format!("deep{i}"), vec![deep]);
    }
    assert!(compile_flow(&definition(vec![deep]), &CompileEnvironment::default()).is_err());
}

#[tokio::test]
async fn failed_group_exports_taint_fallbacks_without_publishing_partial_values() {
    let dynamic = mock("inner", BTreeMap::new(), &[("value", false)], |_| {
        Box::pin(async {
            Ok(BTreeMap::from([(
                "value".into(),
                FlowValue::from("synthetic-group-value").sensitive(),
            )]))
        })
    });
    let mut scoped = group("scope", vec![dynamic, fail("failure")]);
    if let StepAction::Group(g) = &mut scoped.action {
        g.outputs.push(FlowOutputSpec {
            name: "value".into(),
            value: ValueReference::step_output("inner", "value"),
        });
    }
    let fallback = echo(
        "fallback",
        ValueReference::coalesce([
            ValueReference::step_output("scope", "value"),
            ValueReference::literal("empty"),
        ]),
    );
    let flow = definition(vec![each(
        vec![scoped, fallback],
        LoopErrorPolicy::Continue,
        2,
    )]);
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert!(!events
        .iter()
        .any(|e| matches!(e,FlowEvent::OutputExported{step_id,..} if step_id=="scope")));
    assert!(events.iter().any(|e|matches!(e,FlowEvent::OutputExported{step_id,value,..} if step_id=="fallback" && value.is_sensitive())));
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("synthetic-group-value"));
}

#[tokio::test]
async fn rejected_inner_cleanup_attempt_preserves_outer_budget() {
    for expires in [false, true] {
        let order = Arc::new(Mutex::new(Vec::new()));
        let clock = Arc::new(TestClock::default());
        let observed = order.clone();
        let advance = clock.clone();
        let first = mock("first", BTreeMap::new(), &[], move |_| {
            observed.lock().unwrap().push("first".into());
            if expires {
                advance.now.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { Ok(BTreeMap::new()) })
        });
        let mut inner = group("nested", vec![record("body", &order)]);
        let mut cleanup = CleanupDefinition::new(vec![first, record("rejected", &order)]);
        cleanup.max_steps = if expires { 2 } else { 1 };
        cleanup.timeout_ms = if expires { 1 } else { 5000 };
        inner.finally = Some(cleanup);
        let mut flow = definition(vec![record("main", &order)]);
        let mut cleanup = CleanupDefinition::new(vec![inner, record("tail", &order)]);
        cleanup.max_steps = 4;
        flow.finally = Some(cleanup);
        let (_, report) = run(
            &flow,
            FlowSessionEnvironment {
                clock,
                ..environment()
            },
        )
        .await;
        assert_eq!(*order.lock().unwrap(), ["main", "body", "first", "tail"]);
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].failed_step, "nested");
        assert_eq!(
            report.failures[0].code,
            if expires {
                "CleanupTimeout"
            } else {
                "CleanupStepLimit"
            }
        );
    }
}
