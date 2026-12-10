use futures::StreamExt;
use postman_flow::{
    kernel as k,
    multi::{self as m, ModuleResolver},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default)]
struct Memory(BTreeMap<String, String>);
impl ModuleResolver for Memory {
    fn read_module(&self, name: &str) -> Result<String, String> {
        self.0
            .get(name)
            .cloned()
            .ok_or_else(|| "missing module".into())
    }
}
fn module() -> Value {
    json!({"schema_version":2,"flow":{"name":"Typed module","inputs":[{"name":"value","type":"int"},{"name":"offset","type":"int","default":2}],
        "steps":[{"id":"check","kind":"assert","condition":{"gte":[{"input":"value"},{"literal":0}]}}],
        "outputs":[{"name":"result","type":"int","value":{"input":"value"}}],
        "finally":{"steps":[{"id":"release","kind":"assert","condition":{"eq":[{"input":"offset"},{"literal":2}]}}]}}})
}
fn entry() -> Value {
    json!({"schema_version":2,"imports":{"shared":{"kind":"subflow","path":"modules/shared.flow.yml"}},"flow":{"name":"Calls","steps":[
        {"id":"first","kind":"subflow","module":"shared","bindings":{"value":{"literal":7}}},
        {"id":"second","kind":"subflow","module":"shared","bindings":{"value":{"literal":9}}}],
        "outputs":[{"name":"first","value":{"step":"first","output":"result"}},{"name":"second","value":{"step":"second","output":"result"}}]}})
}
fn memory(module: Value) -> Memory {
    Memory(BTreeMap::from([(
        "modules/shared.flow.yml".into(),
        module.to_string(),
    )]))
}
fn compile(value: &Value, modules: &dyn ModuleResolver) -> Result<m::CompiledFlow, m::FlowProblem> {
    m::parse_document(&value.to_string())?.compile_with_resolver(
        &Default::default(),
        modules,
        Some("entry.flow.yml"),
        Default::default(),
    )
}
#[cfg(feature = "http")]
struct NoIo;
#[cfg(feature = "http")]
impl postman_http::HttpTransport for NoIo {
    async fn execute(
        &self,
        _: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        panic!("pure modules cannot perform I/O")
    }
}
async fn run(plan: m::CompiledFlow, session: m::MultiSession) -> (k::RunReport, Vec<k::FlowEvent>) {
    #[cfg(feature = "http")]
    let mut stream = m::execute_document(plan, NoIo, session).unwrap();
    #[cfg(not(feature = "http"))]
    let mut stream = m::execute_document(plan, session).unwrap();
    let mut events = Vec::new();
    let mut report = None;
    while let Some(event) = stream.next().await {
        #[cfg(feature = "http")]
        let event = match event.unwrap() {
            m::MultiEvent::Kernel(event) => event,
            #[cfg(feature = "http")]
            m::MultiEvent::Http(_) => continue,
        };
        #[cfg(not(feature = "http"))]
        let m::MultiEvent::Kernel(event) = event.unwrap();
        {
            if let k::FlowEvent::FlowFinished { report: r } = &event {
                report = Some(r.clone());
            }
            events.push(event);
        }
    }
    (report.unwrap(), events)
}

#[tokio::test]
async fn repeated_typed_calls_are_isolated_snapshots_with_cleanup_and_source_identity() {
    let mut modules = memory(module());
    let plan = compile(&entry(), &modules).unwrap();
    assert!(plan.steps().contains_key("first::check"));
    assert!(plan.steps().contains_key("second::release"));
    let site = plan.steps()["second::check"].source.as_ref().unwrap();
    assert_eq!(site.file, "modules/shared.flow.yml");
    assert_eq!(site.field, "flow.steps[0]");
    assert_eq!(site.chain[0].field, "flow.steps[1]");
    modules.0.clear();
    let (report, events) = run(plan, Default::default()).await;
    assert_eq!(report.outcome, k::RunOutcome::Succeeded);
    assert_eq!(report.outputs["first"].to_json(), json!(7));
    assert_eq!(report.outputs["second"].to_json(), json!(9));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, k::FlowEvent::CleanupFinished { success: true, .. }))
            .count(),
        2
    );
}

