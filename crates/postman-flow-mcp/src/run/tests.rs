use super::*;
use multi::trace::SpanEvent;
use serde_json::json;

fn step(id: &str) -> K {
    K::StepStarted { step_id: id.into() }
}

#[test]
fn sql_assertion_events_identify_only_the_failed_assertion_on_its_own_span() {
    let temp = tempfile::tempdir().unwrap();
    let loader = FileLoader::new(temp.path()).unwrap();
    let yaml = r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: SQL
  steps:
    - id: groups
      kind: for_each
      as: group
      items: {literal: [1, 2]}
      max_iterations: 2
      steps:
        - {id: z, kind: iteration_outcome}
        - id: lookup
          kind: sql
          datasource: db
          dialect: sqlite
          sql: SELECT 'row-canary' AS label
          assertions:
            - {actual: {kind: row_count}, predicate: eq, expected: {literal: 1}}
            - {actual: {kind: cell, row: 0, column: label}, predicate: eq, expected: {literal: expected-canary}}
"#;
    let merged = loader.merge(yaml, "query.flow.yml").unwrap();
    let plan = multi::compile_flow(&merged.yaml, &Default::default()).unwrap();
    let mut builder = multi::ExecutionTraceBuilder::new(&plan, Default::default());
    let mut failures = Failures::default();
    let evidence = HttpEvidence::default();
    for event in [
        step("groups"),
        K::IterationStarted {
            step_id: "groups".into(),
            index: 1,
        },
        step("lookup"),
        K::StepFailed {
            failure: kernel::IterationFailure {
                metadata: Default::default(),
                origin: kernel::FailureOrigin::Step,
                iteration: vec![kernel::IterationLocation {
                    step_id: "groups".into(),
                    index: 1,
                }],
                failed_step: "lookup".into(),
                code: "SqlAssertion".into(),
                message: "driver-canary".into(),
            },
        },
        K::StepFinished {
            step_id: "lookup".into(),
            success: false,
        },
    ] {
        let item = Ok(MultiEvent::Kernel(event));
        builder.observe(&item, None);
        if let Ok(event) = item {
            failures.observe(&event, &plan, &evidence);
        }
    }
    let failure = &failures.pending[0];
    let mut trace: ExecutionTrace = builder.finish();
    assert_eq!(
        failure.span(&trace, &plan).map(|s| s.span_id),
        trace.summary.first_failure.unwrap().span_id
    );
    let assertion = |attributes| SpanEvent {
        name: "flow.sql.assertion",
        offset_ms: None,
        attributes,
    };
    trace.spans[0].events.push(assertion(vec![]));
    let sql = trace.spans.last_mut().unwrap();
    sql.events.insert(0, assertion(vec![]));
    sql.events.insert(
        1,
        assertion(vec![Attribute::ErrorCategory("sql_assertion")]),
    );
    let mut observed = TraceEvidence::read(failure.span(&trace, &plan));
    assert_eq!(
        observed.assertions,
        [json!([]), json!([{"flow.error.category":"sql_assertion"}])]
    );

    // This branch predates the SQL Attribute variants. Supply only their
    // serialized fields at the exact boundary used by the live trace reader.
    observed.assertions[0] = json!([
        {"flow.assertion.index":0}, {"flow.assertion.outcome":"passed"},
        {"flow.assertion.projection":"row_count"}
    ]);
    observed.assertions[1].as_array_mut().unwrap().extend([
        json!({"flow.assertion.index":1}),
        json!({"flow.assertion.outcome":"failed"}),
        json!({"flow.assertion.projection":"cell"}),
        json!({"flow.assertion.predicate":"eq"}),
        json!({"flow.assertion.expected_type":"string"}),
        json!({"flow.assertion.actual_type":"string"}),
        json!({"flow.assertion.actual":"cell-canary"}),
        json!({"db.statement":"sql-canary"}),
    ]);
    let mut d = failure.diagnostic(&plan, &observed, None);
    d.resolve(&merged);
    let wire = serde_json::to_value(&d).unwrap();
    assert_eq!(
        wire["location"],
        json!({
            "step_id":"lookup","file":"query.flow.yml","field":"flow.steps[0].steps[1].assertions[1]"
        })
    );
    assert_eq!(
        wire["execution"],
        json!({
            "origin":"step","category":"sql_assertion","step_index":1,"assertion_index":1,
            "iteration":[{"step_id":"groups","index":1}],
            "context":{"projection":"cell","predicate":"eq","actual_type":"string","expected_type":"string"}
        })
    );
    assert!(!wire.to_string().contains("canary"));
    d.redact(&|v| v == "string" || v == "cell" || v == "eq");
    assert!(d.execution.context.is_empty());

    observed.assertions[1][0]["flow.error.category"] = json!("sql_projection");
    let projection = failure.diagnostic(&plan, &observed, None);
    assert_eq!(
        projection.execution.category,
        FailureCategory::SqlProjection
    );
    assert_eq!(projection.code, "SqlAssertion");
    assert_eq!(projection.execution.assertion_index, Some(1));

    for invalid in [json!(-1), json!("1"), json!(1.5), Value::Null] {
        observed.assertions[1][1]["flow.assertion.index"] = invalid;
        let d = failure.diagnostic(&plan, &observed, None);
        assert_eq!(d.execution.assertion_index, None);
        assert!(d.execution.context.is_empty());
        assert_eq!(d.location.field, "flow.steps[0].steps[1]");
    }
    observed.assertions[1] = json!([
        {"flow.assertion.index":0}, {"flow.assertion.outcome":"failed"},
        {"flow.assertion.predicate":"predicate-canary"}, {"flow.assertion.projection":"projection-canary"},
        {"flow.assertion.expected_type":"type-canary"}, {"flow.assertion.actual_type":"type-canary"}
    ]);
    let d = failure.diagnostic(&plan, &observed, None);
    assert_eq!(d.execution.assertion_index, Some(0));
    assert!(d.execution.context.is_empty());
    assert!(!serde_json::to_string(&d).unwrap().contains("canary"));
}

