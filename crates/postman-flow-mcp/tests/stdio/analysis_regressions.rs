use super::{candidate, command, edge, fs, json, Host, Value, LOOPS};

fn scope(host: &mut Host, doc: &Value, field: &str) -> Value {
    host.tool("resolve_scope", json!({"document":doc, "field":field}))
}

fn explain(host: &mut Host, doc: &Value) -> Value {
    host.tool("explain_flow", json!({"document":doc}))
}

fn both(host: &mut Host, doc: &Value) -> [Value; 2] {
    [scope(host, doc, "flow.outputs"), explain(host, doc)]
}

#[test]
fn positional_structs_are_diagnostics_and_stdio_survives() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut v2: Value = yaml_serde::from_str(LOOPS).unwrap();
    let mut from = v2.clone();
    from["flow"]["steps"][2]["carry"][0]["from"] = json!(["next", "scalar"]);
    let mut collect = v2.clone();
    collect["flow"]["steps"][1]["exports"][0]["collect"] = json!(["inner", "values"]);
    v2["flow"]["steps"][2]["carry"] =
        json!([["count", {"literal":0}, {"step":"next","name":"scalar"}]]);
    let mut v1 = host.tool("get_flow_example", json!({"id":"bounded_loops"}))["document"].take();
    v1["flow"]["steps"][1]["carry"] =
        json!([["count", {"literal":0}, {"step":"query-document","name":"title"}]]);
    let malformed = [
        (from, "flow.steps[2].carry[0]"),
        (collect, "flow.steps[1].exports[0]"),
        (
            json!({"schema_version":2,"flow":{"name":"test","steps":[{"id":"call",
            "kind":"http","method":"GET","url":"https://example.invalid",
            "exports":[["abc","$.a",false]]}]}}),
            "flow.steps[0].exports[0]",
        ),
        (v2, "flow.steps[2].carry[0]"),
        (v1, "flow.steps[1].carry[0]"),
        (
            json!({"schema_version":1,"flow":{"name":"test","steps":[["bad"]]}}),
            "flow.steps[0]",
        ),
        (
            json!({"schema_version":1,"flow":{"name":"test","steps":[{"id":"a",
            "request":{"kind":"http","method":"GET","url":{"literal":"https://example.invalid"}},
            "exports":[["bad"]]}]}}),
            "flow.steps[0].exports[0]",
        ),
    ];
    for (doc, path) in malformed {
        for result in both(&mut host, &doc) {
            assert_eq!(result["valid"], false, "{result}");
            assert_eq!(result["diagnostics"][0]["location"]["field"], path);
        }
    }
    let doc = host.tool("get_flow_example", json!({"id":"sql_scalar"}))["document"].take();
    assert_eq!(explain(&mut host, &doc)["valid"], true);
    host.finish();
}

#[test]
fn sql_profile_sensitivity_is_effective_in_both_tools_and_downstream() {
    for (metadata, policy) in [(true, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let mut cmd = command(&root);
        if metadata {
            let file = root.path().join("metadata.yml");
            fs::write(
                &file,
                format!(
                    "datasources: {{db: {{dialect: sqlite, sensitive: {}}}}}",
                    !policy
                ),
            )
            .unwrap();
            cmd.arg("--datasources").arg(file);
        }
        if policy {
            let file = root.path().join("policy.yml");
            fs::write(
                &file,
                "datasources: {db: {dialect: sqlite, path: never.sqlite, sensitive: true}}",
            )
            .unwrap();
            cmd.args(["--enable-run", "--policy"]).arg(file);
        }
        let mut host = Host::start(&mut cmd);
        let caps = host.tool("get_capabilities", json!({}));
        assert_eq!(caps["datasources"]["profiles"]["db"]["sensitive"], true);
        let doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
        "flow":{"name":"host","steps":[
            {"id":"read","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT 1"},
            {"id":"copy","kind":"http","method":"POST","url":"https://example.invalid",
             "body":{"kind":"json","value":{"step":"read","output":"scalar"}},
             "exports":[{"name":"result","path":"$.ok"}]}
        ]}});
        let [visible, graph] = both(&mut host, &doc);
        assert_eq!(graph["valid"], true, "{graph}");
        for name in ["read.scalar", "read.rows", "read.row_count", "copy.result"] {
            assert_eq!(candidate(&visible, name)["sensitive"], true, "{name}");
        }
        assert_eq!(
            edge(&graph, "read.scalar", "flow.steps[1].body.value")["producer"]["sensitive"],
            true
        );
        assert_eq!(graph["steps"][1]["outputs"][0]["sensitive"], true);
        assert!(!root.path().join("never.sqlite").exists());
        host.finish();
    }
}

