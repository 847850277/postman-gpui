use super::*;
use postman_flow::sql::{
    DatasourceProfile, SensitiveString, SqlObservation, SqlObserver, SqlRuntime, WritePolicy,
};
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
    start_observed(steps, private, None)
}

fn start_observed(
    steps: Value,
    private: &str,
    observer: Option<Arc<dyn SqlObserver>>,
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
                    SensitiveString::new(match private {
                        "count" => "mysql://userSYNTH:3@host.invalid/dbSYNTH",
                        "unsupported" => "mysql://reader:503@host.invalid/db?unsupported=1",
                        "query_password" => {
                            "mysql://reader@host.invalid/db?password=503&unsupported=1"
                        }
                        "mixed_password" => {
                            "mysql://reader@host.invalid/db?passWord=%35%30%33&unsupported=1"
                        }
                        "encoded_password" => {
                            "mysql://reader@host.invalid/db?pass%57ord=%35%30%33&unsupported=1"
                        }
                        "encoded_token" => {
                            "mysql://reader@host.invalid/db?access_to%4Ben=503&unsupported=1"
                        }
                        _ => "mysql://userSYNTH:opaqueSYNTH@host.invalid/dbSYNTH",
                    }),
                    Default::default(),
                ),
            ),
        ]
        .into(),
    );
    let runtime = match observer {
        Some(observer) => runtime.with_observer(observer),
        None => runtime,
    };
    let inputs = match private {
        "stop" => json!([{"name":"stop","default":false,"sensitive":true}]),
        "bindings" => Value::Array(
            (0..62)
                .map(|i| json!({"name":format!("v{i}"),"default":i}))
                .collect(),
        ),
        _ => json!([{"name":"v","default":if private == "guard" {"guardSYNTH"} else {"boundSYNTH"},
            "sensitive":matches!(private, "input" | "expectation" | "guard" | "echo")}]),
    };
    let document = json!({
        "schema_version":2,
        "datasources":{"sourceSYNTH":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["tableSYNTH"]}}},
        "flow":{"name":"flowSYNTH","inputs":inputs,"steps":steps}
    });
    let plan = multi::compile_flow(&document.to_string(), &Default::default()).unwrap();
    let run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        support::FakeTransport::new([support::response(json!({"password":503}))]),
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
        "alias",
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
            "credential" => step["sql"] = json!("SELECT :p AS colSYNTH, 'opaqueSYNTH' AS echo"),
            "alias" => step["sql"] = json!("SELECT :p AS colSYNTH, 1 AS opaqueSYNTH"),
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

fn counted_query() -> Value {
    json!({
        "id":"countSYNTH","kind":"sql","datasource":"sourceSYNTH","dialect":"sqlite",
        "sql":"WITH RECURSIVE nums(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n<503) SELECT 7 AS colSYNTH FROM nums",
        "assertions":[{"actual":{"kind":"row_count"},"predicate":"gt","expected":{"literal":0}}]
    })
}

#[tokio::test]
async fn unsupported_mysql_options_cannot_disable_numeric_password_masking() {
    let public = trace(json!([counted_query()]), "", Default::default()).await;
    assert!(public.spans[1].attributes.contains(&A::SqlRowCount(503)));
    for profile in [
        "unsupported",
        "query_password",
        "mixed_password",
        "encoded_password",
        "encoded_token",
    ] {
        let masked = trace(json!([counted_query()]), profile, Default::default()).await;
        assert_eq!(masked.summary.outcome, Some(RunOutcome::Succeeded));
        assert_eq!(assertions(&masked.spans[1]).len(), 1);
    }
}

#[tokio::test]
async fn credential_named_item_protects_unrelated_query_counts() {
    let steps = json!([{
        "id":"loop","kind":"for_each","as":"password","max_iterations":1,
        "items":{"literal":[503]},"steps":[counted_query()]
    }]);
    let trace = trace(steps, "item", Default::default()).await;
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
    assert_eq!(trace.spans.iter().flat_map(assertions).count(), 1);
}

