use super::*;
use postman_flow::sql::{DatasourceProfile, SensitiveString, SqlRuntime, WritePolicy};
use Attribute as A;

struct Boundary {
    private: bool,
}

impl Boundary {
    fn check(&self, span: &TraceSpan) {
        if self.private {
            for attr in span
                .attributes
                .iter()
                .chain(span.events.iter().flat_map(|e| &e.attributes))
            {
                assert!(
                    !matches!(
                        attr,
                        A::SqlRowCount(_)
                            | A::SqlAffectedRows(_)
                            | A::SqlColumnCount(_)
                            | A::AssertionExpectedType(_)
                            | A::AssertionActualType(_)
                            | A::OutputPreview(_)
                    ),
                    "{attr:?}"
                );
            }
        }
    }
}

impl TraceSink for Boundary {
    type Error = ();
    fn on_update(&mut self, update: &TraceUpdate<'_>) -> Result<(), ()> {
        assert_safe(update);
        if let Some(span) = update.span {
            self.check(span);
        }
        Ok(())
    }
}

impl TraceExporter for Boundary {
    type Error = ();
    fn export(&mut self, trace: &ExecutionTrace) -> Result<(), ()> {
        assert!(assert_safe(trace) <= trace.retained_bytes);
        for span in &trace.spans {
            self.check(span);
        }
        Ok(())
    }
}

fn start(
    steps: Value,
    private: &str,
) -> (tempfile::TempDir, CompiledFlow, multi::MultiRun<'static>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pathSYNTH.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE tableSYNTH (id INTEGER);")
        .unwrap();
    let profile = DatasourceProfile::sqlite(path, WritePolicy::insert_only(["tableSYNTH"]));
    let runtime = SqlRuntime::new(
        [
            (
                "sourceSYNTH".into(),
                if private == "profile" {
                    profile.sensitive()
                } else {
                    profile
                },
            ),
            (
                "otherSYNTH".into(),
                DatasourceProfile::mysql(
                    SensitiveString::new(if private == "count" {
                        "mysql://userSYNTH:3@host.invalid/dbSYNTH"
                    } else {
                        "mysql://userSYNTH:passwordSYNTH@host.invalid/dbSYNTH"
                    }),
                    Default::default(),
                ),
            ),
        ]
        .into(),
    );
    let document = json!({
        "schema_version":2,
        "datasources":{"sourceSYNTH":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["tableSYNTH"]}}},
        "flow":{"name":"flowSYNTH", "inputs":[{"name":"v","default":if private == "guard" {"guardSYNTH"} else {"boundSYNTH"},
            "sensitive":matches!(private, "input" | "expectation" | "guard" | "echo")}],"steps":steps}
    });
    let plan = multi::compile_flow(&document.to_string(), &Default::default()).unwrap();
    let run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        support::FakeTransport::new([]),
        MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
    )
    .unwrap();
    (dir, plan, run)
}

async fn trace(steps: Value, private: &str, limits: TraceLimits) -> ExecutionTrace {
    let (_dir, plan, mut run) = start(steps, private);
    let mut builder = ExecutionTraceBuilder::new(
        &plan,
        TraceOptions {
            inspection: TraceInspection::OutputTypes,
            limits,
            ..Default::default()
        },
    );
    assert!(builder.attach(&run));
    let mut boundary = Boundary {
        private: !private.is_empty(),
    };
    while let Some(item) = run.next().await {
        for update in builder.observe_updates(&item, Some(&run)) {
            boundary.on_update(&update).unwrap();
        }
        item.unwrap();
    }
    drop(run);
    let trace = builder.finish();
    boundary.export(&trace).unwrap();
    trace
}

fn query() -> Value {
    json!({
        "id":"querySYNTH","kind":"sql","datasource":"sourceSYNTH","dialect":"sqlite",
        "sql":"/* UPDATE sqlSYNTH */ WITH t AS (SELECT :p AS colSYNTH) SELECT colSYNTH, :p AS x, 'rowSYNTH' AS y FROM t",
        "params":{"p":"boundSYNTH"},
        "assertions":[
            {"actual":{"kind":"row_count"},"predicate":"gte","expected":{"literal":1}},
            {"actual":{"kind":"cell","column":"colSYNTH","row":0},"predicate":"eq","expected":"boundSYNTH"},
            {"actual":{"kind":"scalar"},"predicate":"ne","expected":"laterSYNTH"}
        ]
    })
}