#[test]
fn legacy_broken_definition_keeps_slots_and_does_not_blame_consumers() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = host.tool("get_flow_example", json!({"id":"api_catalog"}))["document"].take();
    doc["apis"]["httpbingo.uuid"]["request"]["url"]["concat"][0] = json!({"input":"missing"});
    let api_field = r"apis.httpbingo\.uuid.request.url.concat[0]";
    for prefix in ["flow.steps", "flow.steps[0].steps"] {
        if prefix != "flow.steps" {
            let body = doc["flow"]["steps"].take();
            doc["flow"]["steps"] = json!([{"kind":"for_each","id":"outer","items":{"literal":[1]},"as":"row","steps":body}]);
            doc["flow"]["outputs"] = json!([]);
        }
        let report = explain(&mut host, &doc);
        assert_eq!(report["valid"], false);
        assert_eq!(report["scope_fields"], json!([api_field]), "{report}");
        assert_eq!(report["diagnostics"][0]["code"], "UnknownInput");
        assert_eq!(report["dependencies"], json!([]));
        assert_eq!(report["steps"], json!([]));
        let before = scope(&mut host, &doc, &format!("{prefix}[0]"));
        assert!(candidate(&before, "seed.correlation_id").is_null());
        for index in [1, 2] {
            let at = scope(&mut host, &doc, &format!("{prefix}[{index}]"));
            assert_eq!(candidate(&at, "host")["kind"], "input", "{at}");
            assert_eq!(candidate(&at, "seed.correlation_id")["kind"], "export");
            assert_eq!(candidate(&at, "echo.document").is_null(), index == 1);
        }
        let api = scope(&mut host, &doc, api_field);
        assert_eq!(candidate(&api, "host")["kind"], "api_parameter");
        assert!(candidate(&api, "client").is_null());
        assert_eq!(
            host.tool("validate_flow", json!({"document":doc}))["valid"],
            false
        );
    }
    host.finish();
}

#[test]
fn unused_invalid_api_preserves_flow_and_points_at_nested_reference() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let doc = json!({"schema_version":2,
        "apis":{"unused":{"parameters":["arg"],"request":{"method":"GET","url":{"concat":["https://example.invalid/",{"input":"missing"}]}}}},
        "flow":{"name":"draft","inputs":[{"name":"customer"}],"steps":[{"id":"seed","kind":"iteration_outcome"}]}});
    let [visible, invalid] = both(&mut host, &doc);
    assert_eq!(invalid["valid"], false);
    assert_eq!(invalid["diagnostics"][0]["code"], "UnknownInput");
    assert_eq!(
        invalid["scope_fields"],
        json!(["apis.unused.request.url.concat[1]"])
    );
    assert_eq!(visible["position"]["field"], "flow.outputs");
    assert_eq!(candidate(&visible, "customer")["kind"], "input");
    assert_eq!(
        candidate(&visible, "seed.failure_count")["kind"],
        "iteration_outcome"
    );
    assert!(candidate(
        &scope(&mut host, &doc, "flow.steps[0]"),
        "seed.failure_count"
    )
    .is_null());
    let api = scope(&mut host, &doc, "apis.unused.request.url.concat[1]");
    assert_eq!(candidate(&api, "arg")["kind"], "api_parameter");
    assert!(candidate(&api, "customer").is_null());
    assert_eq!(
        host.tool("validate_flow", json!({"document":doc}))["valid"],
        false
    );
    host.finish();
}