#[test]
fn interfaces_and_scope_leaks_fail_with_relative_file_and_field_diagnostics() {
    let modules = memory(module());
    for (field, value, code) in [
        ("bindings", json!({}), "MissingArgument"),
        (
            "bindings",
            json!({"value":{"literal":1},"extra":"synthetic-secret"}),
            "UnknownArgument",
        ),
        (
            "bindings",
            json!({"value":"synthetic-secret"}),
            "SubflowType",
        ),
        ("module", json!("missing"), "UnknownModule"),
        (
            "resources",
            json!({"ambient":"db"}),
            if cfg!(feature = "sql") {
                "ModuleResources"
            } else {
                "DomainDisabled"
            },
        ),
    ] {
        let mut source = entry();
        source["flow"]["steps"][0][field] = value;
        let diagnostics = compile(&source, &modules).err().unwrap().diagnostics();
        assert!(
            diagnostics.iter().any(|d| d.code == code),
            "{diagnostics:?}"
        );
        assert!(diagnostics.iter().all(|d| d.location.source.is_some()));
        assert!(!format!("{diagnostics:?}").contains("synthetic-secret"));
    }
    for expression in [
        json!({"input":"ambient"}),
        json!({"step":"caller","output":"hidden"}),
        json!({"to_int":{"calc":"caller.hidden + 1"}}),
    ] {
        let mut body = module();
        body["flow"]["outputs"][0]["value"] = expression;
        let errors = compile(&entry(), &memory(body))
            .err()
            .unwrap()
            .diagnostics();
        assert!(
            errors
                .iter()
                .any(|d| matches!(d.code.as_str(), "UnknownInput" | "UnavailableOutput")),
            "{errors:?}"
        );
        assert!(errors
            .iter()
            .any(|d| d
                .location
                .source
                .as_ref()
                .is_some_and(|s| s.file == "modules/shared.flow.yml"
                    && s.field.starts_with("flow.outputs[0]"))));
    }
    let mut body = module();
    body["flow"]["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("type");
    assert_eq!(
        compile(&entry(), &memory(body))
            .err()
            .unwrap()
            .diagnostics()[0]
            .code,
        "ModuleTypeRequired"
    );
    let mut source = entry();
    source["flow"]["outputs"][0]["value"] = json!({"step":"first::check","output":"hidden"});
    assert!(compile(&source, &modules).is_err());
}

#[tokio::test]
async fn runtime_type_checks_and_nested_taint_survive_skipped_and_failed_calls() {
    let mut wrapper = module();
    wrapper["imports"] = json!({"child":{"kind":"subflow","path":"modules/child.flow.yml"}});
    wrapper["flow"]["steps"] = json!([{"id":"nested","kind":"subflow","module":"child","bindings":{"value":{"input":"value"}}}]);
    wrapper["flow"]["outputs"][0]["value"] = json!({"step":"nested","output":"result"});
    let mut modules = memory(wrapper);
    modules
        .0
        .insert("modules/child.flow.yml".into(), module().to_string());
    for (input, skip) in [
        (json!(4), false),
        (json!(4), true),
        (json!(-1), false),
        (json!("synthetic-secret"), false),
    ] {
        let mut source = entry();
        source["flow"]["inputs"] = json!([{"name":"arg","sensitive":true}]);
        let mut call = source["flow"]["steps"][0].clone();
        call["bindings"]["value"] = json!({"input":"arg"});
        if skip {
            call["when"] = json!({"eq":[{"literal":0},{"literal":1}]});
        }
        source["flow"]["steps"] = json!([{"id":"each","kind":"for_each","items":{"literal":[1]},"as":"item","max_iterations":1,"on_error":"continue","steps":[call],"exports":[{"name":"results","collect":{"step":"first","output":"result"}}]}]);
        source["flow"]["outputs"] = json!([{"name":"result","value":{"coalesce":[{"step":"each","output":"results"},"fallback"]}}]);
        let session = m::MultiSession {
            inputs: BTreeMap::from([("arg".into(), k::FlowValue::from_json(input.clone()))]),
            ..Default::default()
        };
        let (report, events) = run(compile(&source, &modules).unwrap(), session).await;
        assert!(report
            .outputs
            .get("result")
            .is_none_or(k::FlowValue::is_sensitive));
        assert!(!format!("{events:?}").contains("synthetic-secret"));
        if input.is_string() {
            assert!(report.failures.iter().any(|f| f.code == "SubflowType"));
        }
    }
}

#[test]
fn graph_limits_cycles_and_schema_round_trips_are_deterministic() {
    let modules = memory(module());
    let source = entry();
    for domains in [
        m::DomainSet::NONE,
        m::DomainSet::HTTP,
        m::DomainSet::SQL,
        m::DomainSet::ALL,
    ] {
        let doc = m::parse_document(&source.to_string()).unwrap();
        let yaml = m::write_document_yaml(&doc).unwrap();
        assert_eq!(
            m::write_document_yaml(&m::parse_document(&yaml).unwrap()).unwrap(),
            yaml
        );
        assert!(
            jsonschema::validator_for(&m::multi_flow_schema_json(domains))
                .unwrap()
                .is_valid(&source)
        );
        assert!(doc
            .compile_with_resolver(
                &m::CompileOptions {
                    domains,
                    ..Default::default()
                },
                &modules,
                Some("entry.flow.yml"),
                Default::default()
            )
            .is_ok());
    }
    for limits in [
        m::ModuleLimits {
            depth: 0,
            ..Default::default()
        },
        m::ModuleLimits {
            files: 1,
            ..Default::default()
        },
        m::ModuleLimits {
            source_bytes: 30,
            ..Default::default()
        },
        m::ModuleLimits {
            expanded_steps: 5,
            ..Default::default()
        },
    ] {
        let error = m::parse_document(&source.to_string())
            .unwrap()
            .compile_with_resolver(
                &Default::default(),
                &modules,
                Some("entry.flow.yml"),
                limits,
            )
            .err()
            .unwrap();
        assert!(
            error.diagnostics()[0].code.starts_with("Module")
                || error.diagnostics()[0].code == "StepLimitExceeded"
        );
    }
    let mut body = module();
    body["imports"] = json!({"cycle":{"kind":"subflow","path":"modules/shared.flow.yml"}});
    assert_eq!(
        compile(&source, &memory(body)).err().unwrap().diagnostics()[0].code,
        "ModuleCycle"
    );
    let mut body = module();
    body["imports"] = json!({"cycle":{"kind":"subflow","path":"entry.flow.yml"}});
    assert_eq!(
        compile(&source, &memory(body)).err().unwrap().diagnostics()[0].code,
        "ModuleCycle"
    );
    for path in [
        "../secret.flow.yml",
        "/secret.flow.yml",
        "a/../b.flow.yml",
        "./file.flow.yml",
        "C:/file.flow.yml",
        "a\\b.flow.yml",
        "a//b.flow.yml",
    ] {
        let mut source = entry();
        source["imports"]["shared"]["path"] = json!(path);
        assert_eq!(
            compile(&source, &modules).err().unwrap().diagnostics()[0].code,
            "ModulePath"
        );
    }
}

#[tokio::test]
async fn skipped_call_fallback_and_runtime_output_type_keep_taint() {
    let mut source = entry();
    source["flow"]["inputs"] = json!([{"name":"arg","sensitive":true,"default":5}]);
    source["flow"]["steps"].as_array_mut().unwrap().truncate(1);
    source["flow"]["steps"][0]["bindings"]["value"] = json!({"input":"arg"});
    source["flow"]["steps"][0]["when"] = json!({"eq":[{"literal":0},{"literal":1}]});
    source["flow"]["outputs"] = json!([{"name":"fallback","value":{"coalesce":[{"step":"first","output":"result"},"safe"]}}]);
    let (report, _) = run(
        compile(&source, &memory(module())).unwrap(),
        Default::default(),
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Succeeded);
    assert!(report.outputs["fallback"].is_sensitive());
    assert_eq!(report.outputs["fallback"].to_json(), json!("safe"));
    let mut source = entry();
    let mut body = module();
    body["flow"]["outputs"][0]["type"] = json!("string");
    body["flow"]["inputs"][0]["type"] = json!("object");
    body["flow"]["steps"][0]["condition"] = json!({"eq":[{"literal":1},{"literal":1}]});
    body["flow"]["outputs"][0]["value"] =
        json!({"get":{"value":{"input":"value"},"path":["dynamic"]}});
    source["flow"]["steps"][0]["bindings"]["value"] = json!({"literal":{"dynamic":7}});
    source["flow"]["steps"].as_array_mut().unwrap().truncate(1);
    source["flow"]["outputs"] = json!([]);
    let (report, events) = run(compile(&source, &memory(body)).unwrap(), Default::default()).await;
    assert_eq!(report.outcome, k::RunOutcome::Failed);
    assert_eq!(report.failures[0].code, "SubflowType");
    assert!(events
        .iter()
        .any(|e| matches!(e, k::FlowEvent::CleanupFinished { success: true, .. })));
    assert!(!events
        .iter()
        .any(|e| matches!(e, k::FlowEvent::OutputExported { step_id, .. } if step_id == "first")));
}

#[cfg(feature = "http")]
#[tokio::test]
async fn independent_flows_share_explicit_api_catalogs_without_ambient_apis() {
    use std::sync::{Arc, Mutex};
    struct Capture(Arc<Mutex<Vec<String>>>);
    impl postman_http::HttpTransport for Capture {
        async fn execute(
            &self,
            request: postman_http::request::Request,
            _: postman_http::request::RequestOptions,
        ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
            self.0.lock().unwrap().push(request.url);
            Ok(postman_http::HttpResponse::new(200, vec![], "{}".into()))
        }
    }
    let catalog = json!({"schema_version":2,"apis":{"fetch":{"parameters":["id"],"request":{"method":"GET","url":{"concat":["https://example.test/items/",{"to_string":{"input":"id"}}]}}}}});
    let mut modules = memory(module());
    modules
        .0
        .insert("apis/shared.apis.yml".into(), catalog.to_string());
    let calls = Arc::new(Mutex::new(Vec::new()));
    for id in [1, 2] {
        let source = json!({"schema_version":2,"imports":{"common":{"kind":"apis","path":"apis/shared.apis.yml"}},"flow":{"name":"Catalog caller","steps":[{"id":"read","kind":"http","api":"common::fetch","bindings":{"id":{"literal":id}}}]}});
        let plan = compile(&source, &modules).unwrap();
        let mut stream =
            m::execute_document(plan, Capture(calls.clone()), Default::default()).unwrap();
        while let Some(event) = stream.next().await {
            if let m::MultiEvent::Kernel(k::FlowEvent::FlowFinished { report }) = event.unwrap() {
                assert_eq!(report.outcome, k::RunOutcome::Succeeded);
            }
        }
        let mut duplicate = source.clone();
        duplicate["apis"] = json!({"common::fetch":catalog["apis"]["fetch"]});
        assert_eq!(
            compile(&duplicate, &modules).err().unwrap().diagnostics()[0].code,
            "DuplicateName"
        );
    }
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "https://example.test/items/1",
            "https://example.test/items/2"
        ]
    );
    let mut body = module();
    body["flow"]["steps"] =
        json!([{"id":"read","kind":"http","api":"fetch","bindings":{"id":{"literal":1}}}]);
    modules
        .0
        .insert("modules/shared.flow.yml".into(), body.to_string());
    let mut source = entry();
    source["apis"] = catalog["apis"].clone();
    assert_eq!(
        compile(&source, &modules).err().unwrap().diagnostics()[0].code,
        "UnknownApi"
    );
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn datasource_permissions_and_transaction_ownership_do_not_cross_calls() {
    use postman_flow::sql;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE items (id INTEGER)").unwrap();
    let mut body = module();
    body["datasources"] = json!({"store":{"dialect":"sqlite"}});
    body["flow"]["steps"] = json!([{"id":"read","kind":"sql","datasource":"store","dialect":"sqlite","sql":"SELECT :value", "params":{"value":{"input":"value"}}}]);
    body["flow"]["outputs"][0]["value"] = json!({"step":"read","output":"scalar"});
    let mut source = entry();
    source["datasources"] = json!({"db":{"dialect":"sqlite"}});
    for call in source["flow"]["steps"].as_array_mut().unwrap() {
        call["resources"] = json!({"store":"db"});
    }
    let runtime = sql::SqlRuntime::new(BTreeMap::from([(
        "db".into(),
        sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::default()),
    )]));
    let (report, _) = run(
        compile(&source, &memory(body.clone())).unwrap(),
        m::MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Succeeded);
    assert_eq!(report.outputs["first"].to_json(), json!(7));
    let mut denied = body.clone();
    denied["datasources"]["store"]["write_policy"] =
        json!({"insert":true,"table_allowlist":["items"]});
    assert_eq!(
        compile(&source, &memory(denied))
            .err()
            .unwrap()
            .diagnostics()[0]
            .code,
        "ModuleResourcePolicy"
    );
    body["flow"]["steps"] = json!([{"id":"close","kind":"sql_transaction","datasource":"store","dialect":"sqlite","transaction":"owned","action":"commit"}]);
    body["flow"]["outputs"] = json!([]);
    source["flow"]["steps"] = json!([
        {"id":"begin","kind":"sql_transaction","datasource":"db","dialect":"sqlite","transaction":"owned","action":"begin"},
        {"id":"call","kind":"subflow","module":"shared","bindings":{"value":{"literal":1}},"resources":{"store":"db"}}]);
    source["flow"]["outputs"] = json!([]);
    source["flow"]["finally"] = json!({"steps":[{"id":"rollback","kind":"sql_transaction","datasource":"db","dialect":"sqlite","transaction":"owned","action":"rollback"}]});
    let runtime = sql::SqlRuntime::new(BTreeMap::from([(
        "db".into(),
        sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::default()),
    )]));
    let (report, events) = run(
        compile(&source, &memory(body)).unwrap(),
        m::MultiSession {
            sql: Some(runtime),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Failed);
    assert!(report
        .failures
        .iter()
        .any(|f| f.failed_step == "call::close" && f.code == "SqlTransaction"));
    assert!(events.iter().any(|e| matches!(e, k::FlowEvent::CleanupFinished { step_id, success: true, .. } if step_id == "$flow")));
}

