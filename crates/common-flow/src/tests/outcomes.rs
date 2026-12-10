use super::*;
use futures::FutureExt;

fn condition(pass: bool) -> ConditionExpr {
    ConditionExpr::Eq(ValueReference::literal(pass), ValueReference::literal(true))
}
fn assertion(id: &str, pass: bool) -> StepDefinition {
    StepDefinition::new(id, StepAction::Assert(condition(pass)))
}
fn annotated(id: &str, pass: bool) -> StepDefinition {
    let mut step = assertion(id, pass);
    step.known_issue = Some(KnownIssue {
        reference: "#123".into(),
        reason: "Tracked assertion mismatch".into(),
        expected: ExpectedFailure {
            code: "AssertionFailed".into(),
            assertions: vec!["condition".into()],
        },
    });
    step
}
fn prerequisite(mut step: StepDefinition, pass: bool) -> StepDefinition {
    step.precondition = Some(Precondition {
        condition: condition(pass),
        reason: "Required sample is available".into(),
    });
    step
}
fn classifications(report: &RunReport) -> &OutcomeReport {
    report.outcomes.as_ref().unwrap()
}

#[tokio::test]
async fn blocking_suppresses_io_outputs_and_dependent_fallbacks_but_not_independent_work() {
    let calls = Arc::new(AtomicU64::new(0));
    let observed = calls.clone();
    let protected = prerequisite(
        mock("source", BTreeMap::new(), &[("value", false)], move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { panic!("blocked action must not run") })
        }),
        false,
    );
    let dependent = echo(
        "dependent",
        ValueReference::Coalesce(vec![
            ValueReference::step_output("source", "value"),
            ValueReference::literal(7_i64),
        ]),
    );
    let mut ordinary = assertion("ordinary", false);
    ordinary.when = Some(condition(false));
    let mut flow = definition(vec![
        protected,
        dependent,
        ordinary,
        assertion("independent", true),
    ]);
    output(
        &mut flow,
        "required",
        ValueReference::step_output("source", "value"),
    );
    let (events, report) = run(&flow, environment()).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(report.outcome, RunOutcome::Blocked);
    assert!(report.outputs.is_empty() && report.failures.is_empty());
    assert!(!events
        .iter()
        .any(|e| matches!(e, FlowEvent::OutputExported { .. })));
    assert_eq!(
        classifications(&report).counts,
        OutcomeCounts {
            blocked: 2,
            skipped: 1,
            passed: 1,
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn expected_assertion_failure_and_xpass_preserve_the_original_contract() {
    for pass in [false, true] {
        let (events, report) = run(
            &definition(vec![annotated("contract", pass)]),
            environment(),
        )
        .await;
        assert_eq!(report.outcome, RunOutcome::Succeeded);
        assert!(report.failures.is_empty());
        let classification = &classifications(&report).steps[0];
        assert_eq!(
            classification.outcome,
            if pass {
                StepClassificationKind::Xpass
            } else {
                StepClassificationKind::Xfail
            }
        );
        let known = classification.known_issue.as_ref().unwrap();
        assert_eq!(
            known.original_failure.as_ref().map(|f| f.code.as_str()),
            if pass { None } else { Some("AssertionFailed") }
        );
        assert!(events.iter().any(
            |e| matches!(e, FlowEvent::AssertionEvaluated { success, .. } if *success == pass)
        ));
    }
}

#[tokio::test]
async fn expression_errors_and_cleanup_failures_cannot_be_suppressed() {
    let mut malformed = annotated("invalid", true);
    malformed.action = StepAction::Assert(ConditionExpr::Eq(
        ValueReference::Len(Box::new(ValueReference::literal(1_i64))),
        ValueReference::literal(0_i64),
    ));
    let (_, report) = run(&definition(vec![malformed]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "AssertionEvaluation");
    assert_eq!(
        classifications(&report).steps[0]
            .known_issue
            .as_ref()
            .unwrap()
            .outcome,
        ExpectationOutcome::Unmatched
    );
    for pass in [false, true] {
        let mut step = annotated("contract", pass);
        step.finally = Some(CleanupDefinition::new(vec![fail("cleanup")]));
        let (_, report) = run(&definition(vec![step]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].origin, FailureOrigin::Cleanup);
        let result = classifications(&report).steps.last().unwrap();
        assert_eq!(result.outcome, StepClassificationKind::Failed);
        assert_eq!(
            result.known_issue.as_ref().unwrap().outcome,
            if pass {
                ExpectationOutcome::Xpass
            } else {
                ExpectationOutcome::Xfail
            }
        );
    }
}

#[tokio::test]
async fn blocked_and_cancelled_steps_never_receive_expected_failure_classification() {
    let blocked = prerequisite(annotated("blocked", false), false);
    let (_, report) = run(&definition(vec![blocked]), environment()).await;
    assert!(classifications(&report).steps[0].known_issue.is_none());
    let mut step = annotated("contract", false);
    step.finally = Some(CleanupDefinition::new(vec![assertion("cleanup", true)]));
    let mut stream = execute_flow(plan(&definition(vec![step])), environment()).unwrap();
    while let Some(event) = stream.next().await {
        if matches!(event, FlowEvent::StepStarted { ref step_id } if step_id == "contract") {
            break;
        }
    }
    let report = stream.cancel().await;
    assert_eq!(report.outcome, RunOutcome::Cancelled);
    assert_eq!(classifications(&report).counts.cancelled, 1);
    assert_eq!(
        classifications(&report).counts.xfail + classifications(&report).counts.xpass,
        0
    );
    assert_eq!(classifications(&report).counts.passed, 1); // shielded cleanup
}

#[tokio::test]
async fn blocked_nested_groups_and_loops_do_not_evaluate_missing_exports_or_poll_conditions() {
    let child = prerequisite(echo("value", ValueReference::literal(1_i64)), false);
    let group = StepDefinition::new(
        "scenario",
        StepAction::Group(GroupDefinition {
            steps: vec![child.clone()],
            outputs: vec![FlowOutputSpec {
                name: "value".into(),
                value: ValueReference::step_output("value", "value"),
            }],
        }),
    );
    let polling = repeat(
        vec![child],
        ConditionExpr::Eq(
            ValueReference::step_output("value", "value"),
            ValueReference::literal(1_i64),
        ),
        3,
    );
    for step in [group, polling] {
        let (_, report) = run(&definition(vec![step]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Blocked);
        assert!(report.failures.is_empty());
        assert_eq!(classifications(&report).counts.blocked, 2);
    }
    let nested = each(
        vec![
            prerequisite(assertion("sample", false), false),
            annotated("tracked", false),
            assertion("pass", true),
        ],
        LoopErrorPolicy::Continue,
        2,
    );
    let (_, report) = run(&definition(vec![nested]), environment()).await;
    let counts = &classifications(&report).counts;
    assert_eq!((counts.blocked, counts.xfail, counts.passed), (3, 2, 2));
    assert_eq!(report.outcome, RunOutcome::Blocked);
    assert_eq!(classifications(&report).steps[0].iteration[0].index, 0);
    assert_eq!(classifications(&report).steps[3].iteration[0].index, 1);
}

#[tokio::test]
async fn mixed_continue_results_keep_unexpected_failures_and_original_failure_counts() {
    let flow = definition(vec![each(
        vec![
            annotated("tracked", false),
            fail("unexpected"),
            assertion("pass", true),
        ],
        LoopErrorPolicy::Continue,
        2,
    )]);
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(report.failures.len(), 2);
    assert_eq!(classifications(&report).counts.xfail, 2);
    assert_eq!(classifications(&report).counts.failed, 3);
    let count = mock("observed", BTreeMap::new(), &[("value", false)], |cx| {
        Box::pin(async move {
            Ok(BTreeMap::from([(
                "value".into(),
                FlowValue::from(cx.run_failure_count as i128),
            )]))
        })
    });
    let mut flow = definition(vec![annotated("tracked", false), count]);
    output(
        &mut flow,
        "raw_failures",
        ValueReference::step_output("observed", "value"),
    );
    let (_, report) = run(&flow, environment()).await;
    assert_eq!(report.outputs["raw_failures"].to_json(), json!(1));
}

#[tokio::test]
async fn sensitive_reasons_and_matching_metadata_are_redacted() {
    let secret = "synthetic-classification-secret";
    let mut step = annotated("contract", false);
    step.action = StepAction::Assert(ConditionExpr::Eq(
        ValueReference::literal(FlowValue::from(secret).sensitive()),
        ValueReference::literal("different"),
    ));
    let issue = step.known_issue.as_mut().unwrap();
    issue.reference = secret.into();
    issue.reason = secret.into();
    let mut blocked = prerequisite(assertion("blocked", true), false);
    blocked.precondition.as_mut().unwrap().condition = condition(false);
    blocked.precondition.as_mut().unwrap().reason = secret.into();
    let (events, report) = run(&definition(vec![step, blocked]), environment()).await;
    assert_eq!(report.outcome, RunOutcome::Blocked);
    assert!(!serde_json::to_string(&events).unwrap().contains(secret));
    assert!(!format!("{report:?}").contains(secret));
}

#[test]
fn malformed_or_broad_annotations_fail_compilation_and_do_not_leak_metadata() {
    let mut invalid = Vec::new();
    for (code, ids) in [
        ("Any", vec!["condition"]),
        ("AssertionFailed", vec![]),
        ("AssertionFailed", vec!["condition", "condition"]),
        ("AssertionFailed", vec!["missing"]),
    ] {
        let mut step = annotated("contract", false);
        step.known_issue.as_mut().unwrap().expected = ExpectedFailure {
            code: code.into(),
            assertions: ids.into_iter().map(str::to_owned).collect(),
        };
        invalid.push(definition(vec![step]));
    }
    let mut flow = definition(vec![]);
    flow.finally = Some(CleanupDefinition::new(vec![annotated("cleanup", false)]));
    invalid.push(flow);
    let mut empty = prerequisite(assertion("a", true), false);
    empty.precondition.as_mut().unwrap().reason.clear();
    invalid.push(definition(vec![empty]));
    for flow in invalid {
        let errors = compile_flow(&flow, &CompileEnvironment::default())
            .err()
            .unwrap();
        assert!(errors
            .iter()
            .any(|e| e.code == DiagnosticCode::Domain("InvalidClassification".into())));
    }
}

#[tokio::test]
async fn unannotated_reports_and_events_remain_unchanged() {
    let (events, report) = run(&definition(vec![assertion("normal", true)]), environment()).await;
    assert!(report.outcomes.is_none());
    assert!(serde_json::to_value(&report)
        .unwrap()
        .get("outcomes")
        .is_none());
    assert!(!events
        .iter()
        .any(|e| matches!(e, FlowEvent::StepClassified { .. })));
    // Exhausting a normally completed stream remains immediate.
    let mut stream = execute_flow(
        plan(&definition(vec![assertion("complete", true)])),
        environment(),
    )
    .unwrap();
    while stream.next().await.is_some() {}
    assert!(stream.next().now_or_never().unwrap().is_none());
}

#[tokio::test]
async fn group_exports_cannot_bridge_blocked_dependencies_with_fallbacks() {
    for fallback in [false, true] {
        let source = prerequisite(echo("required", ValueReference::literal(7_i64)), false);
        let reference = ValueReference::step_output("required", "value");
        let group = StepDefinition::new(
            "bridge",
            StepAction::Group(GroupDefinition {
                steps: vec![assertion("body", true)],
                outputs: vec![FlowOutputSpec {
                    name: "value".into(),
                    value: if fallback {
                        ValueReference::Coalesce(vec![reference, ValueReference::literal(99_i64)])
                    } else {
                        reference
                    },
                }],
            }),
        );
        let dependent = mock(
            "effect",
            BTreeMap::from([(
                "value".into(),
                ValueReference::step_output("bridge", "value"),
            )]),
            &[],
            |_| panic!("a blocked dependency cannot perform a domain side effect"),
        );
        let (events, report) =
            run(&definition(vec![source, group, dependent]), environment()).await;
        assert_eq!(report.outcome, RunOutcome::Blocked);
        assert!(report.failures.is_empty());
        assert_eq!(classifications(&report).counts.blocked, 3);
        assert!(!events.iter().any(|e| matches!(e, FlowEvent::StepStarted { step_id } if step_id == "body" || step_id == "effect")));
        assert!(!events.iter().any(
            |e| matches!(e, FlowEvent::OutputExported { step_id, .. } if step_id == "bridge")
        ));
    }
}