#[tokio::test]
async fn nested_carry_initialization_protects_the_first_query_before_any_updates() {
    let mut read = counted_query();
    read["sql"] = json!("SELECT 1 AS n");
    let steps = json!([{
        "id":"outer","kind":"repeat_until","max_iterations":2,"interval_ms":1,"timeout_ms":5000,
        "carry":[{"name":"a","initial":{"literal":7},"from":{"step":"update","name":"next"}}],
        "steps":[{
            "id":"inner","kind":"repeat_until","max_iterations":2,"interval_ms":1,"timeout_ms":5000,
            "carry":[{"name":"b","initial":{"input":"a"},"from":{"step":"countSYNTH","name":"scalar"}}],
            "steps":[read],"until":{"eq":[{"literal":true},{"literal":true}]}
        },{
            "id":"update","kind":"sql","datasource":"sourceSYNTH","dialect":"sqlite",
            "sql":"SELECT 13 AS next",
            "exports":{"next":{"projection":{"kind":"scalar"},"sensitive":true}}
        }],
        "until":{"eq":[{"literal":true},{"literal":true}]}
    }]);
    let trace = trace(steps, "nested", Default::default()).await;
    assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
    assert_eq!(trace.spans.iter().flat_map(assertions).count(), 1);
}

#[cfg(feature = "http")]
#[tokio::test]
async fn http_credentials_mask_sql_counts_bindings_values_and_aliases_before_publication() {
    let http = json!({"kind":"http","id":"fetch","method":"GET","url":{"literal":"https://example.test/"}});
    for candidate in ["count", "binding", "cell", "alias", "blob"] {
        let mut sql = counted_query();
        match candidate {
            "binding" => {
                sql["params"] = json!({"p":{"literal":503}});
                sql["sql"] = json!("SELECT :p - 500 AS colSYNTH");
            }
            "cell" => sql["sql"] = json!("SELECT 503 AS colSYNTH"),
            "blob" => {
                sql["sql"] = json!("SELECT X'353033' AS v");
                sql["assertions"] = json!([{"actual":{"kind":"scalar"},"predicate":"ne","expected":{"literal":null}}]);
            }
            "alias" => sql["sql"] = json!("SELECT 1 AS \"503\""),
            _ => {}
        }
        let masked = trace(json!([http, sql]), "http", Default::default()).await;
        assert_eq!(masked.summary.outcome, Some(RunOutcome::Succeeded));
        assert_eq!(assertions(&masked.spans[2]).len(), 1);
    }
}

fn after_skips(count: usize, step: Value) -> Value {
    let mut steps: Vec<_> = (0..count)
        .map(|i| {
            json!({
                "kind":"iteration_outcome","id":format!("skip{i}"),
                "when":{"eq":[{"literal":false},{"literal":true}]}
            })
        })
        .collect();
    steps.push(step);
    Value::Array(steps)
}

#[tokio::test]
async fn overflowed_control_decisions_protect_sql_through_nested_starts() {
    let mut guarded = query();
    guarded["when"] = json!({"eq":[{"input":"v"},"guardSYNTH"]});
    // Public loop inputs isolate the missing-evidence case from the kernel's
    // own value sensitivity. Both body starts must inherit the veto.
    let items = json!({
        "id":"loop","kind":"for_each","as":"item","max_iterations":2,
        "items":{"literal":[1,2]},"steps":[query()]
    });
    let carry = json!({
        "id":"poll","kind":"repeat_until","max_iterations":1,"interval_ms":1,"timeout_ms":1000,
        "carry":[{"name":"n","initial":{"literal":0},"from":{"step":"querySYNTH","name":"row_count"}}],
        "steps":[query()],"until":{"eq":[{"literal":1},{"literal":1}]}
    });
    for (step, private, count) in [(guarded, "guard", 1), (items, "", 2), (carry, "", 1)] {
        let (_dir, plan, mut run) = start(after_skips(85, step), private);
        let mut builder = ExecutionTraceBuilder::new(
            &plan,
            TraceOptions {
                inspection: TraceInspection::OutputTypes,
                ..Default::default()
            },
        );
        assert!(builder.attach(&run));
        let items = run.by_ref().collect::<Vec<_>>().await;
        let mut boundary = Boundary { private: true };
        for item in &items {
            for update in builder.observe_updates(item, Some(&run)) {
                boundary.on_update(&update).unwrap();
            }
        }
        let trace = builder.finish();
        boundary.export(&trace).unwrap();
        assert_eq!(trace.summary.outcome, Some(RunOutcome::Succeeded));
        assert!(trace.summary.omitted.observations > 0);
        let queries: Vec<_> = trace
            .spans
            .iter()
            .filter(|s| s.name == "flow.step.sql")
            .collect();
        assert_eq!(queries.len(), count);
        for span in queries {
            assert_eq!(assertions(span).len(), 3);
        }
    }
}