fn assertions(span: &TraceSpan) -> Vec<&SpanEvent> {
    span.events
        .iter()
        .filter(|e| e.name == "flow.sql.assertion")
        .collect()
}

#[tokio::test]
async fn results_and_assertion_indices_follow_the_invocation_even_without_exports() {
    let mut step = query();
    step["assertions"][1]["expected"] = json!({"input":"item"});
    let trace = trace(
        json!([{
            "id":"loop","kind":"for_each","as":"item","max_iterations":2,"on_error":"continue",
            "items":{"literal":["mismatchSYNTH","boundSYNTH"]},"steps":[step]
        }]),
        "",
        Default::default(),
    )
    .await;
    let [_, _, first, failed, second, passed] = &trace.spans[..] else {
        panic!("{trace:?}")
    };
    assert_eq!(
        trace.summary.first_failure.unwrap().span_id,
        Some(failed.span_id)
    );
    for (iteration, step) in [(first, failed), (second, passed)] {
        assert_eq!(step.parent_span_id, Some(iteration.span_id));
        assert!(step.duration_ms.is_some());
        assert_eq!(
            serde_json::to_value(&step.attributes).unwrap(),
            json!([
                {"flow.step.id":1},{"flow.step.kind":"sql"},{"db.system.name":"sqlite"},
                {"db.operation.name":"SELECT"},{"flow.sql.mode":"read_only"},{"flow.sql.dry_run":false},
                {"flow.sql.parameter_count":2},{"flow.sql.row_count":1},{"flow.sql.affected_rows":0},{"flow.sql.column_count":3}
            ])
        );
        let checks = assertions(step);
        assert!(checks[0].attributes.contains(&A::AssertionIndex(0)));
        assert!(checks[0]
            .attributes
            .contains(&A::AssertionOutcome("passed")));
        assert_eq!(
            checks.len(),
            if step.status == SpanStatus::Error {
                2
            } else {
                3
            }
        );
    }
    assert_eq!(failed.status, SpanStatus::Error);
    assert_eq!(passed.status, SpanStatus::Ok);
    assert_eq!(
        serde_json::to_value(&assertions(failed)[1].attributes).unwrap(),
        json!([
            {"flow.assertion.index":1},{"flow.assertion.projection":"cell"},{"flow.assertion.predicate":"eq"},
            {"flow.assertion.outcome":"failed"},{"flow.error.category":"sql_assertion"},
            {"flow.assertion.expected_type":"string"},{"flow.assertion.actual_type":"string"}
        ])
    );
}

#[tokio::test]
async fn assertion_errors_keep_their_source_positions_and_driver_errors_have_none() {
    for (field, value, category, count) in [
        (
            "actual",
            json!({"kind":"column","column":"absentSYNTH"}),
            "sql_projection",
            2,
        ),
        ("expected", json!({"calc":"1 / 0"}), "unavailable_input", 1),
        ("driver", Value::Null, "sql_driver", 0),
    ] {
        let mut step = query();
        if field == "driver" {
            step["sql"] = json!("SELECT :p FROM missingSYNTH");
        } else {
            step["assertions"][1][field] = value;
        }
        let trace = trace(json!([step]), "", Default::default()).await;
        assert_eq!(trace.summary.first_failure.unwrap().category, category);
        let checks = assertions(&trace.spans[1]);
        assert_eq!(checks.len(), count);
        if let Some(check) = checks.last() {
            assert!(check.attributes.contains(&A::AssertionIndex(1)));
            assert!(check.attributes.contains(&A::ErrorCategory(category)));
            assert!(check.attributes.contains(&A::AssertionOutcome("failed")));
        }
    }
}