#[test]
fn legal_names_and_long_sql_bindings_keep_exact_fields_and_references() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let long = "n".repeat(180);
    let escaped = "x`y\\z";
    let mut doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
        "flow":{"name":"names","inputs":[{"name":"客户 编号"},{"name":long},{"name":escaped}],
        "steps":[{"id":"读 取","kind":"sql","datasource":"db","dialect":"sqlite","sql":format!("SELECT :{long}"),
            "params":{(long.clone()):{"input":"客户 编号"}},
            "assertions":[{"actual":{"kind":"scalar"},"predicate":"eq","expected":{"input":long}}],
            "exports":{"列.名":{"projection":{"kind":"scalar"}}}}],
        "outputs":[{"name":"result","value":{"step":"读 取","output":"列.名"}},
                   {"name":"number","value":{"calc":"1"}}]}});
    let param = format!("flow.steps[0].params.{long}");
    let [at, graph] = both(&mut host, &doc);
    assert_eq!(graph["valid"], true, "{graph}");
    assert_eq!(graph["truncated"], false);
    assert_eq!(at["truncated"], false);
    for name in ["客户 编号", long.as_str(), escaped, "读 取.列.名"] {
        assert!(!candidate(&at, name).is_null(), "{name}");
    }
    assert_eq!(
        edge(&graph, "客户 编号", &param)["producer"],
        *candidate(&at, "客户 编号")
    );
    edge(&graph, &long, "flow.steps[0].assertions[0].expected");
    let output = edge(&graph, "读 取.列.名", "flow.outputs[0].value");
    let original = r"flow.steps[0].exports.列\.名";
    assert_eq!(output["producer"]["origin"]["field"], original);
    assert_eq!(output["producer"]["origin"]["source_field"], original);
    let symbols = scope(&mut host, &doc, "flow.outputs[1].value.calc");
    doc["flow"]["outputs"][1]["value"]["calc"] = candidate(&symbols, escaped)["reference"].clone();
    let fixed = explain(&mut host, &doc);
    assert_eq!(fixed["valid"], true);
    edge(&fixed, escaped, "flow.outputs[1].value.calc");
    doc["flow"]["steps"][0]["params"][&long] = json!({"input":"missing"});
    assert_eq!(explain(&mut host, &doc)["scope_fields"], json!([param]));
    let before = scope(&mut host, &doc, &param);
    assert_eq!(candidate(&before, "客户 编号")["kind"], "input");
    host.finish();
}

#[test]
fn legacy_inspection_taint_and_effective_loop_limits() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = host.tool("get_flow_example", json!({"id":"bounded_loops"}))["document"].take();
    for index in [0, 1] {
        doc["flow"]["steps"][index]
            .as_object_mut()
            .unwrap()
            .remove("max_iterations");
    }
    let graph = explain(&mut host, &doc);
    assert_eq!(graph["steps"][0]["max_iterations"], 100);
    assert_eq!(graph["steps"][2]["max_iterations"], 20);
    let doc = json!({"schema_version":1,"flow":{"name":"v1","inputs":[{"name":"private","sensitive":true}],
        "steps":[{"id":"credentials","request":{"kind":"http","method":"GET","url":{"literal":"https://example.invalid"}},
              "exports":[{"name":"token","path":"$.a"},{"name":"password","path":"$.b"},{"name":"plain","path":"$.c"}]},
            {"id":"derived","request":{"kind":"http","method":"GET","url":{"input":"private"}},
              "exports":[{"name":"result","path":"$.d"}]}]}});
    let [visible, plan] = both(&mut host, &doc);
    assert_eq!(plan["valid"], true, "{plan}");
    for name in [
        "credentials.token",
        "credentials.password",
        "derived.result",
    ] {
        assert_eq!(candidate(&visible, name)["sensitive"], true, "{name}");
    }
    assert_eq!(candidate(&visible, "credentials.plain")["sensitive"], false);
    assert_eq!(plan["steps"][1]["outputs"][0]["sensitive"], true);
    host.finish();
}

