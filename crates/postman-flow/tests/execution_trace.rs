#[cfg(feature = "http")]
mod support;

use futures::StreamExt;
use postman_flow::{
    kernel::{
        self, FailureOrigin, FlowEvent as K, IterationFailure, LoopFinishReason, RunOutcome,
        RunReport,
    },
    multi::{self, trace::*, CompiledFlow, MultiEvent, MultiSession},
};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};

fn compile(steps: Value) -> CompiledFlow {
    let doc = json!({"schema_version":2,"flow":{"name":"SYNTH","steps":steps}});
    multi::compile_flow(&doc.to_string(), &Default::default()).unwrap()
}

fn nested(count: usize) -> CompiledFlow {
    compile(json!([{
        "id":"outer","kind":"for_each","max_iterations":count,"as":"n",
        "items":{"literal":vec![1; count]},"steps":[{
            "id":"inner","kind":"for_each","max_iterations":2,"on_error":"continue","as":"item",
            "items":{"literal":[null,null]},"steps":[
                {"id":"skip","kind":"iteration_outcome","when":{"eq":[{"literal":0},{"literal":1}]}},
                {"id":"badSYNTH","kind":"iteration_outcome","when":{"eq":[
                    {"merge":[{"literal":{}},{"input":"item"}]},{"literal":{}}
                ]}},
                {"id":"recover","kind":"iteration_outcome"}
            ]
        }]
    }]))
}

struct NoRandom;
impl kernel::RandomProvider for NoRandom {
    fn uuid(&self) -> uuid::Uuid {
        panic!("trace consumed a Flow UUID")
    }
    fn random_int(&self) -> u64 {
        panic!("trace consumed Flow randomness")
    }
}

fn assert_send<T: Send>(_: &T) {}

fn assert_safe<T: serde::Serialize + std::fmt::Debug>(item: &T) -> usize {
    let encoded = serde_json::to_string(item).unwrap();
    assert!(!encoded.contains("SYNTH"));
    assert!(!format!("{item:?}").contains("SYNTH"));
    encoded.len()
}

#[derive(Default)]
struct Recording {
    id: Option<TraceId>,
    bytes: usize,
    outcome: Option<RunOutcome>,
}

impl TraceSink for Recording {
    type Error = ();
    fn on_update(&mut self, update: &TraceUpdate<'_>) -> Result<(), ()> {
        assert_eq!(*self.id.get_or_insert(update.trace_id), update.trace_id);
        self.bytes += assert_safe(update);
        self.outcome = update.summary.outcome;
        Ok(())
    }
}

async fn run(plan: &CompiledFlow, options: TraceOptions) -> ExecutionTrace {
    let mut recorder = Recording::default();
    let mut builder = ExecutionTraceBuilder::new(plan, options);
    let session = MultiSession {
        random: Arc::new(NoRandom),
        ..Default::default()
    };
    let mut run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        support::FakeTransport::new([]),
        session,
    )
    .unwrap();
    assert_send(&run);
    assert_send(&builder);
    let mut result = None;
    while let Some(item) = run.next().await {
        if let Some(update) = builder.observe(&item, Some(&run)) {
            assert_send(&update);
            recorder.on_update(&update).unwrap();
        }
        if let MultiEvent::Kernel(K::FlowFinished { report }) = item.unwrap() {
            result = Some(report);
        }
    }
    let report = result.unwrap();
    let trace = builder.finish();
    assert_send(&trace);
    assert!(trace.retained_bytes <= options.limits.effective_max_bytes());
    assert!(trace.update_bytes <= options.limits.max_update_bytes);
    assert!(recorder.bytes <= trace.update_bytes);
    if options.enabled {
        assert_eq!(trace.summary.failure_count, report.failures.len());
        assert_eq!(trace.summary.outcome, Some(report.outcome));
        if recorder.id.is_some() {
            assert_eq!(recorder.id, Some(trace.trace_id));
            assert_eq!(recorder.outcome, trace.summary.outcome);
        }
    }
    trace
}