#[tokio::test]
async fn private_counts_types_and_previews_never_reach_a_sink_or_exporter() {
    for private in [
        "input",
        "expectation",
        "profile",
        "export",
        "column",
        "credential",
        "guard",
        "count",
        "echo",
    ] {
        let mut step = query();
        match private {
            "input" => step["params"]["p"] = json!({"input":"v"}),
            "expectation" => step["assertions"][1]["expected"] = json!({"input":"v"}),
            "export" => {
                step["exports"] =
                    json!({"aliasSYNTH":{"projection":{"kind":"scalar"},"sensitive":true}})
            }
            "column" => step["sql"] = json!("SELECT :p AS colSYNTH, 'valueSYNTH' AS password"),
            "credential" => step["sql"] = json!("SELECT :p AS colSYNTH, 'passwordSYNTH' AS echo"),
            "guard" => step["when"] = json!({"eq":[{"input":"v"},"guardSYNTH"]}),
            _ => {}
        }
        for fail in [false, true] {
            if fail {
                step["assertions"][1]["predicate"] = json!("ne");
            }
            let trace = trace(json!([step]), private, Default::default()).await;
            assert_eq!(
                assertions(&trace.spans[1]).len(),
                if fail { 2 } else { 3 },
                "{private}"
            );
            assert_eq!(trace.summary.failure_count, usize::from(fail));
        }
    }
}

fn tx(action: &str) -> Value {
    json!({"kind":"sql_transaction","id":action,"transaction":"txSYNTH","action":action,"dialect":"sqlite","datasource":"sourceSYNTH"})
}

#[tokio::test]
async fn transaction_events_follow_confirmed_actions_and_cleanup_uses_the_root() {
    for (end, dry, failure, event, outcome) in [
        ("commit", false, false, "commit", "committed"),
        ("rollback", false, false, "rollback", "rolled_back"),
        ("commit", true, false, "rollback", "rolled_back"),
        ("commit", false, true, "rollback", "rolled_back"),
        ("", false, true, "cleanup", "rolled_back"),
    ] {
        let mut begin = tx("begin");
        begin["dry_run"] = json!(dry);
        begin["mode"] = json!("write");
        let write = json!({
            "id":"insert","kind":"sql","datasource":"sourceSYNTH","dialect":"sqlite","mode":"write",
            "sql":"INSERT INTO tableSYNTH VALUES (42)","transaction":"txSYNTH",
            "assertions":[{"actual":{"kind":"affected_rows"},"predicate":"eq","expected":{"literal":if failure {0} else {1}}}]
        });
        let steps = if end.is_empty() {
            json!([begin, write])
        } else {
            json!([begin,{"id":"loop","kind":"for_each","as":"i","max_iterations":1,"on_error":"continue","items":{"literal":[0]},"steps":[write,tx(end)]}])
        };
        let trace = trace(steps, "", Default::default()).await;
        assert_eq!(trace.spans[1].events[0].name, "flow.sql.transaction.begin");
        let insert = trace
            .spans
            .iter()
            .find(|s| s.name == "flow.step.sql")
            .unwrap();
        assert!(insert.attributes.contains(&A::DbOperationName("INSERT")));
        assert!(insert.attributes.contains(&A::SqlDryRun(dry)));
        assert!(insert.attributes.contains(&A::SqlAffectedRows(1)));
        let owner = if end.is_empty() {
            &trace.spans[0]
        } else {
            trace.spans.last().unwrap()
        };
        let actual = &owner.events[0];
        assert_eq!(actual.name, format!("flow.sql.transaction.{event}"));
        assert!(actual
            .attributes
            .contains(&A::SqlTransactionRequested(if end.is_empty() {
                "rollback"
            } else {
                end
            })));
        assert!(actual
            .attributes
            .contains(&A::SqlTransactionOutcome(outcome)));
        assert!(actual
            .attributes
            .contains(&A::SqlTransactionPriorFailure(failure)));
        assert!(actual.attributes.contains(&A::SqlDryRun(dry)));
    }
}

#[tokio::test]
async fn sql_observations_respect_buffer_event_and_string_limits() {
    let mut step = query();
    step["assertions"] = json!(vec![step["assertions"][0].clone(); 300]);
    let limits = TraceLimits {
        max_string_bytes: 3,
        max_events_per_span: 3,
        ..Default::default()
    };
    let trace = trace(json!([step]), "", limits).await;
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
    assert!(trace.summary.omitted.observations > 0);
    assert!(trace.summary.omitted.events > 0);
    assert!(trace.summary.omitted.attributes > 0);
    assert_eq!(trace.spans[1].events.len(), 3);
    assert!(!trace.spans[1]
        .attributes
        .contains(&A::DbSystemName("sqlite")));
    assert!(!assertions(&trace.spans[1])[0]
        .attributes
        .contains(&A::AssertionProjection("row_count")));
}

