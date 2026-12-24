use super::*;
use std::path::Path;

pub(super) fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"));
    cmd.arg("--root").arg(root);
    cmd
}

pub(super) fn metadata(host: &mut Host, tool: &str, args: Value) -> Value {
    let mut reply = host.call("tools/call", json!({"name":tool,"arguments":args}));
    assert!(
        !reply.to_string().contains("CANARY"),
        "{tool} disclosed source data"
    );
    assert_eq!(reply["isError"], false, "{reply}");
    reply["structuredContent"].take()
}

pub(super) fn denied(host: &mut Host, tool: &str, args: Value) {
    let reply = host.call("tools/call", json!({"name":tool,"arguments":args}));
    assert_eq!(reply["isError"], true, "{reply}");
    assert!(!reply.to_string().contains("CANARY"));
}

const FLOW: &str = r#"# CANARY_COMMENT
schema_version: 2
flow:
  name: Weekly Inventory
  inputs: [{name: note, default: CANARY_LITERAL}]
  steps: [{id: state, kind: iteration_outcome}]
"#;

#[test]
fn mixed_pages_search_and_original_source_require_explicit_permission() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("suite")).unwrap();
    let original = FLOW.replace('\n', "\r\n");
    fs::write(root.path().join("suite/b.flow.yaml"), &original).unwrap();
    fs::write(
        root.path().join("suite/a.http.yml"),
        json!({"schema_version":1,"flow":{
        "name":"Legacy","steps":[{"id":"get","request":{"kind":"http","method":"GET",
            "url":{"literal":"https://example.invalid/CANARY"}}}]}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.path().join("broken.flow.yml"),
        "schema_version: 2\nflow: {name: Repair, steps: CANARY_BAD}\n",
    )
    .unwrap();
    fs::write(root.path().join("unrelated.yml"), FLOW).unwrap();
    for enabled in [false, true] {
        let mut cmd = command(root.path());
        if enabled {
            cmd.arg("--allow-source-read");
        }
        let mut host = Host::start(&mut cmd);
        let caps = metadata(&mut host, "get_capabilities", json!({}));
        assert_eq!(caps["source_read_enabled"], enabled);
        assert_eq!(caps["execution_enabled"], false);
        let tools = host.call("tools/list", json!({}));
        for name in ["list_flows", "read_flow"] {
            let tool = tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["annotations"]["openWorldHint"], false);
        }
        let page = metadata(&mut host, "list_flows", json!({"limit":2}));
        assert_eq!(page, metadata(&mut host, "list_flows", json!({"limit":2})));
        assert_eq!(page["flows"][0]["path"], "broken.flow.yml");
        assert_eq!(page["flows"][0]["valid"], false);
        assert_eq!(page["flows"][0]["schema_version"], 2);
        assert_eq!(page["flows"][0]["flow_name"], "Repair");
        let bad = metadata(
            &mut host,
            "read_flow",
            json!({"path":page["flows"][0]["path"]}),
        );
        assert_eq!(bad["valid"], false);
        assert_eq!(bad["diagnostics"][0]["location"]["file"], "broken.flow.yml");
        assert_eq!(page["flows"][1]["path"], "suite/a.http.yml");
        assert_eq!(page["flows"][1]["schema_version"], 1);
        assert_eq!(page["flows"][1]["domains"], json!(["http"]));
        assert_eq!(page["flows"][1]["valid"], true);
        let next = metadata(
            &mut host,
            "list_flows",
            json!({"limit":2,"offset":page["next_offset"]}),
        );
        assert_eq!(next["flows"].as_array().unwrap().len(), 1);
        assert!(next["next_offset"].is_null());
        let path = "suite/b.flow.yaml";
        assert_eq!(next["flows"][0]["path"], path);
        for query in ["INVENTORY", "Suite/B"] {
            let found = metadata(
                &mut host,
                "list_flows",
                json!({"query":query,"directory":"suite"}),
            );
            assert_eq!(found["flows"], next["flows"]);
        }
        let info = metadata(&mut host, "read_flow", json!({"path":path}));
        assert_eq!(info["valid"], true);
        assert!(info.get("source_yaml").is_none() && info.get("merged_yaml").is_none());
        let args = json!({"path":path,"include_source":true});
        if enabled {
            let full = host.tool("read_flow", args);
            assert_eq!(full["source_yaml"], original);
            assert_eq!(full["revision"], info["revision"]);
            assert_eq!(
                full["merged_yaml"],
                host.tool("validate_flow", json!({"path":path}))["canonical_yaml"]
            );
            assert!(!full["merged_yaml"]
                .as_str()
                .unwrap()
                .contains("CANARY_COMMENT"));
            assert!(full["merged_yaml"]
                .as_str()
                .unwrap()
                .contains("CANARY_LITERAL"));
            metadata(&mut host, "read_flow", json!({"path":path}));
        } else {
            denied(&mut host, "read_flow", args);
            let checked = metadata(&mut host, "validate_flow", json!({"path":path}));
            assert!(checked["canonical_yaml"].is_null());
        }
        host.finish();
        assert_eq!(
            fs::read_to_string(root.path().join(path)).unwrap(),
            original
        );
    }
}