#[tokio::test]
async fn nested_condition_failures_and_skips_have_distinct_invocations_and_one_failure_each() {
    let plan = nested(2);
    let trace = run(&plan, TraceOptions::default()).await;
    assert!(assert_safe(&trace) <= trace.retained_bytes);
    assert_eq!(trace.summary.outcome, Some(RunOutcome::CompletedWithErrors));
    assert_eq!(trace.summary.failure_count, 4);
    assert_eq!(trace.spans.len(), 22);
    let json = serde_json::to_value(&trace).unwrap();
    assert_ne!(trace.trace_id.to_bytes(), [0; 16]);
    assert_eq!(json["trace_id"], hex::encode(trace.trace_id.to_bytes()));
    assert_ne!(
        run(&plan, TraceOptions::default()).await.trace_id,
        trace.trace_id
    );

    let mut ids = HashSet::new();
    for (i, span) in trace.spans.iter().enumerate() {
        assert!(ids.insert(span.span_id));
        assert_ne!(span.span_id.to_bytes(), [0; 8]);
        assert_eq!(
            json["spans"][i]["span_id"],
            hex::encode(span.span_id.to_bytes())
        );
        if i != 0 {
            assert!(ids.contains(&span.parent_span_id.unwrap()));
            assert_eq!(span.start_offset_ms, None);
            assert_eq!(span.duration_ms, None);
        }
    }
    let root = &trace.spans[0];
    assert!(root.duration_ms.is_some());
    assert_eq!(root.parent_span_id, None);
    assert_eq!(root.status, SpanStatus::Ok);
    let outer = &trace.spans[1];
    assert_eq!(outer.parent_span_id, Some(root.span_id));
    assert_eq!(outer.loop_finish_reason, Some(LoopFinishReason::Completed));
    for (n, group) in trace.spans[2..].as_chunks::<10>().0.iter().enumerate() {
        assert_eq!(group[0].parent_span_id, Some(outer.span_id));
        assert_eq!(group[0].attributes, [Attribute::Iteration(n)]);
        let inner = &group[1];
        assert_eq!(inner.parent_span_id, Some(group[0].span_id));
        assert_eq!(inner.status, SpanStatus::Ok);
        for (i, iteration) in group[2..].as_chunks::<4>().0.iter().enumerate() {
            let [parent, skip, bad, recover] = iteration;
            assert_eq!(parent.parent_span_id, Some(inner.span_id));
            assert_eq!(parent.attributes, [Attribute::Iteration(i)]);
            assert_eq!(parent.status, SpanStatus::Error);
            for leaf in [skip, bad, recover] {
                assert_eq!(leaf.parent_span_id, Some(parent.span_id));
            }
            assert!(skip.skipped);
            assert_eq!(skip.status, SpanStatus::Unset);
            assert_eq!(recover.status, SpanStatus::Ok);
            assert_eq!(bad.status, SpanStatus::Error);
            assert!(bad.attributes.contains(&Attribute::StepId(0)));
            assert_eq!(bad.events.len(), 1);
            assert_eq!(bad.events[0].name, "flow.failure");
            assert_eq!(
                bad.events[0].attributes,
                [
                    Attribute::ErrorOrigin(FailureOrigin::Step),
                    Attribute::ErrorCategory("condition_failed")
                ]
            );
        }
    }
    assert_eq!(
        trace
            .spans
            .iter()
            .flat_map(|s| &s.events)
            .filter(|e| e.name == "flow.failure")
            .count(),
        4
    );
}