#[cfg(unix)]
#[test]
fn descriptor_relative_reads_reject_symlinks_and_resist_root_and_ancestor_replacement() {
    use std::{
        fs,
        os::unix::fs::symlink,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
    };
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("value.flow.yml"), "outside").unwrap();
    fs::create_dir(root.path().join("modules")).unwrap();
    fs::write(root.path().join("modules/value.flow.yml"), "inside").unwrap();
    symlink(
        outside.path().join("value.flow.yml"),
        root.path().join("file.flow.yml"),
    )
    .unwrap();
    symlink(outside.path(), root.path().join("link")).unwrap();
    let resolver = m::ModuleWorkspace::new(root.path()).unwrap();
    assert!(resolver.read_module("file.flow.yml").is_err());
    assert!(resolver.read_module("link/value.flow.yml").is_err());
    let stop = Arc::new(AtomicBool::new(false));
    let attacker = {
        let stop = stop.clone();
        let root = root.path().to_owned();
        let outside = outside.path().to_owned();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                fs::rename(root.join("modules"), root.join("held")).unwrap();
                symlink(&outside, root.join("modules")).unwrap();
                fs::remove_file(root.join("modules")).unwrap();
                fs::rename(root.join("held"), root.join("modules")).unwrap();
            }
        })
    };
    for _ in 0..1000 {
        if let Ok(value) = resolver.read_module("modules/value.flow.yml") {
            assert_eq!(value, "inside");
        }
    }
    stop.store(true, Ordering::Relaxed);
    attacker.join().unwrap();
    let container = tempfile::tempdir().unwrap();
    let moved = container.path().join("pinned");
    fs::rename(root.path(), &moved).unwrap();
    symlink(outside.path(), root.path()).unwrap();
    assert_eq!(
        resolver.read_module("modules/value.flow.yml").unwrap(),
        "inside"
    );
    fs::remove_file(root.path()).unwrap();
    fs::rename(moved, root.path()).unwrap();
}