#[test]
fn api_taint_is_per_call_and_definition_is_conservative_in_either_order() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = json!({"schema_version":2,
    "apis":{"发送":{"parameters":["customer name"],"request":{"method":"POST","url":"https://example.invalid","body":{"kind":"json","value":{"input":"customer name"}}}}},
    "flow":{"name":"calls","inputs":[{"name":"private","sensitive":true},{"name":"public"}],"steps":[
        {"id":"one","kind":"http","api":"发送","bindings":{"customer name":{"input":"public"}}},
        {"id":"two","kind":"http","api":"发送","bindings":{"customer name":{"input":"private"}}}
    ]}});
    let field = "apis.发送.request.body.value";
    for version in [2, 1] {
        if version == 1 {
            doc["schema_version"] = json!(1);
            doc["apis"]["发送"]["request"]["url"] = json!({"literal":"https://example.invalid"});
            for step in doc["flow"]["steps"].as_array_mut().unwrap() {
                *step = json!({"id":step["id"], "request":{"kind":"api","api":"发送","bindings":step["bindings"]}});
            }
        }
        for _ in 0..2 {
            let def = scope(&mut host, &doc, field);
            assert_eq!(candidate(&def, "customer name")["sensitive"], true);
            assert_eq!(def["position"]["source_field"], field);
            let graph = explain(&mut host, &doc);
            assert_eq!(graph["valid"], true);
            for (id, expected) in [("one", false), ("two", true)] {
                let single = host.tool("explain_flow", json!({"document":doc,"step_id":id}));
                let use_site = edge(&single, "customer name", field);
                assert_eq!(use_site["producer"]["sensitive"], expected);
                assert_eq!(use_site["consumer"]["step_id"], id);
                assert!(graph["dependencies"].as_array().unwrap().contains(use_site));
            }
            doc["flow"]["steps"].as_array_mut().unwrap().reverse();
        }
    }
    host.finish();
}

#[test]
fn protected_names_and_paths_never_escape_or_create_missing_references() {
    let root = tempfile::tempdir().unwrap();
    let policy = root.path().join("policy.yml");
    let hidden = "privateAlias.sqlite";
    fs::write(
        &policy,
        format!("datasources: {{db: {{dialect: sqlite, path: {hidden}}}}}"),
    )
    .unwrap();
    let mut host = Host::start(
        command(&root)
            .args(["--enable-run", "--policy"])
            .arg(&policy),
    );
    let mut doc = json!({"schema_version":2,
        "apis":{"send":{"parameters":[hidden],"request":{"method":"POST","url":"https://example.invalid","body":{"kind":"json","value":{"input":hidden}}}}},
        "flow":{"name":"redact","inputs":[{"name":hidden},{"name":"visible"}],"steps":[
            {"id":hidden,"kind":"iteration_outcome"},
            {"id":"send","kind":"http","api":"send","bindings":{(hidden):{"input":hidden}}},
            {"id":"loop","kind":"for_each","as":hidden,"items":{"literal":[1]},"max_iterations":1,
             "steps":[{"id":"use","kind":"iteration_outcome","when":{"eq":[{"input":hidden},{"literal":1}]}}]}
        ],"outputs":[{"name":"result","value":{"step":hidden,"output":"failure_count"}}]}});
    for result in [
        scope(&mut host, &doc, "flow.outputs"),
        scope(&mut host, &doc, "flow.steps[2].steps[0]"),
        scope(&mut host, &doc, "apis.send.request.body.value"),
        scope(
            &mut host,
            &doc,
            r"flow.steps[1].bindings.privateAlias\.sqlite",
        ),
        explain(&mut host, &doc),
    ] {
        assert_eq!(result["valid"], true, "{result}");
        assert_eq!(result["truncated"], true);
        assert!(!result.to_string().contains("privateAlias"), "{result}");
    }
    doc["flow"]["steps"][1]["bindings"][hidden] = json!({"input":"missing"});
    let invalid = explain(&mut host, &doc);
    assert_eq!(invalid["valid"], false);
    assert_eq!(invalid["truncated"], true);
    assert!(!invalid.to_string().contains(hidden));
    assert!(invalid.get("scope_fields").is_none(), "{invalid}");
    assert!(invalid.get("next_tool").is_none());
    let file = format!("{hidden}.flow.yml");
    fs::write(root.path().join(&file), doc.to_string()).unwrap();
    let reply = host.tool("explain_flow", json!({"path":file}));
    assert!(!reply.to_string().contains(hidden));
    assert_eq!(reply["truncated"], true);
    host.finish();
}