#[test]
fn split_graph_keeps_every_use_and_revisions_track_only_loaded_bytes() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(command(root.path()).arg("--allow-source-read"));
    let example = host.tool("get_flow_example", json!({"id":"includes"}));
    for (path, text) in example["files"].as_object().unwrap() {
        fs::write(root.path().join(path), text.as_str().unwrap()).unwrap();
    }
    let entry = &example["entry_path"];
    let read =
        |host: &mut Host| host.tool("read_flow", json!({"path":entry,"include_source":true}));
    let original = read(&mut host);
    let checked = host.tool("validate_flow", json!({"path":entry}));
    assert_eq!(original["merged_yaml"], checked["canonical_yaml"]);
    assert!(original["source_yaml"]
        .as_str()
        .unwrap()
        .contains("prefix: again"));
    let uses: Vec<_> = original["includes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["path"] == "steps.yml")
        .collect();
    assert_eq!(uses.len(), 2);
    assert!(uses[0]["prefix"].is_null());
    assert_eq!(uses[1]["prefix"], "again");
    assert_eq!(uses[0]["location"]["field"], "flow.steps[0]");
    assert_eq!(uses[1]["location"]["field"], "flow.steps[1]");
    assert_eq!(
        original["includes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["path"] == "common.yml")
            .count(),
        3
    );
    for (index, id) in [(2, "state"), (3, "again_state")] {
        assert_eq!(
            original["locations"][index],
            json!({
                "field":format!("flow.steps[{index}]"),"step_id":id,"file":"steps.yml","source_field":"flow.steps[0]"
            })
        );
    }
    fs::write(root.path().join("other.yml"), "CANARY").unwrap();
    assert_eq!(original["revision"], read(&mut host)["revision"]);
    denied(
        &mut host,
        "read_flow",
        json!({"path":entry,"fragment":"other.yml","include_source":true}),
    );
    let changed = format!(
        "# CANARY_COMMENT\n{}",
        example["files"]["steps.yml"].as_str().unwrap()
    );
    fs::write(root.path().join("steps.yml"), &changed).unwrap();
    let after = metadata(&mut host, "read_flow", json!({"path":entry}));
    assert_ne!(after["revision"], original["revision"]);
    assert_eq!(after["source_revision"], original["source_revision"]);
    let part = host.tool(
        "read_flow",
        json!({"path":entry,"fragment":"steps.yml","include_source":true}),
    );
    assert_eq!(part["revision"], after["revision"]);
    assert_eq!(part["source_yaml"], changed);
    assert_eq!(part["merged_yaml"], original["merged_yaml"]);
    fs::write(root.path().join("steps.yml"), "flow: [CANARY_PRIVATE\n").unwrap();
    let broken = metadata(
        &mut host,
        "read_flow",
        json!({"path":entry,"fragment":"steps.yml"}),
    );
    assert_eq!(broken["valid"], false);
    assert_eq!(broken["diagnostics"][0]["location"]["file"], "steps.yml");
    assert!(broken["diagnostics"][0]["location"]["line"].is_number());
    fs::remove_file(root.path().join("steps.yml")).unwrap();
    let missing = metadata(&mut host, "read_flow", json!({"path":entry}));
    assert_eq!(missing["diagnostics"][0]["code"], "IncludeRead");
    assert_eq!(missing["diagnostics"][0]["location"]["file"], *entry);
    assert_eq!(
        missing["diagnostics"][0]["location"]["field"],
        "flow.steps[0]"
    );
    host.finish();
}

#[test]
fn path_checks_unavailable_entries_and_truncated_queries_are_bounded() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("hidden.flow.yml"), FLOW).unwrap();
    fs::write(root.path().join("plain.yml"), FLOW).unwrap();
    fs::write(root.path().join("bad.flow.yml"), [0xff]).unwrap();
    fs::File::create(root.path().join("huge.flow.yml"))
        .unwrap()
        .set_len(2 * 1024 * 1024 + 1)
        .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("hidden.flow.yml"),
            root.path().join("linked.flow.yml"),
        )
        .unwrap();
    }
    let mut host = Host::start(command(root.path()).arg("--allow-source-read"));
    let page = metadata(&mut host, "list_flows", json!({}));
    assert_eq!(page["flows"].as_array().unwrap().len(), 2);
    assert_eq!(page["inaccessible"], 2);
    for flow in page["flows"].as_array().unwrap() {
        assert!(flow["valid"].is_null());
        assert_eq!(flow["error_code"], "SourceUnavailable");
    }
    for path in [
        "plain.yml",
        "bad.flow.yml",
        "huge.flow.yml",
        "link/hidden.flow.yml",
        "linked.flow.yml",
        "../hidden.flow.yml",
        "/hidden.flow.yml",
        "a/./b.flow.yml",
        "a\\b.flow.yml",
        "C:/b.flow.yml",
    ] {
        denied(
            &mut host,
            "read_flow",
            json!({"path":path,"include_source":true}),
        );
    }
    for directory in [
        "link",
        "plain.yml",
        "..",
        "/tmp",
        "a/../b",
        "a//b",
        "C:/",
        "a\\b",
    ] {
        denied(&mut host, "list_flows", json!({"directory":directory}));
    }
    for limit in [0, 101] {
        denied(&mut host, "list_flows", json!({"limit":limit}));
    }
    let large = root.path().join("large");
    fs::create_dir(&large).unwrap();
    for index in 0..257 {
        fs::write(
            large.join(format!("{index:03}.flow.yml")),
            "schema_version: 2",
        )
        .unwrap();
    }
    let first = metadata(
        &mut host,
        "list_flows",
        json!({"directory":"large","query":"256.flow"}),
    );
    assert_eq!(first["truncated"], true);
    assert_eq!(first["flows"], json!([]));
    let last = metadata(
        &mut host,
        "list_flows",
        json!({"directory":"large","query":"256.flow","offset":first["next_offset"]}),
    );
    assert_eq!(last["flows"][0]["path"], "large/256.flow.yml");
    host.finish();
}