#[tokio::test]
async fn exhausted_limits_keep_terminal_evidence_and_bound_cumulative_updates() {
    let plan = nested(100);
    let trace = run(
        &plan,
        TraceOptions {
            limits: TraceLimits {
                max_bytes: 8192,
                max_spans: 7,
                max_depth: 5,
                max_events_per_span: 1,
                max_attributes: 1,
                max_update_bytes: 2500,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    assert!(assert_safe(&trace) <= trace.retained_bytes);
    assert_eq!(trace.spans.len(), 7);
    assert_eq!(trace.summary.omitted.spans, 995);
    assert!(trace.summary.omitted.events > 0);
    assert!(trace.summary.omitted.updates > 0);
    assert!(trace.summary.omitted.attributes > 0);
    assert_eq!(trace.summary.failure_count, 200);
    assert_eq!(trace.summary.omitted.failures, 200);
    let failure = trace.summary.first_failure.unwrap();
    assert_eq!(failure.category, "condition_failed");
    assert_eq!(failure.span_id, None);
    assert_eq!(failure.step_id, Some(0));
    assert_eq!(failure.iteration, [Some(0), Some(0), None]);
    assert_eq!(
        serde_json::to_value(failure).unwrap()["iteration"],
        json!([0, 0])
    );
    assert_eq!(trace.summary.outcome, Some(RunOutcome::CompletedWithErrors));
    for limits in [
        TraceLimits {
            max_bytes: 0,
            max_update_bytes: 0,
            ..Default::default()
        },
        TraceLimits {
            max_spans: 0,
            ..Default::default()
        },
    ] {
        let trace = run(
            &nested(1),
            TraceOptions {
                limits,
                ..Default::default()
            },
        )
        .await;
        assert!(trace.spans.is_empty());
        assert_eq!(trace.summary.failure_count, 2);
        assert_eq!(
            trace.summary.first_failure.unwrap().origin,
            FailureOrigin::Step
        );
    }
    let off = run(
        &nested(1),
        TraceOptions {
            enabled: false,
            ..Default::default()
        },
    )
    .await;
    assert!(off.spans.is_empty());
    assert_eq!(off.update_bytes, 0);
    assert!(off.summary.outcome.is_none());
}

#[test]
fn terminal_only_origins_are_typed_and_untrusted_diagnostics_never_cross_the_boundary() {
    let plan = nested(1);
    let mut builder = ExecutionTraceBuilder::new(&plan, TraceOptions::default());
    let failures = [
        FailureOrigin::RunStart,
        FailureOrigin::FlowOutput,
        FailureOrigin::RunFinish,
    ]
    .map(|origin| IterationFailure {
        origin,
        failed_step: "SYNTH".into(),
        iteration: vec![],
        code: "SYNTH".into(),
        message: "driver message SYNTH".into(),
    })
    .to_vec();
    let report = RunReport {
        outcome: RunOutcome::Failed,
        elapsed_ms: 321,
        failures,
        outputs: [("SYNTH".into(), kernel::FlowValue::from("SYNTH"))].into(),
    };
    let item = Ok(MultiEvent::Kernel(K::FlowFinished { report }));
    let update = builder.observe(&item, None).unwrap();
    assert_safe(&update);
    let trace = builder.finish();
    assert_safe(&trace);
    assert_eq!(trace.spans[0].duration_ms, Some(321));
    assert_eq!(trace.spans[0].status, SpanStatus::Error);
    assert_eq!(trace.summary.failure_count, 3);
    assert_eq!(trace.summary.first_failure.unwrap().category, "other");
    let events = &serde_json::to_value(&trace).unwrap()["spans"][0]["events"];
    for (i, origin) in ["run_start", "flow_output", "run_finish"]
        .iter()
        .enumerate()
    {
        assert_eq!(events[i]["attributes"][0]["flow.error.origin"], *origin);
    }
}

#[test]
fn links_previews_waits_and_incomplete_streams_are_bounded() {
    let plan = nested(1);
    let mut builder = ExecutionTraceBuilder::new(
        &plan,
        TraceOptions {
            limits: TraceLimits {
                max_links_per_span: 1,
                max_events_per_span: 2,
                max_preview_bytes: 16,
                ..Default::default()
            },
            inspection: TraceInspection::OutputTypes,
            ..Default::default()
        },
    );
    let emit = |e| Ok(MultiEvent::Kernel(e));
    let start = |id: &str| emit(K::StepStarted { step_id: id.into() });
    let source = builder
        .observe(&start("recover"), None)
        .unwrap()
        .span
        .unwrap()
        .span_id;
    builder.observe(
        &emit(K::StepFinished {
            step_id: "recover".into(),
            success: true,
        }),
        None,
    );
    builder.observe(&start("inner"), None);
    assert!(builder.link(source).is_some());
    assert!(builder.link(source).is_none());
    builder.observe(
        &emit(K::LoopWaiting {
            step_id: "inner".into(),
            index: 3,
            interval_ms: 12,
        }),
        None,
    );
    for value in [
        kernel::FlowValue::from("SYNTH".repeat(200_000)),
        kernel::FlowValue::from("SYNTH").sensitive(),
    ] {
        builder.observe(
            &emit(K::OutputExported {
                step_id: "inner".into(),
                name: "v".into(),
                value,
            }),
            None,
        );
    }
    let trace = builder.finish();
    assert_safe(&trace);
    assert_eq!(trace.summary.outcome, None);
    assert!(!trace.summary.stream_error);
    assert_eq!(trace.summary.omitted.links, 1);
    assert_eq!(trace.summary.omitted.events, 1);
    assert_eq!(trace.summary.omitted.truncated_previews, 1);
    let last = trace.spans.last().unwrap();
    assert_eq!(last.status, SpanStatus::Unset);
    assert_eq!(last.links[0].span_id, source);
    assert_eq!(last.events[0].name, "flow.loop.wait");
    assert_eq!(
        last.events[0].attributes,
        [Attribute::Iteration(3), Attribute::IntervalMs(12)]
    );

    let mut builder = ExecutionTraceBuilder::new(&plan, TraceOptions::default());
    assert_safe(&builder.observe(&Err("SYNTH".into()), None).unwrap());
    assert!(builder.observe(&start("badSYNTH"), None).is_none());
    let trace = builder.finish();
    assert_safe(&trace);
    assert_eq!(trace.summary.outcome, None);
    assert!(trace.summary.stream_error);
    assert_eq!(trace.spans[0].status, SpanStatus::Error);
}

#[cfg(feature = "http")]
#[path = "execution_trace/http.rs"]
mod http;

#[cfg(feature = "sql")]
#[tokio::test]
async fn sql_failures_are_categorical_and_queries_rows_and_parameters_are_private() {
    let dir = tempfile::tempdir().unwrap();
    let profile = postman_flow::sql::DatasourceProfile::sqlite(
        dir.path().join("privateSYNTH.db"),
        Default::default(),
    );
    let runtime = postman_flow::sql::SqlRuntime::new([("demo".into(), profile)].into());
    let source = include_str!("../examples/multi_domain/sqlite_code.flow.yaml")
        .replace("default: A17", "default: boundSYNTH")
        .replace(
            "SELECT :code AS code",
            "SELECT :code AS code, 'rowSYNTH' AS extra",
        );
    for fail in [true, false] {
        let doc = if fail {
            source.replace(
                "expected: {input: code}",
                "expected: {literal: mismatchSYNTH}",
            )
        } else {
            source.clone()
        };
        let plan = multi::compile_flow(&doc, &Default::default()).unwrap();
        let mut builder = ExecutionTraceBuilder::new(
            &plan,
            TraceOptions {
                inspection: TraceInspection::OutputTypes,
                ..Default::default()
            },
        );
        let mut run = multi::execute_document(
            plan.clone(),
            #[cfg(feature = "http")]
            support::FakeTransport::new([]),
            MultiSession {
                sql: Some(runtime.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        while let Some(item) = run.next().await {
            if let Some(update) = builder.observe(&item, Some(&run)) {
                assert_safe(&update);
            }
        }
        let trace = builder.finish();
        assert_safe(&trace);
        assert!(!serde_json::to_string(&trace).unwrap().contains("SELECT"));
        let step = &trace.spans[1];
        assert_eq!(step.name, "flow.step.sql");
        if fail {
            assert_eq!(
                trace.summary.first_failure.unwrap().category,
                "sql_assertion"
            );
            assert_eq!(trace.summary.failure_count, 1);
            assert_eq!(step.status, SpanStatus::Error);
        } else {
            assert_eq!(step.status, SpanStatus::Ok);
            assert_eq!(step.events[0].name, "flow.output.exported");
        }
    }
}

#[tokio::test]
async fn byte_pressure_alone_drops_details_and_retains_the_terminal_summary() {
    let plan = nested(2);
    for max_bytes in [1024, 2048, 4096, 8192] {
        let trace = run(
            &plan,
            TraceOptions {
                limits: TraceLimits {
                    max_bytes,
                    max_string_bytes: 2,
                    max_update_bytes: max_bytes,
                    ..Default::default()
                },
                inspection: TraceInspection::OutputTypes,
                ..Default::default()
            },
        )
        .await;
        assert!(assert_safe(&trace) <= max_bytes);
        assert!(trace.summary.omitted.spans > 0);
        assert_eq!(trace.summary.failure_count, 4);
        assert_eq!(
            trace.summary.first_failure.unwrap().iteration,
            [Some(0), Some(0), None]
        );
        for span in &trace.spans {
            for event in &span.events {
                assert!(event.attributes.iter().all(|attr| !matches!(
                    attr,
                    Attribute::ErrorCategory(_) | Attribute::OutputPreview(_)
                )));
            }
        }
    }
}

#[test]
fn ignored_observations_and_replayed_failures_never_consume_update_budget() {
    let plan = nested(1);
    let mut builder = ExecutionTraceBuilder::new(&plan, TraceOptions::default());
    let stale = Ok(MultiEvent::Kernel(K::StepFailed {
        failure: IterationFailure {
            origin: FailureOrigin::Step,
            iteration: vec![kernel::IterationLocation {
                step_id: "outer".into(),
                index: 0,
            }],
            failed_step: "inner".into(),
            code: "ConditionFailed".into(),
            message: "SYNTH".into(),
        },
    }));
    assert!(builder.observe(&stale, None).is_none());
    let fail = Ok(MultiEvent::Kernel(K::StepFailed {
        failure: IterationFailure {
            origin: FailureOrigin::Step,
            iteration: vec![],
            failed_step: "badSYNTH".into(),
            code: "ConditionFailed".into(),
            message: "SYNTH".into(),
        },
    }));
    assert!(builder.observe(&fail, None).is_some());
    let log = Ok(MultiEvent::Kernel(K::Log {
        step_id: "badSYNTH".into(),
        value: kernel::FlowValue::from("SYNTH"),
    }));
    assert!(builder.observe(&log, None).is_none());
    assert!(builder.observe(&fail, None).is_none());
    let trace = builder.finish();
    assert_eq!(trace.summary.failure_count, 1);
    assert_eq!(trace.spans[1].name, "flow.step.iteration_outcome");
    assert_eq!(trace.summary.omitted.updates, 0);

    for limits in [
        TraceLimits {
            max_spans: 0,
            ..Default::default()
        },
        TraceLimits {
            max_update_bytes: 0,
            ..Default::default()
        },
    ] {
        let mut builder = ExecutionTraceBuilder::new(
            &plan,
            TraceOptions {
                limits,
                ..Default::default()
            },
        );
        for item in [&fail, &fail, &log] {
            assert!(builder.observe(item, None).is_none());
        }
        assert_eq!(builder.finish().summary.omitted.updates, 1);
    }
}

#[test]
fn fixed_summary_is_fully_charged_even_for_tiny_byte_budgets() {
    let plan = nested(1);
    for max_bytes in [0, 1, 767, 768, 769, 1407, 1408] {
        let limits = TraceLimits {
            max_bytes,
            ..Default::default()
        };
        let mut builder = ExecutionTraceBuilder::new(
            &plan,
            TraceOptions {
                limits,
                ..Default::default()
            },
        );
        builder.observe(
            &Ok(MultiEvent::Kernel(K::FlowFinished {
                report: RunReport {
                    outcome: RunOutcome::Failed,
                    failures: vec![IterationFailure {
                        origin: FailureOrigin::RunFinish,
                        iteration: vec![],
                        failed_step: "SYNTH".into(),
                        code: "SqlUnclosedTransaction".into(),
                        message: "SYNTH".into(),
                    }],
                    outputs: Default::default(),
                    elapsed_ms: 42,
                },
            })),
            None,
        );
        let trace = builder.finish();
        assert!(assert_safe(&trace) <= trace.retained_bytes);
        assert_eq!(limits.effective_max_bytes(), max_bytes.max(768));
        assert!(trace.retained_bytes <= limits.effective_max_bytes());
        if max_bytes < 1408 {
            assert!(trace.spans.is_empty());
            assert_eq!(trace.retained_bytes, 768);
        } else {
            assert_eq!(trace.spans.len(), 1);
        }
        assert_eq!(trace.summary.outcome, Some(RunOutcome::Failed));
        assert_eq!(
            trace.summary.first_failure.unwrap().origin,
            FailureOrigin::RunFinish
        );
    }
}
