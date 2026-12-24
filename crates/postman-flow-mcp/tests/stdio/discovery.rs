use super::{fs, json, Command, Host, Value};
use std::{collections::BTreeSet, path::Path};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"));
    cmd.arg("--root").arg(root);
    cmd
}

fn tool_error(host: &mut Host, name: &str, args: Value) -> String {
    let reply = host.call("tools/call", json!({"name":name,"arguments":args}));
    assert_eq!(reply["isError"], true, "{reply}");
    reply["content"][0]["text"].as_str().unwrap().to_owned()
}

fn contains(list: &Value, item: &str) -> bool {
    list.as_array().unwrap().iter().any(|v| v == item)
}

fn check_legacy_examples(host: &mut Host, legacy: &Value) {
    // Independent expectations for the pre-index response. Both tools use the
    // same catalog, so comparing their results alone would miss shared drift.
    let expected = [
        (
            "minimal",
            "Extract and reuse an HTTP response value",
            "httpbingo-minimal",
            "generate-correlation-id",
        ),
        (
            "api_catalog",
            "Declare and call reusable v1 API definitions",
            "httpbingo-catalog",
            "seed",
        ),
        (
            "bounded_loops",
            "Iterate over a collection and poll an endpoint",
            "HTTPBingo bounded loop patterns",
            "collect-items",
        ),
        (
            "http_status",
            "Check an HTTP response in v2",
            "Status",
            "check",
        ),
        (
            "sql_scalar",
            "Read a scalar from a named SQLite profile",
            "Scalar",
            "read",
        ),
        (
            "iteration_outcome",
            "Inspect kernel iteration state",
            "Outcome",
            "state",
        ),
        (
            "api_db_verification",
            "Verify an HTTP registration against persisted account data",
            "Verify account registration",
            "register",
        ),
        (
            "binance_price_monitor",
            "Record spot prices and conditionally notify over HTTP",
            "Record one spot-price sample",
            "capture",
        ),
        (
            "controlled_batch_renewal",
            "Renew grants and record per-item outcomes",
            "Reconcile renewal grants",
            "roster",
        ),
    ];
    let original = legacy["examples"].as_array().unwrap();
    assert_eq!(original.len(), expected.len());
    for (old, (id, description, name, first_step)) in original.iter().zip(expected) {
        assert_eq!(old.as_object().unwrap().len(), 4, "{id}");
        assert_eq!(old["name"], id);
        assert_eq!(old["description"], description, "{id}");
        assert_eq!(old["flow_name"], name, "{id}");
        assert_eq!(old["document"]["flow"]["name"], name, "{id}");
        assert_eq!(
            old["document"]["flow"]["steps"][0]["id"], first_step,
            "{id}"
        );
        let current = host.tool("get_flow_example", json!({"id":old["name"]}));
        for field in ["description", "flow_name", "document"] {
            assert_eq!(old[field], current[field], "{}.{field}", old["name"]);
        }
    }
}