#[test]
fn discovery_never_runs_steps_or_returns_configuration_through_an_include() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let policy = root.path().join("CANARY-policy.flow.yml");
    let catalog = root.path().join("CANARY-catalog.flow.yml");
    fs::write(&catalog, "datasources:\n  db: {dialect: sqlite}\n").unwrap();
    fs::write(&policy,json!({
        "http_allowlist":[{"schemes":["http"],"host":"127.0.0.1","ports":[listener.local_addr().unwrap().port()]}],
        "datasources":{"db":{"dialect":"sqlite","path":"CANARY.sqlite"}}
    }).to_string()).unwrap();
    fs::hard_link(&policy, root.path().join("alias.yml")).unwrap();
    let doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
    "flow":{"name":"offline","steps":[
        {"id":"get","kind":"http","method":"GET","url":format!("http://{}/",listener.local_addr().unwrap())},
        {"id":"read","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT 1"}
    ]}});
    fs::write(root.path().join("entry.flow.yml"), doc.to_string()).unwrap();
    let mut host = Host::start(
        command(root.path())
            .args(["--enable-run", "--allow-source-read", "--policy"])
            .arg(&policy)
            .arg("--datasources")
            .arg(&catalog),
    );
    let page = metadata(&mut host, "list_flows", json!({}));
    assert_eq!(page["flows"].as_array().unwrap().len(), 1);
    assert_eq!(page["flows"][0]["domains"], json!(["http", "sql"]));
    assert_eq!(page["flows"][0]["valid"], true);
    let entry = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    assert_eq!(entry["locations"].as_array().unwrap().len(), 2);
    for name in [
        "CANARY-policy.flow.yml",
        "CANARY-catalog.flow.yml",
        "alias.yml",
    ] {
        denied(
            &mut host,
            "read_flow",
            json!({"path":name,"include_source":true}),
        );
        let mut import = doc.clone();
        import["includes"] = json!(name);
        fs::write(root.path().join("import.flow.yml"), import.to_string()).unwrap();
        let bad = metadata(&mut host, "read_flow", json!({"path":"import.flow.yml"}));
        assert_eq!(bad["error_code"], "IncludeRead");
        denied(
            &mut host,
            "read_flow",
            json!({"path":"import.flow.yml","fragment":name,"include_source":true}),
        );
    }
    fs::write(
        root.path().join("private.flow.yml"),
        FLOW.replace("CANARY_LITERAL", "CANARY.sqlite"),
    )
    .unwrap();
    denied(
        &mut host,
        "read_flow",
        json!({"path":"private.flow.yml","include_source":true}),
    );
    metadata(&mut host, "read_flow", json!({"path":"private.flow.yml"}));
    host.finish();
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert!(!root.path().join("CANARY.sqlite").exists());
    assert_eq!(
        fs::read_to_string(root.path().join("entry.flow.yml")).unwrap(),
        doc.to_string()
    );
}