#[tokio::test]
async fn omitted_starts_cannot_shift_later_sql_onto_a_skipped_span() {
    let (_dir, plan, mut run) = start(after_skips(94, query()), "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    // FlowStarted and 94 skips exceed even the lifecycle reserve. Release
    // a few slots before polling the query, leaving the omitted skip pending.
    let mut items = run.by_ref().take(95).collect::<Vec<_>>().await;
    assert!(matches!(
        items.last(),
        Some(Ok(MultiEvent::Kernel(K::StepSkipped { .. })))
    ));
    for item in items.drain(..6) {
        builder.observe(&item, None);
    }
    items.extend(run.collect::<Vec<_>>().await);
    for item in items {
        builder.observe(&item, None);
    }
    let trace = builder.finish();
    assert!(trace.summary.omitted.observations > 0);
    assert_eq!(trace.spans.len(), 96);
    for span in &trace.spans[1..95] {
        assert!(span.skipped && assertions(span).is_empty());
        assert!(!span
            .attributes
            .iter()
            .any(|a| matches!(a, A::DbOperationName(_))));
    }
    let sql = &trace.spans[95];
    assert_eq!(sql.name, "flow.step.sql");
    assert_eq!(assertions(sql).len(), 3);
    assert!(sql.attributes.contains(&A::SqlRowCount(1)));
}

#[tokio::test]
async fn run_cleanup_has_reserved_space_after_sql_buffer_saturation() {
    let mut step = query();
    step["transaction"] = json!("txSYNTH");
    step["assertions"] = json!(vec![step["assertions"][0].clone(); 300]);
    let (_dir, plan, run) = start(json!([tx("begin"), step]), "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let items = run.collect::<Vec<_>>().await;
    for item in &items {
        builder.observe(item, None);
    }
    let trace = builder.finish();
    assert!(trace.summary.omitted.observations >= 44);
    assert!(!assertions(&trace.spans[2]).is_empty());
    assert!(trace.spans[0].events.iter().any(|event| {
        event.name == "flow.sql.transaction.cleanup"
            && event
                .attributes
                .contains(&A::SqlTransactionOutcome("rolled_back"))
    }));
}

#[tokio::test]
async fn hosted_recording_observers_get_the_same_control_privacy_with_and_without_tracing() {
    #[derive(Default)]
    struct Records(std::sync::Mutex<Vec<SqlObservation>>);
    impl SqlObserver for Records {
        fn observe(&self, record: SqlObservation) {
            self.0.lock().unwrap().push(record);
        }
    }
    for trace in [false, true] {
        let recording = Arc::new(Records::default());
        let mut guarded = counted_query();
        guarded["when"] = json!({"eq":[{"input":"v"},"guardSYNTH"]});
        // Fail before exporting private values so the public step cannot
        // echo any of those exports. A protected guard must end with its step.
        guarded["assertions"][0]["predicate"] = json!("lt");
        let steps = json!([{
            "id":"loop","kind":"for_each","as":"item","max_iterations":1,"on_error":"continue",
            "items":{"literal":[1]},"steps":[guarded, query()]
        }]);
        let (_dir, plan, mut run) = start_observed(steps, "guard", Some(recording.clone()));
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        if trace {
            assert!(builder.attach(&run));
        }
        while let Some(item) = run.next().await {
            if trace {
                builder.observe(&item, Some(&run));
            }
            item.unwrap();
        }
        // The second step is independent of the protected guard.
        let records = recording.0.lock().unwrap();
        let counts: Vec<_> = records
            .iter()
            .filter_map(|r| match r {
                SqlObservation::Result { row_count, .. } => Some(*row_count),
                _ => None,
            })
            .collect();
        assert_eq!(counts, [1]);
        let types: Vec<_> = records
            .iter()
            .filter_map(|r| match r {
                SqlObservation::Assertion {
                    expected_type,
                    actual_type,
                    ..
                } => Some((*expected_type, *actual_type)),
                _ => None,
            })
            .collect();
        assert_eq!(types[0], (None, None));
        assert_eq!(types[1], (Some("integer"), Some("integer")));
    }
}

#[tokio::test]
async fn cleanup_ignores_recovered_errors_before_begin_and_counts_later_kernel_errors() {
    let recover = |id: &str| {
        json!({
            "id":id,"kind":"for_each","as":"item","max_iterations":1,"on_error":"continue",
            "items":{"literal":[1]},"steps":[{
                "id":format!("{id}_fail"),"kind":"iteration_outcome",
                "when":{"eq":[{"calc":"1 / 0"},{"literal":0}]}
            }]
        })
    };
    for later in [false, true] {
        let mut steps = vec![recover("before"), tx("begin")];
        if later {
            steps.push(recover("after"));
        }
        let trace = trace(Value::Array(steps), "", Default::default()).await;
        assert_eq!(trace.summary.outcome, Some(RunOutcome::CompletedWithErrors));
        assert_eq!(trace.summary.failure_count, 1 + usize::from(later));
        assert!(trace.spans[0].events.iter().any(|event| {
            event.name == "flow.sql.transaction.cleanup"
                && event
                    .attributes
                    .contains(&A::SqlTransactionPriorFailure(later))
        }));
    }
}

#[tokio::test]
async fn repeat_predicates_protect_later_sql_even_when_the_decision_is_dropped() {
    for overflow in [false, true] {
        for fail_when in [false, true] {
            let mut read = counted_query();
            read["sql"] = json!("SELECT 1 AS n");
            let mut repeat = json!({
                "kind":"repeat_until","id":"poll","max_iterations":2,"timeout_ms":5000,"interval_ms":1,
                "steps":[read],"until":{"eq":[{"literal":false},{"literal":true}]}
            });
            // A dropped public predicate must also veto later metadata.
            if !overflow {
                repeat[if fail_when { "fail_when" } else { "until" }] =
                    json!({"eq":[{"input":"stop"},{"literal":true}]});
            } else if fail_when {
                repeat["fail_when"] = repeat["until"].clone();
            }
            let steps = after_skips(if overflow { 85 } else { 0 }, repeat);
            let (_dir, plan, run) = start(steps, if overflow { "" } else { "stop" });
            let mut builder = ExecutionTraceBuilder::new(
                &plan,
                TraceOptions {
                    inspection: TraceInspection::OutputTypes,
                    ..Default::default()
                },
            );
            assert!(builder.attach(&run));
            let items = run.collect::<Vec<_>>().await;
            let mut private = Boundary { private: true };
            let mut iteration = 0;
            for item in &items {
                if let Ok(MultiEvent::Kernel(K::IterationStarted { index, .. })) = item {
                    iteration = *index;
                }
                for update in builder.observe_updates(item, None) {
                    if iteration == 1
                        && update.span.is_some_and(|span| span.name == "flow.step.sql")
                    {
                        private.on_update(&update).unwrap();
                    }
                }
            }
            let trace = builder.finish();
            assert_safe(&trace);
            let queries: Vec<_> = trace
                .spans
                .iter()
                .filter(|s| s.name == "flow.step.sql")
                .collect();
            assert_eq!(queries.len(), 2);
            assert!(queries[0].attributes.contains(&A::SqlRowCount(1)));
            assert!(assertions(queries[0])[0]
                .attributes
                .contains(&A::AssertionActualType("integer")));
            assert_eq!(assertions(queries[1]).len(), 1);
            private.check(queries[1]);
            assert_eq!(trace.summary.omitted.observations > 0, overflow);
        }
    }
}

#[tokio::test]
async fn replayed_step_failure_before_begin_does_not_taint_cleanup() {
    let mut read = counted_query();
    read["when"] = json!({"eq":[{"input":"item"},{"literal":true}]});
    read["sql"] = json!("SELECT * FROM missingSYNTH");
    let steps = json!([{
        "kind":"for_each","id":"outer","max_iterations":2,"as":"item",
        "on_error":"continue","items":{"literal":[false,true]},
        "steps":[{
            "kind":"repeat_until","id":"poll","max_iterations":1,"timeout_ms":5000,"interval_ms":1,
            "steps":[read],"until":{"eq":[{"literal":false},{"literal":true}]}
        }]
    },tx("begin")]);
    let (_dir, plan, mut run) = start(steps, "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let mut emitted = 0;
    while let Some(item) = run.next().await {
        builder.observe(&item, Some(&run));
        if matches!(item.unwrap(), MultiEvent::Kernel(K::StepFailed { .. })) {
            emitted += 1;
        }
    }
    let trace = builder.finish();
    assert_eq!(trace.summary.outcome, Some(RunOutcome::CompletedWithErrors));
    assert_eq!(trace.summary.failure_count, 2);
    assert_eq!(emitted, 3);
    assert!(trace.spans[0]
        .events
        .iter()
        .any(|event| event.name == "flow.sql.transaction.cleanup"
            && event
                .attributes
                .contains(&A::SqlTransactionPriorFailure(false))));
}

fn failing_query(failed_index: usize) -> Value {
    let mut step = counted_query();
    step["sql"] = json!("SELECT 1 AS n");
    let check = json!({"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":1}});
    step["assertions"] = json!(vec![check; failed_index + 1]);
    step["assertions"][failed_index]["expected"] = json!({"literal":2});
    step
}

#[tokio::test]
async fn failed_assertion_has_reserved_space_after_64_queries_without_assertions() {
    let mut steps: Vec<_> = (0..64)
        .map(|i| {
            json!({
                "id": format!("read{i}"), "kind":"sql", "datasource":"sourceSYNTH",
                "dialect":"sqlite", "sql":"SELECT 1 AS n"
            })
        })
        .collect();
    steps.push(failing_query(0));
    let (_dir, plan, run) = start(Value::Array(steps), "");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let items = run.collect::<Vec<_>>().await;
    for item in &items {
        builder.observe(item, None);
    }
    let trace = builder.finish();
    let failed = &trace.spans[65];
    assert_eq!(
        trace.summary.first_failure.unwrap().span_id,
        Some(failed.span_id)
    );
    let checks = assertions(failed);
    assert_eq!(checks.len(), 1);
    assert!(checks[0].attributes.contains(&A::AssertionIndex(0)));
    assert!(checks[0]
        .attributes
        .contains(&A::AssertionOutcome("failed")));
    // Only statement, begin, result and rollback lack ordinary slots.
    assert_eq!(trace.summary.omitted.observations, 4);
}

#[tokio::test]
async fn truncated_assertion_attributes_do_not_change_eviction_priority() {
    let limits = TraceLimits {
        max_attributes: 3,
        ..Default::default()
    };
    let trace = trace(json!([failing_query(63)]), "", limits).await;
    let span = &trace.spans[1];
    assert_eq!(span.events.len(), 64);
    let checks = assertions(span);
    assert!(checks.iter().all(|event| event.attributes.len() == 3));
    assert!(!checks[0]
        .attributes
        .contains(&A::AssertionOutcome("passed")));
    assert!(checks
        .last()
        .unwrap()
        .attributes
        .contains(&A::AssertionIndex(63)));
    let failure = span.events.last().unwrap();
    assert_eq!(failure.name, "flow.failure");
    assert!(failure
        .attributes
        .contains(&A::ErrorCategory("sql_assertion")));
    assert_eq!(trace.summary.omitted.failures, 0);
    assert_eq!(trace.summary.omitted.events, 3);
}

#[tokio::test]
async fn failed_assertions_survive_full_span_and_staging_limits() {
    for failed_index in [63, 300] {
        let (_dir, plan, run) = start(json!([failing_query(failed_index)]), "");
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(builder.attach(&run));
        // Buffer the whole invocation before replaying any lifecycle events.
        let items = run.collect::<Vec<_>>().await;
        for item in &items {
            builder.observe(item, None);
        }
        let trace = builder.finish();
        Boundary { private: false }.export(&trace).unwrap();
        let span = &trace.spans[1];
        assert_eq!(span.events.len(), 64);
        assert_eq!(span.events.last().unwrap().name, "flow.failure");
        let checks = assertions(span);
        let (failure, passed) = checks.split_last().unwrap();
        assert!(failure
            .attributes
            .contains(&A::AssertionIndex(failed_index as u64)));
        assert!(failure.attributes.contains(&A::AssertionOutcome("failed")));
        for (index, event) in passed.iter().enumerate() {
            assert!(event.attributes.contains(&A::AssertionIndex(index as u64)));
            assert!(event.attributes.contains(&A::AssertionOutcome("passed")));
        }
        assert_eq!(trace.summary.omitted.failures, 0);
        // The failed assertion has its own slot. Ordinary staging covers
        // statement, begin, result, passing assertions and rollback.
        // Only the transaction events and assertions become span events,
        // alongside the terminal failure.
        let staged_out = (failed_index + 4).saturating_sub(256);
        assert_eq!(trace.summary.omitted.observations, staged_out);
        assert_eq!(
            trace.summary.omitted.events,
            failed_index + 4 - staged_out - 64
        );
    }
}

#[tokio::test]
async fn failed_second_assertion_and_failure_displace_binding_detail_at_default_limit() {
    let mut step = counted_query();
    let mut params = json!({});
    let mut fields = Vec::new();
    for i in 0..62 {
        params[format!("p{i}")] = json!({"input":format!("v{i}")});
        fields.push(format!(":p{i} AS c{i}"));
    }
    step["sql"] = json!(format!("SELECT {}", fields.join(", ")));
    step["params"] = params;
    step["assertions"] = json!([
        {"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":1}},
        {"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":2}}
    ]);
    let (_dir, plan, mut run) = start(json!([step]), "bindings");
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    assert!(builder.attach(&run));
    let mut boundary = Boundary { private: false };
    while let Some(item) = run.next().await {
        for update in builder.observe_updates(&item, Some(&run)) {
            boundary.on_update(&update).unwrap();
            if let Some(span) = update.span {
                assert!(span.events.len() <= 64);
            }
        }
        item.unwrap();
    }
    let trace = builder.finish();
    boundary.export(&trace).unwrap();
    let span = &trace.spans[1];
    assert_eq!(span.events.len(), 64);
    assert_eq!(
        trace.summary.first_failure.unwrap().category,
        "sql_assertion"
    );
    assert!(span.events.iter().any(|e| e.name == "flow.failure"));
    let checks = assertions(span);
    assert_eq!(checks.len(), 2);
    assert!(checks[1].attributes.contains(&A::AssertionIndex(1)));
    assert!(checks[1]
        .attributes
        .contains(&A::AssertionOutcome("failed")));
    assert_eq!(trace.summary.omitted.failures, 0);
    // Two displaced binding reads and one omitted statement rollback.
    assert_eq!(trace.summary.omitted.events, 3);
}