#[test]
fn focused_help_and_index_are_compact_and_keep_the_legacy_contract() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(root.path()));
    let legacy = host.call("tools/call", json!({"name":"list_flow_examples"}));
    let legacy = &legacy["structuredContent"];
    assert_eq!(host.tool("list_flow_examples", json!({})), *legacy);
    check_legacy_examples(&mut host, legacy);

    let reference = host.call("tools/call", json!({"name":"get_dsl_reference"}));
    let text = reference["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("named or positional"));
    let full_size = text.len();
    let discovery = host.call("tools/call", json!({"name":"get_dsl_help"}));
    let discovery = &discovery["structuredContent"];
    assert_eq!(discovery["schema_version"], 2);
    let keys: BTreeSet<_> = discovery["topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "references",
            "scope",
            "calc",
            "loop_exports",
            "includes",
            "get",
            "merge",
            "map",
            "filter",
            "iteration_outcome",
            "api_bindings",
            "assertions",
            "sql_parameters",
            "transactions"
        ])
    );
    let index = host.tool("list_flow_examples", json!({"index":true}));
    assert!(index.to_string().len() < legacy.to_string().len());
    let entries = index["examples"].as_array().unwrap();
    assert_eq!(entries.len(), 14);
    for e in entries {
        assert!(e.get("document").is_none() && e.get("files").is_none());
        assert!(contains(&e["run_requirements"], "enable_execution"));
    }
    let monitor = entries
        .iter()
        .find(|e| e["id"] == "binance_price_monitor")
        .unwrap();
    assert_eq!(monitor["required_inputs"], json!(["bark_url"]));
    for setup in ["configure_profiles", "supply_inputs", "provision_tables"] {
        assert!(contains(&monitor["run_requirements"], setup));
    }
    let help = host.tool("get_dsl_help", json!({"topic":"filter"}));
    let topic = &help["topic"];
    assert!(contains(&topic["required_fields"], "max_items"));
    let summary = topic["summary"].as_str().unwrap();
    assert!(summary.contains("outer scope") && summary.contains("Only where"));
    let id = &topic["example_ids"][0];
    assert_eq!(id, "json_transform");
    let cart = host.tool("get_flow_example", json!({"id":id}));
    assert_eq!(
        cart["document"]["flow"]["name"],
        "Filter a cart and map order items"
    );
    assert!(contains(&cart["run_requirements"], "allowlisted_target"));
    assert_eq!(
        contains(&cart["run_requirements"], "http_client"),
        !cfg!(feature = "http-client")
    );
    assert!(contains(&cart["run_requirements"], "service_fixture"));
    assert!(cart.get("files").is_none() && cart.get("entry_path").is_none());
    assert!(!cart.to_string().contains("sqlite_code"));
    for response in [&cart, &help, &index, discovery] {
        assert!(response.to_string().len() < full_size / 4);
    }
    for key in ["map", "filter"] {
        assert!(contains(&cart["topics"], key));
        let back = host.tool(
            "get_dsl_help",
            json!({"topic":key,"schema_version":cart["schema_version"],"domains":cart["domains"]}),
        );
        assert!(contains(&back["topic"]["example_ids"], "json_transform"));
        let search = host.tool("list_flow_examples", json!({"query":key}));
        assert!(search["examples"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == *id));
    }
    host.finish();
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn sqlite_search_and_fetch_preserve_a_text_code_without_running_during_discovery() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("policy.yml");
    fs::write(
        &policy,
        "domains: [sql]\ndatasources: {demo: {dialect: sqlite, path: code.sqlite}}",
    )
    .unwrap();
    let mut host = Host::start(
        command(&root)
            .args(["--enable-run", "--policy"])
            .arg(policy),
    );
    let index = host.tool("list_flow_examples", json!({"query":"sQLiTe"}));
    let entries = index["examples"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], "sqlite_code");
    assert_eq!(entries[0]["required_profiles"], json!(["demo"]));
    let code = host.tool("get_flow_example", json!({"id":entries[0]["id"]}));
    assert_eq!(code["run_requirements"], json!([]));
    assert!(!temp.path().join("code.sqlite").exists());
    let result = host.tool(
        "run_flow",
        json!({"document":code["document"],"inputs":{"code":"00123"}}),
    );
    assert_eq!(result["outcome"], "succeeded", "{result}");
    assert_eq!(result["outputs"]["code"], "00123");
    host.finish();
}

#[test]
fn split_example_is_self_contained_and_resolves_nested_includes() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(command(root.path()).arg("--allow-source-read"));
    let example = host.tool("get_flow_example", json!({"id":"includes"}));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    let files = example["files"].as_object().unwrap();
    assert!(files.len() <= 5);
    assert!(
        files
            .values()
            .map(|v| v.as_str().unwrap().len())
            .sum::<usize>()
            <= 64 * 1024
    );
    assert!(files["a.yml"]
        .as_str()
        .unwrap()
        .contains("includes: common.yml"));
    for (path, text) in files {
        assert!(Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))));
        fs::write(root.path().join(path), text.as_str().unwrap()).unwrap();
    }
    let merged = host.tool("validate_flow", json!({"path":example["entry_path"]}));
    let flat = host.tool("validate_flow", json!({"document":example["document"]}));
    assert_eq!(merged["valid"], true, "{merged}");
    assert_eq!(merged["summary"]["steps"][3]["id"], "again_state");
    assert_eq!(merged["canonical_yaml"], flat["canonical_yaml"]);
    host.finish();
}

