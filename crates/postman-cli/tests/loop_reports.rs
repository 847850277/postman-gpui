use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use postman_cli::{run_flow, run_flow_with_progress, LoopProgress};
use postman_flow::kernel::{Clock, LoopFinishReason, RunOutcome};
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};

const POLL: &str = include_str!("fixtures/poll.http.yml");
const NESTED: &str = include_str!("fixtures/nested.http.yml");

struct FakeTransport {
    responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
    trace: Arc<Mutex<Vec<String>>>,
}

impl FakeTransport {
    fn new(responses: impl IntoIterator<Item = Result<HttpResponse, HttpError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().collect()),
            trace: Arc::default(),
        }
    }
}

impl HttpTransport for FakeTransport {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        self.trace.lock().unwrap().push("HTTP request".into());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected HTTP request")
    }
}

fn response(value: Value) -> Result<HttpResponse, HttpError> {
    let mut response = HttpResponse::new(200, vec![], value.to_string());
    response.elapsed_ms = 7;
    Ok(response)
}

#[tokio::test]
async fn final_output_credentials_mask_siblings_and_report_labels_but_not_null_aliases() {
    let source = r#"
schema_version: 2
flow:
  name: reports
  steps: [{id: state_CANARY, kind: iteration_outcome}]
  outputs:
    - {name: other, value: CANARY}
    - {name: data, value: {literal: {authorization: "Bearer CANARY", password: null}}}
    - {name: nullable, value: {literal: null}}
"#;
    let report = run_flow(
        FakeTransport::new([]),
        Path::new("offline.flow.yml"),
        source,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(report.success);
    assert_eq!(report.outputs["other"], "[REDACTED]");
    assert!(report.outputs["nullable"].is_null());
    assert_eq!(report.steps[0].step_id, "[REDACTED]");
    assert!(!serde_json::to_string(&report).unwrap().contains("CANARY"));
}

#[tokio::test]
async fn sensitive_input_masks_loop_labels_before_the_first_callback() {
    let source = POLL.replace(
        "  inputs:",
        "  inputs:\n    - {name: token, default: wait-task}",
    );
    let mut progress = Vec::new();
    let report = run_flow_with_progress(
        FakeTransport::new([
            response(json!({"state":"pending"})),
            response(json!({"state":"done"})),
        ]),
        Path::new("poll.http.yml"),
        &source,
        &BTreeMap::new(),
        RequestOptions::default(),
        |event| {
            assert!(!format!("{event:?}").contains("wait-task"));
            progress.push(event.to_string());
        },
    )
    .await
    .unwrap();
    assert!(report.success);
    assert_eq!(progress.len(), 4);
    assert!(progress
        .iter()
        .all(|line| line.contains("[REDACTED]") && !line.contains("wait-task")));
    assert_eq!(report.loops[0].step_id, "[REDACTED]");
}

#[tokio::test]
async fn reports_poll_iterations_timing_waits_and_live_progress() {
    let transport = FakeTransport::new([
        response(json!({"state":"pending"})),
        response(json!({"state":"pending"})),
        response(json!({"state":"done"})),
    ]);
    let trace = transport.trace.clone();
    let report = run_flow_with_progress(
        transport,
        Path::new("poll.http.yml"),
        POLL,
        &BTreeMap::new(),
        RequestOptions::default(),
        |event| {
            if let LoopProgress::IterationStarted { report, iteration } = &event {
                if *iteration > 1 {
                    assert!(report.iterations[*iteration - 2].wait_elapsed_ms.is_some());
                }
            }
            trace.lock().unwrap().push(event.to_string());
        },
    )
    .await
    .unwrap();
    assert!(report.success);
    assert_eq!(report.requests.len(), 3);
    assert_eq!(report.loops.len(), 1);
    let summary = &report.loops[0];
    assert_eq!(summary.reason, Some(LoopFinishReason::ConditionMet));
    assert_eq!(summary.total_executed, 3);
    assert_eq!(summary.iterations.len(), 3);
    assert!(summary.iterations.iter().all(|iteration| iteration.success));
    assert_eq!(summary.iterations[0].wait_interval_ms, Some(5));
    assert!(summary.iterations[0].wait_elapsed_ms.is_some());
    assert_eq!(summary.iterations[2].wait_interval_ms, None);
    assert!(
        summary.elapsed_ms
            >= summary
                .iterations
                .iter()
                .filter_map(|i| i.wait_elapsed_ms)
                .sum::<u128>()
    );
    for (index, request) in report.requests.iter().enumerate() {
        assert_eq!(request.status, Some(200));
        assert_eq!(request.elapsed_ms, Some(7));
        assert_eq!(request.captures, ["state"]);
        assert_eq!(request.assertions.len(), 1);
        assert_eq!(request.loop_path[0].iteration, index + 1);
        assert_eq!(request.loop_path[0].step_id, "wait-task");
    }
    let trace = trace.lock().unwrap();
    assert!(trace[0].starts_with("LOOP wait-task [1/3]"));
    assert_eq!(trace[1], "HTTP request");
    assert!(trace[2].starts_with("WAIT wait-task [1/3]"));
    assert!(trace[3].starts_with("LOOP wait-task [2/3]"));
    assert!(trace
        .last()
        .unwrap()
        .starts_with("PASS LOOP wait-task [3/3] — condition_met"));
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["loops"][0]["kind"], "repeat_until");
    assert_eq!(json["loops"][0]["reason"], "condition_met");
}