#[cfg(feature = "http")]
#[test]
fn disabled_catalogs_in_subflows_cannot_bypass_the_selected_domains() {
    let mut body = module();
    body["apis"] = json!({});
    let error = m::parse_document(&entry().to_string())
        .unwrap()
        .compile_with_resolver(
            &m::CompileOptions {
                domains: m::DomainSet::NONE,
                ..Default::default()
            },
            &memory(body),
            Some("entry.flow.yml"),
            Default::default(),
        )
        .err()
        .unwrap();
    assert_eq!(error.diagnostics()[0].code, "DomainDisabled");
    assert_eq!(
        error.diagnostics()[0]
            .location
            .source
            .as_ref()
            .unwrap()
            .file,
        "modules/shared.flow.yml"
    );
}

#[test]
fn typed_parameter_to_export_mismatches_are_rejected_statically() {
    let mut body = module();
    body["flow"]["outputs"][0]["type"] = json!("string");
    assert_eq!(
        compile(&entry(), &memory(body))
            .err()
            .unwrap()
            .diagnostics()[0]
            .code,
        "SubflowType"
    );
}

#[test]
fn unused_imported_definitions_are_checked_before_execution() {
    let mut source = entry();
    source["flow"]["steps"] =
        json!([{"kind":"assert","id":"pass","condition":{"eq":[{"literal":1},{"literal":1}]}}]);
    source["flow"]["outputs"] = json!([]);
    let mut body = module();
    body["flow"]["steps"][0]["condition"] = json!({"eq":[{"input":"undeclared"},{"literal":1}]});
    let error = compile(&source, &memory(body)).err().unwrap();
    let diagnostic = &error.diagnostics()[0];
    assert_eq!(diagnostic.code, "UnknownInput");
    assert_eq!(
        diagnostic.location.source.as_ref().unwrap().file,
        "modules/shared.flow.yml"
    );
    assert_eq!(
        diagnostic.location.source.as_ref().unwrap().chain[0].field,
        "imports.shared"
    );
}