#[test]
fn empty_groups_keep_bindings_in_both_versions() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let mut doc = json!({"schema_version":version,"flow":{"name":"empty","inputs":[{"name":"host"}],"steps":[]}});
        for field in ["flow.steps[0]", "flow.outputs"] {
            let at = scope(&mut host, &doc, field);
            assert_eq!(at["valid"], false);
            assert_eq!(at["diagnostics"].as_array().unwrap().len(), 1);
            assert_eq!(at["diagnostics"][0]["code"], "EmptyFlow");
            assert_eq!(candidate(&at, "host")["kind"], "input");
            assert_eq!(candidate(&at, "$timestamp")["kind"], "builtin");
        }
        doc["flow"]["steps"] = json!([{"kind":"for_each","id":"items","items":{"literal":[]},"as":"行 名","max_iterations":1,"steps":[]}]);
        let at = scope(&mut host, &doc, "flow.steps[0].steps[0]");
        assert_eq!(candidate(&at, "行 名")["kind"], "loop_item", "{at}");
        assert!(candidate(&scope(&mut host, &doc, "flow.outputs"), "行 名").is_null());
    }
    host.finish();
}

#[test]
fn edges_are_direct_deduplicated_and_respect_lazy_and_feedback_paths() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc: Value = yaml_serde::from_str(LOOPS).unwrap();
    let fields = &mut doc["flow"]["outputs"];
    *fields = json!([
        {"name":"sum","value":{"calc":"enabled + enabled + item + enabled"}},
        {"name":"lazy","value":{"coalesce":[{"input":"item"},{"input":"enabled"}]}},
        {"name":"default","value":{"get":{"value":{"input":"item"},"path":["foo"],"default":{"input":"enabled"}}}}
    ]);
    let graph = explain(&mut host, &doc);
    assert_eq!(graph["valid"], true, "{graph}");
    let calc = "flow.outputs[0].value.calc";
    let names: Vec<_> = graph["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["consumer"]["field"] == calc)
        .map(|e| &e["producer"]["name"])
        .collect();
    assert_eq!(names, ["enabled", "item"]);
    for (name, field, conditional) in [
        ("item", "flow.outputs[1].value.coalesce[0]", false),
        ("enabled", "flow.outputs[1].value.coalesce[1]", true),
        ("enabled", "flow.outputs[2].value.get.default", true),
        ("enabled", "flow.steps[3].when.eq[0]", false),
        ("count", "flow.steps[2].steps[0].params.n", true),
        ("next.scalar", "flow.steps[2].carry[0].from", true),
    ] {
        assert_eq!(edge(&graph, name, field)["conditional"], conditional);
    }
    assert_eq!(graph, explain(&mut host, &doc));
    for target in ["first", "later"] {
        let invalid = json!({"schema_version":2,"flow":{"name":"cycle","steps":[
            {"kind":"iteration_outcome","id":"first","when":{"eq":[{"step":target,"output":"has_failure"},{"literal":true}]}},
            {"kind":"iteration_outcome","id":"later","when":{"eq":[{"step":"first","output":"has_failure"},{"literal":true}]}}
        ]}});
        let result = explain(&mut host, &invalid);
        assert_eq!(result["valid"], false);
        assert_eq!(
            result["scope_fields"],
            json!(["flow.steps[0].when.eq[0]"]),
            "{result}"
        );
        assert_eq!(result["steps"], json!([]));
        assert_eq!(result["dependencies"], json!([]));
        assert_eq!(result["diagnostics"][0]["code"], "UnavailableOutput");
    }
    host.finish();
}

fn tool_error(host: &mut Host, name: &str, args: Value) {
    let reply = host.call("tools/call", json!({"name":name,"arguments":args}));
    assert_eq!(reply["isError"], true, "{reply}");
}