#[test]
fn retained_assertion_does_not_replace_an_independent_terminal_failure() {
    let plan = multi::compile_flow(
        r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: read
  steps:
    - {id: query, kind: sql, datasource: db, dialect: sqlite, sql: "SELECT 1"}
"#,
        &Default::default(),
    )
    .unwrap();
    let evidence = TraceEvidence {
        assertions: vec![json!([
            {"flow.assertion.index":1},
            {"flow.assertion.outcome":"failed"},
            {"flow.assertion.predicate":"eq"},
            {"flow.error.category":"sql_assertion"}
        ])],
        ..Default::default()
    };
    for (code, category) in [
        ("SqlDriver", FailureCategory::SqlDriver),
        ("Timeout", FailureCategory::Timeout),
        ("Cancelled", FailureCategory::Cancelled),
        ("RunTimeout", FailureCategory::RunTimeout),
    ] {
        let mut failures = Failures::default();
        failures.observe(
            &MultiEvent::Kernel(step("query")),
            &plan,
            &HttpEvidence::default(),
        );
        if code == "RunTimeout" {
            failures.interrupted(code);
        } else {
            failures.record(
                &kernel::IterationFailure {
                    origin: kernel::FailureOrigin::Step,
                    metadata: Default::default(),
                    iteration: vec![],
                    failed_step: "query".into(),
                    code: code.into(),
                    message: "driver-canary".into(),
                },
                None,
                None,
            );
        }
        let d = failures.pending[0].diagnostic(&plan, &evidence, None);
        assert_eq!(d.code, code);
        assert_eq!(d.execution.category, category);
        assert_eq!(d.message, category.guidance().0);
        assert_eq!(d.location.field, "flow.steps[0]");
        assert_eq!(d.execution.assertion_index, None);
        assert!(d.execution.context.is_empty());
    }
}

#[test]
fn sql_limits_and_parameter_errors_have_distinct_repair_guidance() {
    for (code, name, suggestion) in [
        ("SqlResultLimit", "sql_result_limit", "LIMIT"),
        ("SqlParameters", "sql_parameters", "parameter bindings"),
    ] {
        let category = FailureCategory::from_code(|candidate| candidate == code);
        assert_eq!(serde_json::to_value(category).unwrap(), name);
        assert!(category.guidance().1.contains(suggestion));
    }
}