#[cfg(feature = "http")]
#[tokio::test]
async fn http_credentials_protect_real_sql_counts_in_updates_and_at_finalization() {
    let steps = json!([
        {"id":"query","kind":"sql","dialect":"sqlite","datasource":"sourceSYNTH",
         "sql":"SELECT 42 AS result"},
        {"id":"auth","kind":"http","method":"GET","url":"https://example.test",
         "headers":[{"name":"Authorization","value":"Bearer 1"}]}
    ]);
    for late in [false, true] {
        let mut steps = steps.clone();
        if !late {
            steps.as_array_mut().unwrap().reverse();
        }
        let (_dir, plan, mut run) = start(steps, "");
        let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
        assert!(builder.attach(&run));
        let mut public = false;
        while let Some(item) = run.next().await {
            let update = builder.observe(&item, Some(&run));
            if let Some(span) = update.and_then(|u| u.span) {
                public |= span.attributes.contains(&A::SqlRowCount(1));
            }
            item.unwrap();
        }
        assert_eq!(public, late);
        let trace = builder.finish();
        let query = trace
            .spans
            .iter()
            .find(|s| s.name == "flow.step.sql")
            .unwrap();
        assert!(query.attributes.contains(&A::DbOperationName("SELECT")));
        assert!(!query.attributes.contains(&A::SqlRowCount(1)));
        assert!(!query.attributes.contains(&A::SqlColumnCount(1)));
    }
}