#[test]
fn schema_and_runtime_accept_exactly_one_source_and_expression_positions() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let list = host.call("tools/list", json!({}));
    for name in ["explain_flow", "resolve_scope"] {
        let spec = &list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["inputSchema"];
        assert_eq!(spec["type"], "object");
        assert_eq!(spec["oneOf"].as_array().unwrap().len(), 3);
        for (key, ty) in [
            ("document", "object"),
            ("yaml", "string"),
            ("path", "string"),
        ] {
            assert!(spec["properties"][key].is_object());
            assert!(spec["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["required"] == json!([key]) && v["properties"][key]["type"] == ty));
        }
        for mut args in [
            json!({}),
            json!({"document":{},"yaml":"test"}),
            json!({"path":"a.flow.yml","yaml":"test"}),
            json!({"document":{},"path":"a.flow.yml"}),
        ] {
            if name == "resolve_scope" {
                args["field"] = json!("flow.outputs");
            }
            tool_error(&mut host, name, args);
        }
    }
    let doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
        "flow":{"name":"slots","inputs":[{"name":"x"}],"steps":[
        {"id":"query","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :id","params":{"id":{"input":"x"}}},
        {"id":"read","kind":"http","method":"POST","url":"https://example.invalid",
        "checks":[{"kind":"status","equals":200},{"kind":"jsonpath","path":"$.a","equals":{"input":"x"}}],
        "body":{"kind":"json","value":{"literal":{"input":"x"}}},"exports":[{"name":"result","path":"$.a"}]}],
        "outputs":[{"name":"result","value":{"get":{"value":{"input":"x"},"path":["a"]}}}]}});
    for field in [
        "flow.steps[0].id",
        "flow.steps[0].sql",
        "flow.steps[0].params",
        "flow.steps[1].method",
        "flow.steps[1].checks[0].equals",
        "flow.steps[1].checks[1].path",
        "flow.steps[1].exports[0].path",
        "flow.steps[1].body.value.literal.input",
        "flow.outputs[0].name",
        "flow.outputs[0].value.get.path[0]",
    ] {
        tool_error(
            &mut host,
            "resolve_scope",
            json!({"document":doc,"field":field}),
        );
    }
    for field in [
        "flow.steps[0].params.id",
        "flow.steps[1].url",
        "flow.steps[1].checks[1].equals",
        "flow.steps[1].body.value",
        "flow.outputs[0].value.get.value",
    ] {
        let at = scope(&mut host, &doc, field);
        assert_eq!(at["valid"], true, "{at}");
        assert_eq!(candidate(&at, "x")["kind"], "input");
    }
    host.finish();
}

#[test]
fn exact_response_limits_are_deterministic_and_preserve_the_first_entries() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for extra in [0, 1] {
        let mut doc = json!({"schema_version":2,"flow":{"name":"limit","steps":[
            {"id":"seed","kind":"http","method":"GET","url":"https://example.invalid"}]}});
        let mut steps = doc.clone();
        steps["flow"]["steps"] = Value::Array((0..64+extra).map(|i|
            json!({"id":format!("s{i}"),"kind":"http","method":"GET","url":"https://example.invalid"})).collect());
        let result = explain(&mut host, &steps);
        assert_eq!(result["steps"].as_array().unwrap().len(), 64);
        assert_eq!(result["truncated"], extra == 1);
        assert_eq!(result, explain(&mut host, &steps));

        let mut outputs = doc.clone();
        outputs["flow"]["steps"][0]["exports"] = Value::Array(
            (0..256 + extra)
                .map(|i| json!({"name":format!("field{i}"),"path":"$.x"}))
                .collect(),
        );
        let result = explain(&mut host, &outputs);
        assert_eq!(result["steps"][0]["outputs"].as_array().unwrap().len(), 256);
        assert_eq!(result["truncated"], extra == 1);

        doc["flow"]["inputs"] = Value::Array(
            (0..251 + extra)
                .map(|i| json!({"name":format!("input{i}")}))
                .collect(),
        );
        let visible = scope(&mut host, &doc, "flow.outputs");
        assert_eq!(visible["candidates"].as_array().unwrap().len(), 256);
        assert_eq!(visible["truncated"], extra == 1);
        doc["flow"]["outputs"] =
            json!([{"name":"all","value":{"array":vec![json!({"input":"input0"});128+extra]}}]);
        let result = explain(&mut host, &doc);
        assert_eq!(result["dependencies"].as_array().unwrap().len(), 128);
        assert_eq!(result["truncated"], extra == 1);
        edge(&result, "input0", "flow.outputs[0].value.array[127]");
        doc["flow"]["outputs"] = Value::Array(
            (0..32 + extra)
                .map(|i| json!({"name":format!("bad{i}"),"value":{"input":format!("missing{i}")}}))
                .collect(),
        );
        let result = explain(&mut host, &doc);
        assert_eq!(result["diagnostics"].as_array().unwrap().len(), 32);
        assert_eq!(result["scope_fields"].as_array().unwrap().len(), 32);
        assert_eq!(result["truncated"], extra == 1);
    }
    host.finish();
}