#[test]
fn disabled_preview_cannot_reveal_an_import_and_entry_comments_change_revision() {
    let root = tempfile::tempdir().unwrap();
    let doc = json!({"schema_version":2,"flow":{"name":"entry","steps":[{"include":"steps.yml"}]}});
    let path = root.path().join("entry.flow.yml");
    fs::write(&path, doc.to_string()).unwrap();
    fs::write(root.path().join("steps.yml"),"# CANARY_COMMENT\nflow:\n  inputs: [{name: token, default: CANARY_PRIVATE}]\n  steps: [{id: inspect, kind: iteration_outcome}]").unwrap();
    let mut host = Host::start(&mut command(root.path()));
    let args = json!({"path":"entry.flow.yml"});
    for source in [
        args.clone(),
        json!({"document":doc}),
        json!({"yaml":doc.to_string()}),
    ] {
        let checked = metadata(&mut host, "validate_flow", source);
        assert_eq!(checked["valid"], true);
        assert!(checked["canonical_yaml"].is_null());
    }
    let before = metadata(&mut host, "read_flow", args.clone());
    fs::write(&path, format!("# CANARY_COMMENT\n{doc}")).unwrap();
    let after = metadata(&mut host, "read_flow", args);
    assert_ne!(before["revision"], after["revision"]);
    assert_ne!(before["source_revision"], after["source_revision"]);
    denied(
        &mut host,
        "read_flow",
        json!({"path":"entry.flow.yml","fragment":"steps.yml","include_source":true}),
    );
    host.finish();
}