#[tokio::test]
async fn buffered_lifecycle_keeps_each_query_on_its_own_span() {
    let mut second = query();
    second["id"] = json!("second");
    second["sql"] = json!("SELECT :p AS colSYNTH");
    second["assertions"] = json!([]);
    let (_dir, plan, mut run) = start(json!([query(), second]), "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let items = run.by_ref().collect::<Vec<_>>().await;
    for item in &items {
        builder.observe(item, None);
    }
    let trace = builder.finish();
    let [root, a, b] = &trace.spans[..] else {
        panic!("{trace:?}")
    };
    assert!(assertions(root).is_empty());
    assert_eq!(assertions(a).len(), 3);
    assert!(assertions(b).is_empty());
    assert!(a.attributes.contains(&A::SqlColumnCount(3)));
    assert!(b.attributes.contains(&A::SqlColumnCount(1)));
}

#[tokio::test]
async fn cancellation_cleans_up_on_the_run_span_with_an_open_step() {
    let mut step = query();
    step["transaction"] = json!("txSYNTH");
    let (_dir, plan, mut run) = start(json!([tx("begin"), step]), "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    while let Some(item) = run.next().await {
        builder.observe(&item, Some(&run));
        if matches!(item, Ok(MultiEvent::Kernel(K::StepStarted {step_id})) if step_id == "querySYNTH")
        {
            run.cancellation_token().cancel();
        }
    }
    let trace = builder.finish();
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Cancelled));
    let cleanup = &trace.spans[0].events[0];
    assert_eq!(cleanup.name, "flow.sql.transaction.cleanup");
    assert!(cleanup
        .attributes
        .contains(&A::SqlTransactionOutcome("rolled_back")));
    assert!(trace.spans[2].events.is_empty());
}

#[tokio::test]
async fn server_dialects_report_validated_operations_before_checkout() {
    for (dialect, system, operation, statement) in [
        (
            "mysql",
            "mysql",
            "UPDATE",
            "UPDATE tableSYNTH SET n = :p WHERE id = 1",
        ),
        (
            "postgres",
            "postgresql",
            "DELETE",
            "DELETE FROM tableSYNTH WHERE id = :p",
        ),
    ] {
        let doc = json!({
            "schema_version":2,
            "datasources":{"dbSYNTH":{"dialect":dialect,"write_policy":{
                "update":true, "delete":true, "table_allowlist":["tableSYNTH","tablesynth"]
            }}},
            "flow":{"name":"test","steps":[{
                "id":"write","kind":"sql","mode":"write","datasource":"dbSYNTH","dialect":dialect,
                "sql":statement,"params":{"p":{"calc":"1 / 0"}}
            }]}
        });
        let plan = multi::compile_flow(&doc.to_string(), &Default::default()).unwrap();
        let mut profile = doc["datasources"]["dbSYNTH"].clone();
        profile["url"] = json!(format!(
            "{dialect}://readerSYNTH:passSYNTH@host.invalid/dbSYNTH"
        ));
        let config = multi::DatasourceConfig::load(&[], &[format!("dbSYNTH={profile}")]).unwrap();
        let mut run = multi::execute_document(
            plan.clone(),
            #[cfg(feature = "http")]
            support::FakeTransport::new([]),
            MultiSession {
                sql: Some(config.runtime()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(builder.attach(&run));
        while let Some(item) = run.next().await {
            if let Some(update) = builder.observe(&item, Some(&run)) {
                assert_safe(&update);
            }
        }
        let trace = builder.finish();
        assert_safe(&trace);
        assert_eq!(
            trace.summary.first_failure.unwrap().category,
            "unavailable_input"
        );
        let step = &trace.spans[1];
        assert!(step.attributes.contains(&A::DbSystemName(system)));
        assert!(step.attributes.contains(&A::DbOperationName(operation)));
        assert!(assertions(step).is_empty());
    }
}