#[test]
fn repeated_templates_and_long_key_expansion_are_bounded_before_lowering() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let call = json!({"api":"send","bindings":{"msg":{"literal":"x".repeat(80_000)}}});
        let step = if version == 1 {
            json!({"id":"call","request":{"kind":"api","api":"send","bindings":call["bindings"]}})
        } else {
            json!({"id":"call","kind":"http","api":"send","bindings":call["bindings"]})
        };
        let mut doc = json!({"schema_version":version,"apis":{"send":{"parameters":["msg"],
            "request":{"method":"POST","url":{"literal":"https://example.invalid"},
            "headers":vec![json!({"name":{"literal":"X-Test"},"value":{"input":"msg"}});128]}}},
            "flow":{"name":"budget","steps":[step]}});
        for result in both(&mut host, &doc) {
            assert_eq!(result["valid"], false);
            assert_eq!(
                result["diagnostics"][0]["code"], "AnalysisLimit",
                "{result}"
            );
            assert_eq!(result["truncated"], true);
            assert!(!result.to_string().contains("xxxxxxxx"));
        }
        doc["apis"]["send"]["request"]["headers"]
            .as_array_mut()
            .unwrap()
            .truncate(1);
        let result = explain(&mut host, &doc);
        assert_eq!(result["valid"], true, "{result}");
    }
    let long_key = "x".repeat(32_768);
    let doc = json!({"schema_version":2,"flow":{"name":"budget","steps":[]},"editor":{"nodes":{(long_key):vec![0;520]}}});
    let result = explain(&mut host, &doc);
    assert_eq!(
        result["diagnostics"][0]["code"], "DocumentTooLarge",
        "{result}"
    );
    assert!(!result.to_string().contains("xxxxxxxx"));
    let ok: Value = yaml_serde::from_str(LOOPS).unwrap();
    assert_eq!(explain(&mut host, &ok)["valid"], true);
    host.finish();
}

#[test]
fn workspace_and_compiler_limits_apply_to_both_tools_and_includes() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(command(&root).args(["--max-steps", "1"]));
    fs::write(
        root.path().join("big.flow.yml"),
        vec![b' '; 2 * 1024 * 1024 + 1],
    )
    .unwrap();
    let part = "flow: {steps: [{id: seed, kind: iteration_outcome}]}";
    fs::write(root.path().join("part.yml"), part).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        root.path().join("part.yml"),
        root.path().join("link.flow.yml"),
    )
    .unwrap();
    let nested = json!({"schema_version":2,"flow":{"name":"limit","steps":[
        {"id":"loop","kind":"for_each","items":{"literal":[1]},"as":"item","max_iterations":1,
         "steps":[{"include":"part.yml"}]}]}});
    for result in both(&mut host, &nested) {
        assert_eq!(result["valid"], false);
        assert_eq!(
            result["diagnostics"][0]["code"], "StepLimitExceeded",
            "{result}"
        );
        assert_eq!(result["diagnostics"][0]["location"]["file"], "part.yml");
        assert_eq!(
            result["diagnostics"][0]["location"]["field"],
            "flow.steps[0]"
        );
    }
    let deep = format!(
        "schema_version: 2\nflow: {}0{}",
        "[".repeat(98),
        "]".repeat(98)
    );
    for tool in ["resolve_scope", "explain_flow"] {
        let with_field = |mut args: Value| {
            if tool == "resolve_scope" {
                args["field"] = json!("flow.outputs");
            }
            args
        };
        tool_error(&mut host, tool, with_field(json!({"path":"big.flow.yml"})));
        for path in [
            "../outside.flow.yml",
            #[cfg(unix)]
            "link.flow.yml",
        ] {
            tool_error(&mut host, tool, with_field(json!({"path":path})));
            let doc = json!({"schema_version":2,"includes":path,"flow":{"name":"x","steps":[]}});
            let reply = host.tool(tool, with_field(json!({"document":doc})));
            assert_eq!(reply["valid"], false);
            assert_eq!(reply["diagnostics"][0]["code"], "IncludeRead");
        }
        let reply = host.tool(tool, with_field(json!({"yaml":deep})));
        assert_eq!(reply["diagnostics"][0]["code"], "NestingLimit", "{reply}");
    }
    host.finish();
}