// Traverse both directions with the same version and domains, including every
// topic without a matching example and every example with several topics.
fn check_links(host: &mut Host, scope: Value) -> BTreeSet<String> {
    let discovery = host.tool("get_dsl_help", scope.clone());
    let topics = discovery["topics"].as_array().unwrap();
    let keys: BTreeSet<_> = topics.iter().map(|t| t["key"].as_str().unwrap()).collect();
    assert_eq!(keys.len(), topics.len());
    let index = host.tool("list_flow_examples", scope.clone());
    let mut from_help = BTreeSet::new();
    for key in &keys {
        let mut args = scope.clone();
        args["topic"] = json!(key);
        let detail = host.tool("get_dsl_help", args);
        let topic = &detail["topic"];
        assert_eq!(topic["key"], *key);
        for related in topic["related_topics"].as_array().unwrap() {
            assert!(
                keys.contains(related.as_str().unwrap()),
                "{key} -> {related}"
            );
        }
        for id in topic["example_ids"].as_array().unwrap() {
            assert!(from_help.insert((*key, id.as_str().unwrap().to_owned())));
        }
    }
    let mut from_examples = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for entry in index["examples"].as_array().unwrap() {
        let id = entry["id"].as_str().unwrap();
        assert!(ids.insert(id.to_owned()));
        let mut args = scope.clone();
        args["id"] = json!(id);
        let fetched = host.tool("get_flow_example", args);
        for (k, v) in entry.as_object().unwrap() {
            assert_eq!(&fetched[k], v, "{id}.{k}");
        }
        assert_eq!(fetched["schema_version"], scope["schema_version"]);
        let validation = host.tool("validate_flow", json!({"document":fetched["document"]}));
        assert_eq!(validation["valid"], true, "{id}: {validation}");
        for topic in entry["topics"].as_array().unwrap() {
            assert!(from_examples.insert((topic.as_str().unwrap(), id.to_owned())));
        }
    }
    assert_eq!(from_help, from_examples, "scope {scope}");
    ids
}

#[test]
fn all_links_resolve_with_version_domain_catalog_and_step_limits() {
    let temp = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(temp.path()));
    let v1 = check_links(&mut host, json!({"schema_version":1}));
    assert_eq!(v1.len(), 3);
    let v2 = check_links(&mut host, json!({"schema_version":2}));
    assert_eq!(v2.len(), 11);
    let kernel = check_links(&mut host, json!({"schema_version":2,"domains":[]}));
    assert_eq!(
        kernel,
        BTreeSet::from(["iteration_outcome".into(), "includes".into()])
    );
    for domain in ["http", "sql"] {
        let subset = check_links(&mut host, json!({"schema_version":2,"domains":[domain]}));
        assert!(kernel.is_subset(&subset));
        assert!(!subset.contains("api_db_verification"));
    }
    let err = tool_error(
        &mut host,
        "get_dsl_help",
        json!({"topic":"filter","schema_version":1}),
    );
    assert!(err.contains("scope") && !err.contains("filter"));
    let err = tool_error(
        &mut host,
        "get_flow_example",
        json!({"id":"json_transform","schema_version":1}),
    );
    assert!(err.contains("minimal") && !err.contains("json_transform"));
    let err = tool_error(
        &mut host,
        "get_flow_example",
        json!({"id":"missing","domains":["sql"]}),
    );
    assert!(err.contains("sqlite_code") && !err.contains("json_transform"));
    host.finish();

    let catalog = temp.path().join("catalog.yml");
    fs::write(&catalog, "datasources: {db: {dialect: sqlite}}").unwrap();
    let mut restricted = Host::start(command(temp.path()).args(["--datasources"]).arg(&catalog));
    let allowed = check_links(&mut restricted, json!({"schema_version":2}));
    assert!(allowed.contains("sql_scalar") && !allowed.contains("sqlite_code"));
    let err = tool_error(
        &mut restricted,
        "get_flow_example",
        json!({"id":"sqlite_code"}),
    );
    assert!(err.contains("sql_scalar") && !err.contains("sqlite_code"));
    restricted.finish();

    let mut small =
        Host::start(command(temp.path()).args(["--domains", "http", "--max-steps", "1"]));
    assert!(check_links(&mut small, json!({"schema_version":1})).is_empty());
    let err = tool_error(
        &mut small,
        "get_flow_example",
        json!({"schema_version":1,"id":"minimal"}),
    );
    assert!(err.contains("get_capabilities") && err.contains("get_dsl_help"));
    let allowed = check_links(&mut small, json!({"schema_version":2}));
    assert_eq!(
        allowed,
        BTreeSet::from(["iteration_outcome".into(), "http_status".into()])
    );
    for id in ["json_transform", "includes", "api_db_verification"] {
        let err = tool_error(&mut small, "get_flow_example", json!({"id":id}));
        assert!(err.contains("http_status") && !err.contains(id));
    }
    let err = tool_error(&mut small, "get_dsl_help", json!({"topic":"unknown"}));
    assert!(err.contains("filter") && !err.contains("transactions"));
    for tool in ["get_dsl_help", "list_flow_examples", "get_flow_example"] {
        let mut args = json!({"domains":["sql"]});
        if tool == "get_flow_example" {
            args["id"] = json!("iteration_outcome");
        }
        assert!(tool_error(&mut small, tool, args).contains("disabled"));
    }
    small.finish();
}