#[tokio::test]
async fn preserves_loop_failure_reasons_even_when_http_requests_succeed() {
    let cases = [
        (
            LoopFinishReason::MaxIterations,
            "max_iterations",
            vec![
                response(json!({"state":"pending"})),
                response(json!({"state":"pending"})),
                response(json!({"state":"pending"})),
            ],
        ),
        (
            LoopFinishReason::FailureCondition,
            "failure_condition",
            vec![response(json!({"state":"failed"}))],
        ),
        (
            LoopFinishReason::Cancelled,
            "cancelled",
            vec![Err(HttpError::Cancelled)],
        ),
        (
            LoopFinishReason::StepFailed,
            "step_failed",
            vec![Ok(HttpResponse::new(500, vec![], "{}".into()))],
        ),
    ];
    for (reason, reason_name, responses) in cases {
        let expected_requests = responses.len();
        let report = run_flow(
            FakeTransport::new(responses),
            Path::new("poll.http.yml"),
            POLL,
            &BTreeMap::new(),
            RequestOptions::default(),
        )
        .await
        .unwrap();
        assert!(!report.success);
        assert_eq!(report.requests.len(), expected_requests);
        assert_eq!(report.loops[0].reason, Some(reason));
        assert_eq!(report.loops[0].total_executed, expected_requests);
        assert!(report.loops[0].error.is_some());
        assert!(report.loops[0].summary().contains(reason_name));
        if matches!(
            reason,
            LoopFinishReason::MaxIterations | LoopFinishReason::FailureCondition
        ) {
            assert!(report
                .requests
                .iter()
                .all(|request| request.success && request.status == Some(200)));
        }
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["loops"][0]["reason"], reason_name);
    }
}