#[test]
fn prefixed_fragment_keeps_original_indices_and_escaped_names() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let part = json!({"datasources":{"db":{"dialect":"sqlite"}},
        "flow":{"steps":[{"id":"query","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT 1",
            "exports":{"列.名":{"projection":{"kind":"scalar"}}}}]}});
    fs::write(root.path().join("part.yml"), part.to_string()).unwrap();
    let doc = json!({"schema_version":2,"flow":{"name":"entry","steps":[
        {"id":"first","kind":"iteration_outcome"},{"include":"part.yml","prefix":"ns"}],
        "outputs":[{"name":"out","value":{"step":"ns_query","output":"列.名"}}]}});
    let [at, graph] = both(&mut host, &doc);
    assert_eq!(graph["valid"], true, "{graph}");
    let origin = &candidate(&at, "ns_query.列.名")["origin"];
    assert_eq!(origin["file"], "part.yml");
    assert_eq!(origin["field"], r"flow.steps[1].exports.列\.名");
    assert_eq!(origin["source_field"], r"flow.steps[0].exports.列\.名");
    assert_eq!(
        edge(&graph, "ns_query.列.名", "flow.outputs[0].value")["producer"]["origin"],
        *origin
    );
    host.finish();
}

#[test]
fn late_structural_errors_cannot_bypass_the_diagnostic_limit() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = json!({"schema_version":1,"flow":{"name":"late","steps":[
        {"id":"first","request":{"kind":"http","method":"GET","url":{"concat":vec![json!({"input":"absent"});48]}}},
        {"id":"bad","request":{"kind":"http","method":"GET","url":{"calc":"1 +"}}}
    ]}});
    for reply in both(&mut host, &doc) {
        assert_eq!(reply["valid"], false);
        assert_eq!(reply["truncated"], true, "{reply}");
        assert_eq!(reply["diagnostics"].as_array().unwrap().len(), 32);
        assert!(reply["candidates"].as_array().is_none_or(Vec::is_empty));
    }
    doc["flow"]["steps"][0]["request"]["url"] = json!({"literal":"https://example.invalid"});
    let at = scope(&mut host, &doc, "flow.steps[1].request.url.calc");
    assert_eq!(at["valid"], false);
    assert_eq!(at["diagnostics"][0]["code"], "InvalidExpression");
    doc["flow"]["steps"].as_array_mut().unwrap().pop();
    assert_eq!(explain(&mut host, &doc)["valid"], true);
    host.finish();
}

#[test]
fn host_limits_win_even_with_an_unrelated_invalid_api() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(command(&root).args(["--max-steps", "1"]));
    let doc = json!({"schema_version":2,"apis":{"unused":{"request":{"method":"GET","url":{"input":"absent"}}}},
    "flow":{"name":"limit","steps":[
        {"id":"first","kind":"iteration_outcome"},{"id":"second","kind":"iteration_outcome"}
    ]}});
    for reply in both(&mut host, &doc) {
        assert_eq!(reply["valid"], false);
        assert_eq!(
            reply["diagnostics"][0]["code"], "StepLimitExceeded",
            "{reply}"
        );
        assert!(reply["candidates"].as_array().is_none_or(Vec::is_empty));
    }
    host.finish();
}

#[test]
fn withheld_bindings_still_shadow_and_resolve_without_false_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for name in ["line\nbreak", "https://example.invalid/private"] {
        let doc = json!({"schema_version":2,"flow":{"name":"hidden",
            "inputs":[{"name":name},{"name":"public"}],
            "steps":[{"id":"seed","kind":"iteration_outcome"}],
            "outputs":[{"name":"result","value":{"input":name}}]}});
        let [visible, graph] = both(&mut host, &doc);
        assert!(candidate(&visible, name).is_null());
        assert_eq!(candidate(&visible, "public")["kind"], "input");
        assert_eq!(graph["dependencies"], json!([]));
        for reply in [visible, graph] {
            assert_eq!(reply["valid"], true, "{reply}");
            assert_eq!(reply["diagnostics"], json!([]));
            assert_eq!(reply["truncated"], true);
            assert!(reply.get("scope_fields").is_none());
        }
    }
    host.finish();
}