#[tokio::test]
async fn subflow_preconditions_and_known_assertions_keep_local_scope_and_qualified_results() {
    let mut body = module();
    body["flow"]["steps"][0]["precondition"] = json!({"condition":{"gte":[{"input":"value"},{"literal":8}]},"reason":"Required local sample"});
    let (report, _) = run(
        compile(&entry(), &memory(body)).unwrap(),
        Default::default(),
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Blocked);
    assert!(report.outputs.is_empty() && report.failures.is_empty());
    let outcomes = report.outcomes.unwrap();
    assert_eq!(outcomes.counts.blocked, 2);
    assert!(outcomes.steps.iter().any(|s| s.step_id == "first::check"
        && s.outcome == k::StepClassificationKind::SkippedPrecondition));
    let mut body = module();
    body["flow"]["steps"][0]["condition"] = json!({"lt":[{"input":"value"},{"literal":0}]});
    body["flow"]["steps"][0]["known_issue"] = json!({"reference":"#123","reason":"Tracked local contract","expected":{"code":"AssertionFailed","assertions":["condition"]}});
    let (report, _) = run(
        compile(&entry(), &memory(body)).unwrap(),
        Default::default(),
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Succeeded);
    assert_eq!(report.outcomes.unwrap().counts.xfail, 2);
    assert_eq!(report.outputs["second"].to_json(), json!(9));
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn delimiter_names_cannot_access_or_close_a_callers_transaction() {
    use postman_flow::sql;
    for action in ["query", "begin", "commit", "rollback"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE items (id INTEGER)").unwrap();
        let policy = json!({"insert":true,"table_allowlist":["items"]});
        let mut body = module();
        body["datasources"] = json!({"store":{"dialect":"sqlite","write_policy":policy}});
        let operation = if action == "query" {
            json!({"id":"operation","kind":"sql","datasource":"store","dialect":"sqlite","transaction":"owned","mode":"write","sql":"INSERT INTO items VALUES (2)"})
        } else {
            json!({"id":"operation","kind":"sql_transaction","datasource":"store","dialect":"sqlite","transaction":"owned","mode":if action == "begin" { "write" } else { "read_only" },"action":action})
        };
        body["flow"]["steps"] = json!([operation]);
        body["flow"]["outputs"] = json!([]);
        let source = json!({"schema_version":2,
        "imports":{"shared":{"kind":"subflow","path":"modules/shared.flow.yml"}},
        "datasources":{"db":{"dialect":"sqlite","write_policy":policy}},
        "flow":{"name":"Transaction ownership","steps":[
            {"id":"begin","kind":"sql_transaction","datasource":"db","dialect":"sqlite","transaction":"call::owned","mode":"write","action":"begin"},
            {"id":"pending","kind":"sql","datasource":"db","dialect":"sqlite","transaction":"call::owned","mode":"write","sql":"INSERT INTO items VALUES (1)"},
            {"id":"call","kind":"subflow","module":"shared","bindings":{"value":{"literal":1}},"resources":{"store":"db"}}
        ],"finally":{"steps":[
            {"id":"rollback","kind":"sql_transaction","datasource":"db","dialect":"sqlite","transaction":"call::owned","action":"rollback"}
        ]}}});
        let runtime = sql::SqlRuntime::new(BTreeMap::from([(
            "db".into(),
            sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["items"])),
        )]));
        let (report, events) = run(
            compile(&source, &memory(body)).unwrap(),
            m::MultiSession {
                sql: Some(runtime),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(report.outcome, k::RunOutcome::Failed, "{action}");
        assert!(
            report
                .failures
                .iter()
                .any(|f| f.failed_step == "call::operation" && f.code == "SqlTransaction"),
            "{action}"
        );
        assert!(events.iter().any(|e| matches!(e, k::FlowEvent::CleanupFinished {step_id, success:true, ..} if step_id == "$flow")), "{action}");
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0,
            "{action}"
        );
    }
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn colliding_display_names_allow_independent_transactions_on_distinct_resources() {
    use postman_flow::sql;
    let dir = tempfile::tempdir().unwrap();
    let mut profiles = BTreeMap::new();
    let mut databases = Vec::new();
    for name in ["caller", "callee"] {
        let path = dir.path().join(format!("{name}.sqlite"));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE items (id INTEGER)").unwrap();
        profiles.insert(
            name.into(),
            sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["items"])),
        );
        databases.push(db);
    }
    let catalog =
        json!({"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["items"]}});
    let body = json!({"schema_version":2,"datasources":{"store":catalog},"flow":{"name":"Independent transaction","steps":[
        {"id":"begin","kind":"sql_transaction","datasource":"store","dialect":"sqlite","transaction":"owned","mode":"write","action":"begin"},
        {"id":"insert","kind":"sql","datasource":"store","dialect":"sqlite","transaction":"owned","mode":"write","sql":"INSERT INTO items VALUES (2)"},
        {"id":"commit","kind":"sql_transaction","datasource":"store","dialect":"sqlite","transaction":"owned","action":"commit"}
    ]}});
    let source = json!({"schema_version":2,"imports":{"shared":{"kind":"subflow","path":"modules/shared.flow.yml"}},"datasources":{"caller":catalog,"callee":catalog},"flow":{"name":"Separate ownership","steps":[
        {"id":"begin","kind":"sql_transaction","datasource":"caller","dialect":"sqlite","transaction":"call::owned","mode":"write","action":"begin"},
        {"id":"insert","kind":"sql","datasource":"caller","dialect":"sqlite","transaction":"call::owned","mode":"write","sql":"INSERT INTO items VALUES (1)"},
        {"id":"call","kind":"subflow","module":"shared","resources":{"store":"callee"}}
    ],"finally":{"steps":[{"id":"rollback","kind":"sql_transaction","datasource":"caller","dialect":"sqlite","transaction":"call::owned","action":"rollback"}]}}});
    let (report, _) = run(
        compile(&source, &memory(body)).unwrap(),
        m::MultiSession {
            sql: Some(sql::SqlRuntime::new(profiles)),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(report.outcome, k::RunOutcome::Succeeded);
    for (db, expected) in databases.iter().zip([0, 1]) {
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            expected
        );
    }
}