#[test]
fn scan_limits_depth_and_resumes_before_a_partially_loaded_entry() {
    let root = tempfile::tempdir().unwrap();
    let deep = "d/".repeat(13);
    let nested = root.path().join(&deep);
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("deep.flow.yml"), FLOW).unwrap();
    // Invalid UTF-8 still consumes the byte allowance. Leave enough for the
    // final entry but not its fragment, which fits on a fresh page.
    let full = vec![0xff; 2 * 1024 * 1024];
    for n in 0..4 {
        let size = if n == 3 { full.len() - 128 } else { full.len() };
        fs::write(root.path().join(format!("{n}.flow.yml")), &full[..size]).unwrap();
    }
    fs::write(
        root.path().join("last.flow.yml"),
        "schema_version: 2\nflow: {name: Page, steps: [{include: steps.yml}]}",
    )
    .unwrap();
    fs::write(
        root.path().join("steps.yml"),
        format!(
            "# {}\nflow: {{steps: [{{id: a, kind: iteration_outcome}}]}}",
            "x".repeat(256)
        ),
    )
    .unwrap();
    let mut host = Host::start(&mut command(root.path()));
    let first = metadata(&mut host, "list_flows", json!({}));
    assert_eq!(first["flows"].as_array().unwrap().len(), 4);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_offset"], 4);
    let next = metadata(
        &mut host,
        "list_flows",
        json!({"offset":first["next_offset"]}),
    );
    assert_eq!(next["flows"].as_array().unwrap().len(), 1);
    assert_eq!(next["flows"][0]["path"], "last.flow.yml");
    assert_eq!(next["flows"][0]["valid"], true);
    assert_eq!(next["truncated"], true);
    assert!(next["next_offset"].is_null());
    // When a non-UTF-8 entry ends exactly on the budget boundary, report
    // that entry once and resume at the next candidate.
    fs::write(root.path().join("3.flow.yml"), &full).unwrap();
    let exact = metadata(&mut host, "list_flows", json!({}));
    assert_eq!(exact["inaccessible"], 4);
    assert_eq!(exact["flows"][3]["error_code"], "SourceUnavailable");
    assert_eq!(exact["next_offset"], 4);
    denied(
        &mut host,
        "list_flows",
        json!({"directory":deep.trim_end_matches('/')}),
    );
    host.finish();
}

#[test]
fn create_preview_obeys_the_same_source_permission_as_validation() {
    let root = tempfile::tempdir().unwrap();
    let doc = json!({"schema_version":2,"flow":{"name":"save","steps":[{"include":"steps.yml"}]}});
    fs::write(
        root.path().join("steps.yml"),
        "flow:\n  inputs: [{name: region, default: CANARY_REGION}]\n  steps: [{id: state, kind: iteration_outcome}]",
    )
    .unwrap();
    for enabled in [false, true] {
        let mut cmd = command(root.path());
        if enabled {
            cmd.arg("--allow-source-read");
        }
        let mut host = Host::start(&mut cmd);
        let path = format!("saved-{enabled}.flow.yml");
        let args = json!({"path":path,"document":doc});
        let saved = if enabled {
            host.tool("create_flow", args)
        } else {
            metadata(&mut host, "create_flow", args)
        };
        assert_eq!(saved["created"], true);
        let disk = fs::read_to_string(root.path().join(path)).unwrap();
        assert!(disk.contains("CANARY_REGION"));
        assert!(!disk.contains("include:"));
        let checked = host.tool("validate_flow", json!({"document":doc}));
        assert_eq!(saved["canonical_yaml"], checked["canonical_yaml"]);
        assert_eq!(
            saved["canonical_yaml"].as_str(),
            enabled.then_some(disk.as_str())
        );
        host.finish();
    }
}

#[test]
fn exact_byte_budget_preserves_the_last_fragments_syntax_error() {
    let root = tempfile::tempdir().unwrap();
    for (name, body) in [
        (
            "entry.flow.yml",
            "schema_version: 2\nincludes: [a.yml, b.yml, c.yml]\nflow: {name: demo}",
        ),
        ("a.yml", "flow: {}"),
        ("b.yml", "flow: {}"),
        ("c.yml", "flow: ["),
    ] {
        let padded = format!(
            "{body}\n#{}\n",
            "x".repeat(2 * 1024 * 1024 - body.len() - 3)
        );
        fs::write(root.path().join(name), padded).unwrap();
    }
    let mut host = Host::start(&mut command(root.path()));
    let args = json!({"path":"entry.flow.yml"});
    let checked = metadata(&mut host, "validate_flow", args.clone());
    let read = metadata(&mut host, "read_flow", args);
    assert_eq!(read["valid"], false);
    assert_eq!(read["error_code"], "Syntax");
    assert_eq!(
        read["diagnostics"][0]["location"],
        checked["diagnostics"][0]["location"]
    );
    assert_eq!(read["diagnostics"][0]["location"]["file"], "c.yml");
    let list = metadata(&mut host, "list_flows", json!({}));
    assert_eq!(list["flows"][0]["valid"], false);
    assert_eq!(list["flows"][0]["error_code"], "Syntax");
    assert!(list["next_offset"].is_null());

    // A genuine rejection must still be reported as an analysis limit.
    let fragment = "includes: tail.yml\n#";
    fs::write(
        root.path().join("c.yml"),
        format!("{fragment}{}", "x".repeat(2 * 1024 * 1024 - fragment.len())),
    )
    .unwrap();
    fs::write(root.path().join("tail.yml"), "flow: {}").unwrap();
    let limited = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    assert_eq!(limited["error_code"], "AnalysisLimit");
    assert!(limited["valid"].is_null());
    assert!(limited["revision"].is_null());
    assert_eq!(limited["truncated"], true);
    host.finish();
}

