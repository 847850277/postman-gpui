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
    timed: Vec<(SpanId, u64, Option<RunOutcome>)>,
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
        if let Some(TraceSpan {
            span_id,
            duration_ms: Some(ms),
            ..
        }) = update.span
        {
            self.timed.push((*span_id, *ms, self.outcome));
        }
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
        metadata: Default::default(),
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
#[path = "execution_trace/sql.rs"]
mod sql;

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
            metadata: Default::default(),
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
            metadata: Default::default(),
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
                        metadata: Default::default(),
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

#[derive(Default)]
struct VirtualClock(Arc<std::sync::atomic::AtomicU64>);
impl kernel::Clock for VirtualClock {
    fn monotonic_ms(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn unix_time_ms(&self) -> u64 {
        panic!("trace accessed wall time")
    }
    fn sleep(&self, ms: u64) -> futures::future::BoxFuture<'static, ()> {
        let time = self.0.clone();
        Box::pin(async move {
            time.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
        })
    }
}

async fn live(plan: &CompiledFlow, options: TraceOptions) -> (ExecutionTrace, Vec<K>) {
    let mut builder = ExecutionTraceBuilder::new(plan, options);
    let mut run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        support::FakeTransport::new([]),
        MultiSession {
            clock: Arc::new(VirtualClock::default()),
            random: Arc::new(NoRandom),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(builder.attach(&run), options.enabled);
    let mut seen = vec![];
    let mut recording = Recording::default();
    while let Some(item) = run.next().await {
        for update in builder.observe_updates(&item, Some(&run)) {
            recording.on_update(&update).unwrap();
        }
        match item.unwrap() {
            MultiEvent::Kernel(event) => seen.push(event),
            #[cfg(feature = "http")]
            MultiEvent::Http(_) => unreachable!(),
        }
    }
    let trace = builder.finish();
    assert!(assert_safe(&trace) <= trace.retained_bytes);
    assert!(trace.retained_bytes <= options.limits.effective_max_bytes());
    assert!(recording.bytes <= trace.update_bytes);
    assert!(trace.update_bytes <= options.limits.max_update_bytes);
    (trace, seen)
}

fn decisions<'a>(span: &'a TraceSpan, role: &'static str) -> impl Iterator<Item = &'a SpanEvent> {
    span.events.iter().filter(move |event| {
        event.name == "flow.decision" && event.attributes.contains(&Attribute::DecisionRole(role))
    })
}

#[tokio::test]
async fn live_evidence_distinguishes_skips_and_errors_and_respects_trace_limits() {
    let plan = nested(2);
    let (trace, events) = live(&plan, Default::default()).await;
    let (off, plain) = live(
        &plan,
        TraceOptions {
            enabled: false,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(events, plain);
    assert!(off.spans.is_empty());
    assert_eq!(trace.spans.len(), 22);
    for span in &trace.spans {
        assert_eq!((span.start_offset_ms, span.duration_ms), (Some(0), Some(0)));
        if span.skipped || span.attributes.contains(&Attribute::StepId(0)) {
            let when = decisions(span, "when").next().unwrap();
            assert_eq!(when.offset_ms, Some(0));
            assert!(when.attributes.contains(&Attribute::DecisionOperator("eq")));
            if span.skipped {
                assert!(when
                    .attributes
                    .contains(&Attribute::DecisionResult("false")));
            } else {
                assert!(when
                    .attributes
                    .contains(&Attribute::DecisionResult("error")));
                assert!(when
                    .attributes
                    .contains(&Attribute::ErrorCategory("evaluation")));
                assert_eq!(span.events.last().unwrap().name, "flow.failure");
            }
        }
    }
    let limits = TraceLimits {
        max_links_per_span: 0,
        max_events_per_span: 1,
        max_update_bytes: 1024,
        max_bytes: 10_000,
        ..Default::default()
    };
    let (bounded, same) = live(
        &plan,
        TraceOptions {
            limits,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(same, events);
    assert!(bounded
        .spans
        .iter()
        .all(|s| s.links.is_empty() && s.events.len() <= 1));
    assert!(bounded.summary.omitted.links > 0);
    assert!(bounded.summary.omitted.events > 0);
    assert!(bounded.summary.omitted.updates > 0);
    assert_eq!(bounded.summary.failure_count, 4);
}

#[tokio::test]
async fn repeat_decisions_and_carry_links_keep_the_body_identity_after_it_closes() {
    for (deadline, reason, duration) in [
        (15, LoopFinishReason::Timeout, 15),
        (50, LoopFinishReason::MaxIterations, 20),
    ] {
        let plan = compile(json!([{
            "id":"poll","kind":"repeat_until","max_iterations":3,"interval_ms":10,"timeout_ms":deadline,
            "carry":[{"name":"carrySYNTH","initial":{"literal":0},"from":{"step":"body","name":"failure_count"}}],
            "steps":[{"id":"body","kind":"iteration_outcome","when":{"eq":[{"input":"carrySYNTH"},{"literal":0}]}}],
            "fail_when":{"eq":[{"output":{"step":"body","name":"has_failure"}},{"literal":true}]},
            "until":{"eq":[{"output":{"step":"body","name":"failure_count"}},{"literal":1}]}
        }]));
        let (trace, _) = live(&plan, Default::default()).await;
        let root = &trace.spans[0];
        let poll = &trace.spans[1];
        assert_eq!(poll.loop_finish_reason, Some(reason));
        assert_eq!(root.duration_ms, Some(duration));
        assert_eq!(poll.duration_ms, Some(duration));
        let count = if duration == 15 { 2 } else { 3 };
        assert_eq!(decisions(poll, "carry_initial").count(), 1);
        assert_eq!(decisions(poll, "carry_update").count(), 2);
        let end = decisions(poll, "termination").next().unwrap();
        assert_eq!(end.offset_ms, Some(duration));
        assert!(end
            .attributes
            .contains(&Attribute::ErrorCategory(if duration == 15 {
                "timeout"
            } else {
                "max_iterations"
            })));
        for index in 0..count {
            let iteration = &trace.spans[2 + 2 * index];
            let body = &trace.spans[3 + 2 * index];
            assert_eq!(iteration.start_offset_ms, Some(index as u64 * 10));
            assert_eq!(iteration.duration_ms, Some(0));
            assert_eq!(body.start_offset_ms, iteration.start_offset_ms);
            assert_eq!(body.parent_span_id, Some(iteration.span_id));
            let producer = if index == 0 {
                poll
            } else {
                &trace.spans[1 + 2 * index]
            };
            assert!(body.links.iter().any(|l| l.span_id == producer.span_id
                && l.attributes.contains(&Attribute::BindingKind("carry"))));
            for role in ["fail_when", "until"] {
                let event = decisions(poll, role).nth(index).unwrap();
                assert!(event
                    .attributes
                    .contains(&Attribute::DecisionResult("false")));
                assert!(event.attributes.contains(&Attribute::Iteration(index)));
                assert_eq!(event.offset_ms, body.start_offset_ms);
                assert!(poll.links.iter().any(|l| l.span_id == body.span_id
                    && l.attributes.contains(&Attribute::BindingTarget(role))));
            }
        }
        let waits: Vec<_> = poll
            .events
            .iter()
            .filter(|e| e.name == "flow.loop.wait")
            .collect();
        assert_eq!(waits.len(), 2);
        assert_eq!(waits[1].offset_ms, Some(10));
        assert!(waits[1].attributes.contains(&Attribute::IntervalMs(10)));
        assert!(waits[1]
            .attributes
            .contains(&Attribute::WaitMs(duration - 10)));
    }
}

#[tokio::test]
async fn collection_links_survive_missing_exports_and_actual_reads_are_deduplicated() {
    let body = json!({"output":{"step":"produceSYNTH","name":"failure_count"}});
    let doc = json!({"schema_version":2,"flow":{"name":"SYNTH",
        "inputs":[{"name":"rowsSYNTH","default":[0,1,2]}],
        "steps":[{"id":"group","kind":"for_each","max_iterations":3,"as":"itemSYNTH","index_as":"ix","on_error":"continue",
            "items":{"input":"rowsSYNTH"},"steps":[
                {"id":"produceSYNTH","kind":"iteration_outcome","when":{"or":[
                    {"eq":[{"input":"ix"},{"literal":0}]},
                    {"and":[{"eq":[{"input":"itemSYNTH"},{"literal":2}]},{"eq":[{"merge":[{"literal":1}]},{"literal":{}}]}]}
                ]}},
                {"id":"consume","kind":"iteration_outcome","when":{"eq":[
                    {"coalesce":[body,{"literal":0},{"input":"$randomInt"}]},
                    {"coalesce":[body,{"literal":0}]}
                ]}}
            ],"exports":[{"name":"valuesSYNTH","collect":{"step":"produceSYNTH","name":"failure_count"}}]}],
        "outputs":[{"name":"result","value":{"get":{"value":{"output":{"step":"group","name":"valuesSYNTH"}},"path":[0],"default":{"input":"$randomInt"}}}}]
    }});
    let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
    let (trace, _) = live(&plan, Default::default()).await;
    let root = &trace.spans[0];
    let group = &trace.spans[1];
    assert_eq!(root.links[0].span_id, group.span_id);
    assert!(root.links[0]
        .attributes
        .contains(&Attribute::BindingKind("collection")));
    assert!(decisions(root, "flow_output")
        .any(|e| e.attributes.contains(&Attribute::DecisionResult("found"))));
    assert!(group
        .events
        .iter()
        .any(|e| e.name == "flow.read" && e.attributes.contains(&Attribute::BindingKind("input"))));
    assert_eq!(group.links.len(), 3);
    for (index, [iteration, producer, consumer]) in
        trace.spans[2..].as_chunks::<3>().0.iter().enumerate()
    {
        assert_eq!(group.links[index].span_id, producer.span_id);
        assert!(group.links[index]
            .attributes
            .contains(&Attribute::BindingAvailable(index == 0)));
        assert!(producer
            .links
            .iter()
            .all(|l| l.span_id == iteration.span_id));
        assert_eq!(
            producer
                .links
                .iter()
                .any(|l| l.attributes.contains(&Attribute::BindingKind("item"))),
            index != 0
        );
        assert_eq!(
            consumer
                .links
                .iter()
                .filter(|l| l.span_id == producer.span_id)
                .count(),
            1
        );
        assert_eq!(consumer.parent_span_id, Some(iteration.span_id));
        let collected = decisions(group, "collect").nth(index).unwrap();
        assert!(collected
            .attributes
            .contains(&Attribute::DecisionResult(if index == 0 {
                "collected"
            } else {
                "missing"
            })));
        assert!(decisions(consumer, "when").any(|e| e
            .attributes
            .contains(&Attribute::Candidate(usize::from(index != 0)))));
    }
    let limits = TraceLimits {
        max_links_per_span: 1,
        ..Default::default()
    };
    let (bounded, _) = live(
        &plan,
        TraceOptions {
            limits,
            ..Default::default()
        },
    )
    .await;
    assert!(bounded.spans.iter().all(|s| s.links.len() <= 1));
    assert!(bounded.summary.omitted.links >= 2);
}

#[tokio::test]
async fn protected_condition_hides_fallback_branch_and_value_even_from_updates() {
    let doc = json!({"schema_version":2,"flow":{"name":"privateSYNTH",
        "inputs":[{"name":"keySYNTH","sensitive":true,"default":{"dataSYNTH":"valueSYNTH"}}],
        "steps":[{"id":"privateSYNTH","kind":"iteration_outcome","when":{"eq":[
            {"get":{"value":{"input":"keySYNTH"},"path":["dataSYNTH"],"default":{"input":"$randomInt"}}},
            {"literal":"valueSYNTH"}
        ]}}]
    }});
    let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
    let (trace, _) = live(&plan, Default::default()).await;
    let span = &trace.spans[1];
    let choices: Vec<_> = decisions(span, "when").collect();
    assert_eq!(choices.len(), 1);
    assert!(choices[0]
        .attributes
        .contains(&Attribute::DecisionResult("redacted")));
    assert!(span.links.is_empty());
}

#[tokio::test]
async fn protected_collection_and_carry_keep_links_without_availability() {
    for (role, step) in [
        (
            "collect",
            json!({"id":"group","kind":"for_each","max_iterations":1,"as":"item",
            "items":{"literal":[1]},
            "exports":[{"name":"values","collect":{"step":"source","name":"failure_count"}}]}),
        ),
        (
            "carry_update",
            json!({"id":"poll","kind":"repeat_until","max_iterations":2,
            "interval_ms":1,"timeout_ms":10,"until":{"eq":[{"literal":true},{"literal":false}]},
            "carry":[{"name":"previous","initial":{"literal":0},"from":{"step":"source","name":"failure_count"}}]}),
        ),
    ] {
        let mut step = step;
        step["steps"] = json!([{"id":"source","kind":"iteration_outcome",
            "when":{"eq":[{"input":"flag"},{"literal":true}]}}]);
        let doc = json!({"schema_version":2,"flow":{"name":"SYNTH",
            "inputs":[{"name":"flag","sensitive":true,"default":false}],"steps":[step]}});
        let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
        let (trace, _) = live(&plan, Default::default()).await;
        let span = &trace.spans[1];
        let link = span
            .links
            .iter()
            .find(|l| l.attributes.contains(&Attribute::BindingTarget(role)))
            .unwrap();
        assert_eq!(link.span_id, trace.spans[3].span_id);
        assert!(!link
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::BindingAvailable(_))));
        let event = decisions(span, role).next().unwrap();
        assert!(event
            .attributes
            .contains(&Attribute::DecisionResult("redacted")));
        assert!(!event
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::ErrorCategory(_))));
    }
}

#[tokio::test]
async fn initial_carry_reads_in_repeat_predicates_are_local_events() {
    let plan = compile(json!([{
        "id":"poll","kind":"repeat_until","max_iterations":2,"interval_ms":1,"timeout_ms":10,
        "carry":[{"name":"counter","initial":{"literal":0},"from":{"step":"body","name":"failure_count"}}],
        "steps":[{"id":"body","kind":"iteration_outcome"}],
        "fail_when":{"eq":[{"input":"counter"},{"literal":1}]},
        "until":{"eq":[{"input":"counter"},{"literal":0}]}
    }]));
    let (trace, _) = live(&plan, Default::default()).await;
    let poll = &trace.spans[1];
    assert_eq!(trace.summary.omitted.links, 0);
    assert!(poll.links.is_empty());
    for role in ["fail_when", "until"] {
        let event = poll
            .events
            .iter()
            .find(|e| {
                e.name == "flow.read" && e.attributes.contains(&Attribute::BindingTarget(role))
            })
            .unwrap();
        assert_eq!(event.offset_ms, Some(0));
        assert!(event.attributes.contains(&Attribute::BindingKind("carry")));
        assert!(event.attributes.contains(&Attribute::BindingOutput(0)));
        assert!(event
            .attributes
            .contains(&Attribute::BindingAvailable(true)));
        assert!(event.attributes.contains(&Attribute::Iteration(0)));
    }
}

#[tokio::test]
async fn buffered_starts_wait_for_their_own_lifecycle_events() {
    let plan = compile(json!([
        {"id":"first","kind":"iteration_outcome","when":{"eq":[{"literal":false},{"literal":true}]}},
        {"id":"second","kind":"iteration_outcome","when":{"eq":[{"literal":true},{"literal":true}]}}
    ]));
    let clock = Arc::new(VirtualClock::default());
    let mut run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        support::FakeTransport::new([]),
        MultiSession {
            clock: clock.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let mut items = Vec::new();
    while let Some(item) = run.next().await {
        clock.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        items.push(item);
    }
    for item in &items {
        builder.observe(item, None);
    }
    let trace = builder.finish();
    let [_, first, second] = trace.spans.as_slice() else {
        panic!("{trace:?}")
    };
    assert!(first.start_offset_ms.unwrap() < second.start_offset_ms.unwrap());
    for (span, expected) in [(first, "false"), (second, "true")] {
        assert!(span.duration_ms.is_some());
        let mut events = decisions(span, "when");
        assert!(events
            .next()
            .unwrap()
            .attributes
            .contains(&Attribute::DecisionResult(expected)));
        assert!(events.next().is_none());
    }
}

#[tokio::test]
async fn untracked_producer_is_redacted_and_counted() {
    let long_id = "a".repeat(257);
    let plan = compile(json!([
        {"id":long_id,"kind":"iteration_outcome"},
        {"id":"consumer","kind":"iteration_outcome","when":{"eq":[
            {"output":{"step":long_id,"name":"has_failure"}},{"literal":false}]}}
    ]));
    let (trace, _) = live(&plan, Default::default()).await;
    assert_eq!(trace.summary.omitted.observations, 1);
    let consumer = &trace.spans[2];
    assert!(consumer.links.is_empty());
    assert!(decisions(consumer, "when")
        .next()
        .unwrap()
        .attributes
        .contains(&Attribute::DecisionResult("redacted")));
}

#[tokio::test]
async fn cancellation_publishes_child_timings_before_terminal_within_budget() {
    let plan = compile(json!([{"id":"group","kind":"for_each","max_iterations":1,
        "items":{"literal":[1]},"as":"item","steps":[{"id":"body","kind":"iteration_outcome"}]}]));
    for limited in [false, true] {
        let mut options = TraceOptions::default();
        if limited {
            options.limits.max_update_bytes = TraceLimits::MIN_BYTES;
        }
        let clock = Arc::new(VirtualClock::default());
        let mut run = multi::execute_document(
            plan.clone(),
            #[cfg(feature = "http")]
            support::FakeTransport::new([]),
            MultiSession {
                clock: clock.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut builder = ExecutionTraceBuilder::new(&plan, options);
        assert!(builder.attach(&run));
        let mut sink = Recording::default();
        while let Some(item) = run.next().await {
            for update in builder.observe_updates(&item, Some(&run)) {
                sink.on_update(&update).unwrap();
            }
            if matches!(item, Ok(MultiEvent::Kernel(K::StepStarted {step_id})) if step_id == "body")
            {
                clock.0.store(17, std::sync::atomic::Ordering::SeqCst);
                run.cancellation_token().cancel();
            }
        }
        let trace = builder.finish();
        assert_eq!(sink.outcome, Some(RunOutcome::Cancelled));
        assert_eq!(trace.spans.len(), 4);
        assert!(trace.spans.iter().all(|s| s.duration_ms == Some(17)));
        if limited {
            assert!(sink.timed.is_empty());
            assert_eq!(trace.update_bytes, TraceLimits::MIN_BYTES);
            // Five lifecycle updates plus the three child timer snapshots.
            assert_eq!(trace.summary.omitted.updates, 5 + 3);
        } else {
            let expected: Vec<_> = trace
                .spans
                .iter()
                .rev()
                .map(|s| {
                    (
                        s.span_id,
                        17,
                        s.parent_span_id.is_none().then_some(RunOutcome::Cancelled),
                    )
                })
                .collect();
            assert_eq!(sink.timed, expected);
            assert_eq!(trace.summary.omitted.updates, 0);
        }
    }
}