#[tokio::test]
async fn records_timeout_and_wait_cut_short_by_deadline() {
    let source = POLL
        .replace("interval_ms: 5", "interval_ms: 1000")
        .replace("timeout_ms: 5000", "timeout_ms: 100");
    let report = run_flow(
        FakeTransport::new([response(json!({"state":"pending"}))]),
        Path::new("timeout.http.yml"),
        &source,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(!report.success);
    assert_eq!(report.loops[0].reason, Some(LoopFinishReason::Timeout));
    assert_eq!(report.loops[0].total_executed, 1);
    assert!(report.requests[0].success);
    let iteration = &report.loops[0].iterations[0];
    assert_eq!(iteration.wait_interval_ms, Some(1000));
    assert!(iteration.wait_elapsed_ms.is_some());
    assert!(report.loops[0].elapsed_ms >= iteration.wait_elapsed_ms.unwrap());
}

#[tokio::test]
async fn nested_invocations_keep_distinct_paths_and_skipped_loops_are_not_requests() {
    let report = run_flow(
        FakeTransport::new([
            response(json!({"state":"pending"})),
            response(json!({"state":"done"})),
            response(json!({"state":"done"})),
        ]),
        Path::new("nested.http.yml"),
        NESTED,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(report.success);
    assert_eq!(report.requests.len(), 3);
    assert_eq!(report.loops.len(), 4);
    assert_eq!(report.loops[0].reason, Some(LoopFinishReason::Completed));
    assert_eq!(report.loops[0].iterations.len(), 3);
    assert_eq!(report.loops[1].loop_path[0].iteration, 1);
    assert_eq!(report.loops[1].total_executed, 2);
    assert!(report.loops[2].skipped);
    assert_eq!(report.loops[2].reason, None);
    assert_eq!(report.loops[2].loop_path[0].iteration, 2);
    assert_eq!(report.loops[3].loop_path[0].iteration, 3);
    assert_eq!(report.loops[3].total_executed, 1);
    assert_eq!(
        report.requests[1].display_name(),
        "outer[1/3] > inner[2/3] > query"
    );
    assert_eq!(
        report.requests[2].display_name(),
        "outer[3/3] > inner[1/3] > query"
    );
    assert!(report
        .requests
        .iter()
        .all(|request| request.captures == ["state"]));
}

#[tokio::test]
async fn nested_cancellation_retains_inner_and_outer_failure_summaries() {
    let report = run_flow(
        FakeTransport::new([Err(HttpError::Cancelled)]),
        Path::new("nested.http.yml"),
        NESTED,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(!report.success);
    assert_eq!(report.requests.len(), 1);
    assert_eq!(report.loops.len(), 2);
    for loop_report in &report.loops {
        assert_eq!(loop_report.reason, Some(LoopFinishReason::Cancelled));
        assert!(!loop_report.success);
        assert_eq!(loop_report.total_executed, 1);
    }
}

#[tokio::test]
async fn collected_exports_belong_to_loop_and_sensitive_values_stay_redacted() {
    let source = r#"
schema_version: 2
flow:
  name: loop captures
  steps:
    - id: batch
      kind: for_each
      items: { literal: [1, 2] }
      as: item
      max_iterations: 2
      steps:
        - id: fetch
          kind: http
          method: GET
          url: 'https://example.test'
          exports: [{ name: token, path: $.token, sensitive: true }]
      exports:
        - name: tokens
          collect: { step: fetch, name: token }
  outputs:
    - name: tokens
      value: { output: { step: batch, name: tokens } }
"#;
    let mut progress = Vec::new();
    let report = run_flow_with_progress(
        FakeTransport::new([
            response(json!({"token":"fake-secret-1"})),
            response(json!({"token":"fake-secret-2"})),
        ]),
        Path::new("captures.http.yml"),
        source,
        &BTreeMap::new(),
        RequestOptions::default(),
        |event| progress.push(event.to_string()),
    )
    .await
    .unwrap();
    assert_eq!(report.loops[0].captures, ["tokens"]);
    assert_eq!(report.requests[0].captures, ["token"]);
    assert_eq!(report.outputs["tokens"], "[REDACTED]");
    assert_eq!(report.redacted_outputs, ["tokens"]);
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("fake-secret"));
    assert!(!progress.join("\n").contains("fake-secret"));
}

#[tokio::test]
async fn early_loop_errors_and_empty_loops_have_reports_without_fake_requests() {
    let source = r#"
schema_version: 2
flow:
  name: early loop outcomes
  steps:
    - id: batch
      kind: for_each
      items: { literal: [] }
      as: item
      max_iterations: 2
      steps:
        - id: fetch
          kind: http
          method: GET
          url: 'https://example.test'
"#;
    for (source, expected) in [
        (source.to_owned(), LoopFinishReason::Completed),
        (
            source.replace("literal: []", "literal: 42"),
            LoopFinishReason::StepFailed,
        ),
        (
            source.replace(
                "kind: for_each",
                "kind: for_each\n      when: { gt: [{ literal: {} }, { literal: 0 }] }",
            ),
            LoopFinishReason::StepFailed,
        ),
    ] {
        let mut finished = 0;
        let report = run_flow_with_progress(
            FakeTransport::new([]),
            Path::new("early.http.yml"),
            &source,
            &BTreeMap::new(),
            RequestOptions::default(),
            |event| {
                if matches!(event, LoopProgress::Finished(_)) {
                    finished += 1;
                }
            },
        )
        .await
        .unwrap();
        assert!(report.requests.is_empty());
        assert_eq!(report.loops.len(), 1);
        assert_eq!(report.loops[0].reason, Some(expected));
        assert_eq!(report.loops[0].total_executed, 0);
        assert_eq!(finished, 1);
    }
}

#[tokio::test]
async fn flat_reports_keep_existing_json_shape() {
    let source = r#"
schema_version: 2
flow:
  name: flat
  steps:
    - id: fetch
      kind: http
      method: GET
      url: 'https://example.test'
"#;
    let report = run_flow(
        FakeTransport::new([response(json!({}))]),
        Path::new("flat.http.yml"),
        source,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(report.success);
    let json = serde_json::to_value(&report).unwrap();
    assert!(json.get("loops").is_none());
    assert!(json["requests"][0].get("loop_path").is_none());
    assert_eq!(report.requests[0].display_name(), "fetch");
}

#[tokio::test]
async fn detailed_gui_fixture_preserves_cli_schema_outcomes_and_scoped_iterations() {
    // Shared with the native results projection: same four failures, skipped middle loop,
    // successful continue-policy parents and final collected outputs.
    let source = include_str!("../../postman-flow/tests/fixtures/inspection-nested.http.yml");
    let plan = postman_cli::compile_flow(source, &Default::default()).unwrap();
    let (report, trace) = postman_cli::run_compiled_flow_with_trace(
        FakeTransport::new((0..4).map(|_| Ok(HttpResponse::new(503, vec![], "{}".into())))),
        plan,
        &BTreeMap::new(),
        Default::default(),
        |_| {},
    )
    .await
    .unwrap();
    assert!(!report.success);
    assert_eq!(report.outcome, Some(RunOutcome::CompletedWithErrors));
    assert_eq!(trace.summary.outcome, report.outcome);
    assert_eq!(trace.summary.failure_count, 4);
    assert_eq!(report.failures.len(), 4);
    for (failure, [outer, inner]) in report.failures.iter().zip([[0, 0], [0, 1], [2, 0], [2, 1]]) {
        assert_eq!(failure.code, "HttpCheck");
        assert_eq!(failure.failed_step, "fetch");
        assert_eq!(failure.iteration[0].index, outer);
        assert_eq!(failure.iteration[1].index, inner);
    }
    assert_eq!(report.outputs["batches"], json!([[], []]));
    use postman_cli::StepStatus::{Failed, Skipped, Succeeded};
    assert_eq!(
        report
            .steps
            .iter()
            .map(|s| (s.step_id.as_str(), s.status))
            .collect::<Vec<_>>(),
        [
            ("fetch", Failed),
            ("fetch", Failed),
            ("inner", Succeeded),
            ("inner", Skipped),
            ("fetch", Failed),
            ("fetch", Failed),
            ("inner", Succeeded),
            ("outer", Succeeded)
        ]
    );
    assert!(report.loops[2].skipped);
    assert_eq!(report.loops[2].loop_path[0].iteration, 2);
    let requests: Vec<_> = report.requests.iter().filter(|r| !r.skipped).collect();
    assert_eq!(requests.len(), 4);
    assert!(requests
        .iter()
        .all(|r| !r.success && r.status == Some(503) && !r.assertions[0].success));
    assert_eq!(requests[0].loop_path[0].iteration, 1);
    assert_eq!(requests[2].loop_path[0].iteration, 3);
    assert_eq!(requests[0].loop_path[1].iteration, 1);
    assert_eq!(requests[1].loop_path[1].iteration, 2);
    assert!(report
        .loops
        .iter()
        .filter(|l| !l.skipped)
        .all(|l| l.reason == Some(LoopFinishReason::Completed)));
    let encoded = serde_json::to_value(&report).unwrap();
    assert!(encoded["requests"][0].get("inspection").is_none());
    assert!(encoded["requests"][0].get("values").is_none());
}

#[tokio::test]
async fn plain_http_uses_the_trace_without_exporting_a_late_credential() {
    let file = postman_cli::parse_http_file(
        r#"
# @name fetch_CANARY
# @capture z = jsonpath "$.id"
# @capture a = jsonpath "$.value"
GET https://example.test/login

###
GET https://example.test/account
Authorization: Bearer {{z}}
"#,
    )
    .unwrap();
    let (plan, inputs) = postman_cli::prepare_http_file(&file, &BTreeMap::new()).unwrap();
    let (report, trace) = postman_cli::run_flow_plan_with_trace(
        FakeTransport::new([
            response(json!({"id":"CANARY","value":42})),
            response(json!({})),
        ]),
        plan,
        inputs,
        Default::default(),
        None,
    )
    .await
    .unwrap();
    assert!(report.success);
    assert_eq!(report.outcome, None);
    assert_eq!(report.requests[0].captures, ["z", "a"]);
    assert_eq!(report.outputs["z"], "[REDACTED]");
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
    assert_eq!(trace.spans.len(), 3);
    assert!(trace.spans[1].duration_ms.is_some());
    assert!(!serde_json::to_string(&(report, trace))
        .unwrap()
        .contains("CANARY"));
}

#[tokio::test]
async fn trace_omissions_do_not_truncate_reports_or_progress() {
    let source = json!({"schema_version":2, "flow":{"name":"large", "steps":[{
        "id":"loop","kind":"for_each","as":"item","max_iterations":1100,
        "items":{"literal":vec![1;1100]},
        "steps":[{"id":"state","kind":"iteration_outcome"}]
    }]}})
    .to_string();
    let plan = postman_cli::compile_flow(&source, &Default::default()).unwrap();
    let mut started = 0;
    let (report, trace) = postman_cli::run_compiled_flow_with_trace(
        FakeTransport::new([]),
        plan,
        &BTreeMap::new(),
        Default::default(),
        |event| {
            if let LoopProgress::IterationStarted { iteration, .. } = event {
                started += 1;
                assert_eq!(started, iteration);
            }
        },
    )
    .await
    .unwrap();
    assert!(trace.summary.omitted.spans > 0);
    assert!(trace.retained_bytes <= postman_flow::multi::TraceLimits::default().max_bytes);
    assert_eq!(started, 1100);
    assert!(report.success);
    assert_eq!(report.loops[0].iterations.len(), started);
    assert_eq!(report.steps.len(), started + 1);
    assert_eq!(report.steps[1099].loop_path[0].iteration, 1100);
    assert_eq!(report.loops[0].reason, Some(LoopFinishReason::Completed));
}

#[tokio::test]
async fn propagated_inner_failure_does_not_reuse_an_earlier_invocations_error() {
    let source = json!({"schema_version":2,"flow":{"name":"replay","steps":[{
        "id":"outer","kind":"for_each","items":{"literal":[42,[1]]},"as":"batch",
        "max_iterations":2,"on_error":"continue","steps":[{
            "id":"inner","kind":"for_each","items":{"input":"batch"},"as":"entry",
            "max_iterations":2,"steps":[{"id":"bad","kind":"iteration_outcome",
                "when":{"gt":[{"literal":{}},{"literal":1}]}}]
        }]
    }]}})
    .to_string();
    let report = run_flow(
        FakeTransport::new([]),
        Path::new("offline.flow.yml"),
        &source,
        &BTreeMap::new(),
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(report.outcome, Some(RunOutcome::CompletedWithErrors));
    assert_eq!(report.failures.len(), 2);
    assert_eq!(report.failures[0].code, "InvalidItems");
    assert_eq!(report.failures[1].code, "ConditionFailed");
    let inner = &report.loops[1..];
    assert_eq!(inner.len(), 2);
    assert_eq!(
        inner[0].error.as_deref(),
        Some(report.failures[0].message.as_str())
    );
    assert_eq!(inner[1].error.as_deref(), Some("step failed"));
    assert_eq!(
        inner[1].iterations[0].error.as_deref(),
        Some(report.failures[1].message.as_str())
    );
}

#[tokio::test]
async fn progress_reclassifies_an_earlier_error_when_a_later_request_registers_a_credential() {
    let source = r#"
schema_version: 2
flow:
  name: Progress
  steps:
    - id: outer
      kind: for_each
      items: {literal: [1, 2, 3]}
      as: item
      max_iterations: 3
      on_error: continue
      steps:
        - id: fail
          kind: http
          when: {eq: [{input: item}, {literal: 1}]}
          method: GET
          url: 'https://example.test'
          checks: [{kind: status, equals: 200}]
        - id: authenticate
          kind: http
          when: {eq: [{input: item}, {literal: 2}]}
          method: GET
          url: 'https://example.test'
          headers: [{name: Authorization, value: 'Bearer response'}]
"#;
    // User info is stripped from the URL before the inspection is produced.
    let userinfo = source.replace(
        "url: 'https://example.test'\n          headers: [{name: Authorization, value: 'Bearer response'}]",
        "url: 'https://user:response@example.test'",
    );
    for source in [source, &userinfo] {
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(503, vec![], "{}".into())),
            response(json!({})),
        ]);
        let mut errors = Vec::new();
        let report = run_flow_with_progress(
            transport,
            Path::new("progress.flow.yml"),
            source,
            &BTreeMap::new(),
            RequestOptions::default(),
            |event| {
                if let LoopProgress::IterationStarted {
                    report,
                    iteration: 2 | 3,
                } = event
                {
                    errors.push(report.iterations[0].error.clone().unwrap());
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(errors, ["HTTP response check failed", "[REDACTED]"]);
        assert_eq!(
            report.loops[0].iterations[0].error.as_deref(),
            Some("[REDACTED]")
        );
    }
}

#[derive(Default)]
struct Virtual(Arc<AtomicU64>);
impl Clock for Virtual {
    fn monotonic_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn unix_time_ms(&self) -> u64 {
        0
    }
    fn sleep(&self, ms: u64) -> futures::future::BoxFuture<'static, ()> {
        let time = self.0.clone();
        Box::pin(async move {
            time.fetch_add(ms + 4, Ordering::SeqCst);
        })
    }
}

#[tokio::test]
async fn omitted_iteration_spans_keep_the_engine_duration() {
    let source = json!({"schema_version":2,"flow":{"name":"long loop","steps":[
        {"id":"many","kind":"for_each","items":{"literal":vec![1;1100]},"as":"i",
         "max_iterations":1100,"steps":[{"id":"state","kind":"iteration_outcome"}]}
    ]}});
    let plan = postman_cli::compile_flow(&source.to_string(), &Default::default()).unwrap();
    let clock = Arc::new(Virtual::default());
    let (report, trace) = postman_cli::run_compiled_flow_with_trace(
        FakeTransport::new([]),
        plan,
        &BTreeMap::new(),
        postman_flow::multi::MultiSession {
            clock: clock.clone(),
            ..Default::default()
        },
        |event| {
            if let LoopProgress::IterationStarted { iteration, .. } = event {
                // Advance the engine clock inside the iteration, before its child starts.
                clock.0.fetch_add(iteration as u64, Ordering::SeqCst);
            }
        },
    )
    .await
    .unwrap();
    assert!(trace.summary.omitted.spans > 0);
    let iterations = &report.loops[0].iterations;
    assert_eq!(iterations.len(), 1100);
    assert_eq!(iterations[0].elapsed_ms, 1);
    assert_eq!(iterations[1099].elapsed_ms, 1100);
}

#[tokio::test]
async fn exhausted_live_updates_still_report_the_exact_engine_wait() {
    let source = json!({"schema_version":2,"flow":{"name":"wait","steps":[
        {"id":"many","kind":"for_each","items":{"literal":vec![1;900]},"as":"i",
         "max_iterations":900,"steps":[{"id":"state","kind":"iteration_outcome"}]},
        {"id":"poll","kind":"repeat_until","max_iterations":2,"interval_ms":13,"timeout_ms":5000,
         "until":{"eq":[{"literal":1},{"literal":2}]},"steps":[{"id":"again","kind":"iteration_outcome"}]}
    ]}});
    let plan = postman_cli::compile_flow(&source.to_string(), &Default::default()).unwrap();
    let mut live = None;
    let (report, trace) = postman_cli::run_compiled_flow_with_trace(
        FakeTransport::new([]),
        plan,
        &BTreeMap::new(),
        postman_flow::multi::MultiSession {
            clock: Arc::new(Virtual::default()),
            ..Default::default()
        },
        |event| {
            if let LoopProgress::IterationStarted {
                report,
                iteration: 2,
            } = event
            {
                if report.step_id == "poll" {
                    live = report.iterations[0].wait_elapsed_ms;
                }
            }
        },
    )
    .await
    .unwrap();
    assert!(trace.summary.omitted.updates > 0);
    assert_eq!(live, Some(17));
    assert_eq!(report.loops[1].iterations[0].wait_elapsed_ms, live);
}

#[tokio::test]
async fn numeric_credentials_protect_report_and_trace_before_and_after_an_exchange() {
    for late in [false, true] {
        let source = json!({"schema_version":2,"flow":{"name":"numbers","steps":[
            {"id":"first","kind":"http","method":"GET","url":"https://example.test"},
            {"id":"second","kind":"http","method":"GET","url":"https://example.test"}
        ]}});
        let target = Ok(HttpResponse::new(503, vec![], "{}".into()).with_elapsed_ms(314159));
        let secrets = response(json!({"password":"503","token":"314159"}));
        let replies = if late {
            [target, secrets]
        } else {
            [secrets, target]
        };
        let (report, trace) = postman_cli::run_compiled_flow_with_trace(
            FakeTransport::new(replies),
            postman_cli::compile_flow(&source.to_string(), &Default::default()).unwrap(),
            &BTreeMap::new(),
            Default::default(),
            |_| {},
        )
        .await
        .unwrap();
        let index = usize::from(!late);
        assert_eq!(report.requests[index].status, None);
        assert_eq!(report.requests[index].elapsed_ms, None);
        let attrs = &trace.spans[index + 1].attributes;
        assert!(!attrs.iter().any(|a| matches!(
            a,
            postman_flow::multi::trace::Attribute::HttpStatus(_)
                | postman_flow::multi::trace::Attribute::HttpElapsedMs(_)
        )));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("503") && !json.contains("314159"));
    }
}