#[test]
fn interrupted_import_walk_never_publishes_a_partial_graph_revision() {
    let root = tempfile::tempdir().unwrap();
    let entry = json!({"schema_version":2,"flow":{"name":"entry","steps":[
        {"include":"missing.yml"},{"include":"later.yml"}
    ]}});
    fs::write(root.path().join("entry.flow.yml"), entry.to_string()).unwrap();
    let mut host = Host::start(&mut command(root.path()));
    let args = json!({"path":"entry.flow.yml"});
    for id in ["first", "second"] {
        fs::write(
            root.path().join("later.yml"),
            format!("flow: {{steps: [{{id: {id}, kind: iteration_outcome}}]}}"),
        )
        .unwrap();
        let partial = metadata(&mut host, "read_flow", args.clone());
        assert_eq!(partial["error_code"], "IncludeRead");
        assert_eq!(partial["truncated"], true);
        assert!(partial["revision"].is_null());
        assert!(partial["source_revision"].is_string());
    }
    fs::write(
        root.path().join("missing.yml"),
        "flow: {steps: [{id: start, kind: iteration_outcome}]}",
    )
    .unwrap();
    let complete = metadata(&mut host, "read_flow", args);
    assert_eq!(complete["truncated"], false);
    assert!(complete["revision"].is_string());
    assert_eq!(complete["locations"][1]["step_id"], "second");
    // Compiling can fail after a complete walk. Keep that graph's revision.
    fs::write(
        root.path().join("later.yml"),
        "flow: {steps: [{id: second, kind: unknown}]}",
    )
    .unwrap();
    let invalid = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    assert_eq!(invalid["valid"], false);
    assert!(invalid["revision"].is_string());
    assert_ne!(complete["revision"], invalid["revision"]);
    host.finish();
}

#[test]
fn omitted_names_signal_truncation_and_only_public_names_are_searchable() {
    let root = tempfile::tempdir().unwrap();
    let policy = root.path().join("host.yml");
    fs::write(
        &policy,
        "datasources: {db: {dialect: sqlite, path: CANARY_PRIVATE.sqlite}}",
    )
    .unwrap();
    let mut host = Host::start(
        command(root.path())
            .args(["--enable-run", "--policy"])
            .arg(policy),
    );
    for (name, query, found) in [
        (format!("{}LateMatch", "界".repeat(350)), "latematch", true),
        ("Weekly\nInventory".to_string(), "weekly", true),
        (
            "https://example.invalid/CANARY_URL".to_string(),
            "example",
            false,
        ),
        (
            format!("{}CANARY_PRIVATE.sqlite", "x".repeat(1100)),
            "private",
            false,
        ),
    ] {
        let doc = json!({"schema_version":2,"flow":{"name":name,"steps":[{"id":"seed","kind":"iteration_outcome"}]}});
        fs::write(root.path().join("entry.flow.yml"), doc.to_string()).unwrap();
        let info = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
        assert_eq!(info["valid"], true);
        assert!(info["flow_name"].is_null());
        assert_eq!(info["truncated"], true);
        let page = metadata(&mut host, "list_flows", json!({"query":query}));
        assert_eq!(page["truncated"], true);
        assert_eq!(page["flows"].as_array().unwrap().len(), usize::from(found));
        let by_path = metadata(&mut host, "list_flows", json!({"query":"entry.flow"}));
        assert_eq!(by_path["flows"].as_array().unwrap().len(), 1);
        assert!(by_path["flows"][0]["flow_name"].is_null());
        assert_eq!(by_path["truncated"], true);
    }
    host.finish();
}
