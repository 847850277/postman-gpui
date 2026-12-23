use super::{both, candidate, command, edge, explain, fs, json, scope, Host, Value, LOOPS};

fn validate(host: &mut Host, doc: &Value) -> Value {
    host.tool("validate_flow", json!({"document":doc}))
}

#[test]
fn long_keys_and_repeated_calc_uses_have_bounded_wire_responses() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let names: Vec<_> = (0..64).map(|i| format!("n{i}")).collect();
    let inputs: Vec<_> = names.iter().map(|n| json!({"name":n})).collect();
    for (length, count) in [(2048, 32), (900, 64)] {
        let key = "x".repeat(length);
        let doc = json!({"schema_version":2,"flow":{"name":"wide","inputs":inputs,
            "steps":[{"id":"seed","kind":"iteration_outcome"}],
            "outputs":[{"name":"total","value":{"object":{(key.clone()):{"calc":names[..count].join("+")}}}}]}});
        let reply = host.call(
            "tools/call",
            json!({"name":"explain_flow","arguments":{"document":doc}}),
        );
        let graph = &reply["structuredContent"];
        assert_eq!(graph["valid"], true);
        assert_eq!(graph["truncated"], true);
        let edges = graph["dependencies"].as_array().unwrap();
        assert!(edges.len() < count);
        assert!(graph.to_string().len() < 96 * 1024);
        assert!(reply.to_string().len() < 210 * 1024);
        if length > 1024 {
            assert!(edges.is_empty());
            assert!(!reply.to_string().contains(&key));
        } else {
            assert!(!edges.is_empty());
        }
    }

    // Many individually permitted names also exhaust the cumulative budget.
    let wide: Vec<_> = (0..120)
        .map(|i| json!({"name":format!("{}{}", "名".repeat(265), i)}))
        .collect();
    let doc = json!({"schema_version":2,"flow":{"name":"scope","inputs":wide,
        "steps":[{"id":"seed","kind":"iteration_outcome"}]}});
    let at = scope(&mut host, &doc, "flow.outputs");
    assert_eq!(at["valid"], true);
    assert_eq!(at["truncated"], true);
    assert!(at["candidates"].as_array().unwrap().len() < wide.len());
    assert!(at.to_string().len() < 96 * 1024);

    let steps: Vec<_> = (0..60)
        .map(|i| {
            json!({
                "id":format!("{}{}", "s".repeat(850), i), "kind":"http", "method":"GET",
                "url":"https://example.invalid", "exports":[{"name":"item","path":"$.n"}]
            })
        })
        .collect();
    let doc = json!({"schema_version":2,"flow":{"name":"steps","steps":steps}});
    let graph = explain(&mut host, &doc);
    assert_eq!(graph["valid"], true);
    assert_eq!(graph["truncated"], true);
    assert!(graph.to_string().len() < 96 * 1024);
    let focus = host.tool(
        "explain_flow",
        json!({"document":doc, "step_id":steps[59]["id"]}),
    );
    assert_eq!(focus["truncated"], false);
    assert_eq!(
        focus["steps"][0]["outputs"][0]["origin"]["step_id"],
        steps[59]["id"]
    );
    host.finish();
}

#[test]
fn legacy_inspection_propagates_through_reads_and_both_kinds_of_collect() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let doc = json!({"schema_version":1,"flow":{"name":"credentials","steps":[
        {"kind":"for_each","id":"batch","as":"row","items":{"literal":[1]},"steps":[
            {"id":"seed","request":{"kind":"http","method":"GET","url":{"literal":"https://example.invalid"}},
             "exports":[{"name":"token","path":"$.v"},{"name":"public","path":"$.ok"}]},
            {"id":"copy","request":{"kind":"http","method":"GET","url":{"output":{"step":"seed","name":"token"}}},
             "exports":[{"name":"result","path":"$.out"}]}],
         "exports":[{"name":"values","collect":{"step":"seed","name":"token"}},
            {"name":"replies","collect":{"step":"copy","name":"result"}},
            {"name":"safe","collect":{"step":"seed","name":"public"}}]},
        {"id":"later","request":{"kind":"http","method":"GET","url":{"output":{"step":"batch","name":"replies"}}},
         "exports":[{"name":"reply","path":"$.reply"}]}
    ]}});
    let [visible, graph] = both(&mut host, &doc);
    assert_eq!(graph["valid"], true, "{graph}");
    let inner = scope(&mut host, &doc, "flow.steps[0].steps[2]");
    for (at, name, sensitive) in [
        (&inner, "seed.token", true),
        (&inner, "copy.result", true),
        (&inner, "seed.public", false),
        (&visible, "batch.values", true),
        (&visible, "batch.replies", true),
        (&visible, "later.reply", true),
        (&visible, "batch.safe", false),
    ] {
        assert_eq!(candidate(at, name)["sensitive"], sensitive, "{name}");
        let declaration = graph["steps"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["outputs"].as_array().unwrap())
            .find(|v| v["name"] == name)
            .unwrap();
        assert_eq!(declaration["sensitive"], sensitive, "{name}");
    }
    assert_eq!(
        edge(&graph, "copy.result", "flow.steps[0].exports[1].collect")["producer"]["sensitive"],
        true
    );
    host.finish();
}

#[test]
fn repeat_feedback_survives_unrelated_reference_errors_and_clean_cycles() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = json!({"schema_version":2,"flow":{"name":"feedback","inputs":[{"name":"secret_arg","sensitive":true}],
        "steps":[{"kind":"repeat_until","id":"poll","max_iterations":4,"timeout_ms":100,"interval_ms":1,
        "carry":[{"name":"x","initial":"start","from":{"step":"relay","name":"reply"}},
            {"name":"y","initial":"start","from":{"step":"send","name":"result"}},
            {"name":"z","initial":"start","from":{"step":"clean","name":"result"}}],
        "steps":[{"kind":"http","method":"GET","id":"read","url":{"input":"x"},"exports":[{"name":"derived","path":"$.v"}]},
            {"kind":"http","method":"GET","id":"relay","url":{"input":"y"},"exports":[{"name":"reply","path":"$.v"}]},
            {"kind":"http","method":"GET","id":"send","url":{"input":"secret_arg"},"exports":[{"name":"result","path":"$.v"}]},
            {"kind":"http","method":"GET","id":"clean","url":{"input":"z"},"exports":[{"name":"result","path":"$.v"}]}],
        "until":{"eq":[{"input":"x"},"done"]}},
        {"id":"broken","kind":"http","method":"GET","url":{"input":"absent"}}]}});
    for valid in [false, true] {
        let at = scope(&mut host, &doc, "flow.steps[0].steps[4]");
        assert_eq!(at["valid"], valid, "{at}");
        if !valid {
            assert_eq!(at["diagnostics"][0]["code"], "UnknownInput", "{at}");
        }
        for name in ["x", "y", "read.derived", "relay.reply", "send.result"] {
            assert_eq!(candidate(&at, name)["sensitive"], true, "{name}: {at}");
        }
        for name in ["z", "clean.result"] {
            assert_eq!(candidate(&at, name)["sensitive"], false, "{name}");
        }
        doc["flow"]["steps"].as_array_mut().unwrap().pop();
    }
    host.finish();
}

#[test]
fn positional_wire_structs_are_rejected_by_validation_and_both_tools() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut reject = |doc: &Value| {
        for reply in [
            validate(&mut host, doc),
            scope(&mut host, doc, "flow.outputs"),
            explain(&mut host, doc),
        ] {
            assert_eq!(reply["valid"], false, "accepted {doc}");
            assert!(!reply["diagnostics"].as_array().unwrap().is_empty());
        }
    };
    for version in [1, 2] {
        let url = json!({"literal":"https://example.invalid"});
        let api = json!({"parameters":["x"],"request":{"method":"GET","url":{"input":"x"}}});
        let mut doc = json!({"schema_version":version,"apis":{"call":api},"flow":{"name":"named",
            "inputs":[{"name":"x"}],"steps":[],"outputs":[{"name":"out","value":{"input":"x"}}]}});
        let http = json!({"kind":"http","method":"GET","url":url});
        let mut first = if version == 1 {
            json!({"request":http})
        } else {
            http
        };
        first["id"] = json!("a");
        first["exports"] = json!([{"name":"item","path":"$.v"}]);
        let mut second = first.clone();
        second["id"] = json!("b");
        doc["flow"]["steps"] = json!([first, second]);
        for (pointer, value) in [
            ("/flow/inputs/0", json!(["x", 1, false])),
            ("/flow/outputs/0", json!(["out",{"input":"x"}])),
            ("/flow/outputs/0/value", json!({"output":["a","item"]})),
            ("/apis/call", json!([["x"], api["request"]])),
            (
                "/apis/call/request",
                json!(["GET",url,[],{"kind":"none"},{},null]),
            ),
        ] {
            let mut bad = doc.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            reject(&bad);
        }
        for (key, value) in [
            ("headers", json!([[{"literal":"X-Test"},{"input":"x"}]])),
            ("url", json!({"output":["a","item"]})),
            ("options", json!([5000, "follow", 3])),
            ("body", json!(["json",{"input":"x"}])),
        ] {
            let mut bad = doc.clone();
            let step = &mut bad["flow"]["steps"][1];
            let request = if version == 1 {
                &mut step["request"]
            } else {
                step
            };
            request[key] = value;
            reject(&bad);
        }
    }
    let mut doc: Value = yaml_serde::from_str(LOOPS).unwrap();
    for value in [
        json!({"map":[{"input":"item"},"row","idx",2,{"input":"row"}]}),
        json!({"filter":[{"input":"item"},"row",2,{"eq":[{"input":"row"},"a"]}]}),
        json!({"get":[{"input":"item"},["a"],{"input":"enabled"}]}),
    ] {
        let mut bad = doc.clone();
        bad["flow"]["outputs"][0]["value"] = value;
        reject(&bad);
    }
    let sql = "/flow/steps/2/steps/0";
    for (field, value) in [
        (
            "assertions",
            json!([[{"kind":"scalar"},"eq",{"input":"count"}]]),
        ),
        ("exports", json!({"out":[{"kind":"scalar"},false]})),
        ("write_policy", json!([false, false, false, false, []])),
    ] {
        let mut bad = doc.clone();
        bad.pointer_mut(sql).unwrap()[field] = value;
        reject(&bad);
    }
    doc["flow"]["outputs"][0]["value"] = json!({"literal":{"map":[1,2],"output":["a","b"]}});
    assert_eq!(validate(&mut host, &doc)["valid"], true);
    assert_eq!(explain(&mut host, &doc)["valid"], true);
    host.finish();
}

#[test]
fn profile_aliases_share_disclosure_rules_without_restricting_variable_names() {
    let root = tempfile::tempdir().unwrap();
    let mut cmd = command(&root);
    let catalog = root.path().join("catalog.json");
    let aliases = [
        "/p/demo.sqlite",
        "someone:secret@db",
        r"private\db",
        "host:db",
        "user@db",
    ];
    let mut profiles = json!({"本地 目录":{"dialect":"sqlite"}});
    for alias in aliases {
        profiles[alias] = json!({"dialect":"sqlite"});
    }
    fs::write(&catalog, json!({"datasources":profiles}).to_string()).unwrap();
    let mut host = Host::start(cmd.arg("--datasources").arg(catalog));
    let caps = host.tool("get_capabilities", json!({}));
    assert_eq!(caps["datasources"]["truncated"], true);
    assert_eq!(
        caps["datasources"]["profiles"].as_object().unwrap().len(),
        1
    );
    for alias in aliases {
        let doc = json!({"schema_version":2,"datasources":{(alias):{"dialect":"sqlite"}},
            "flow":{"name":"aliases","inputs":[{"name":"变量 @ / :"}],"steps":[
            {"id":"read","kind":"sql","datasource":alias,"dialect":"sqlite","sql":"SELECT ?",
             "params":[{"input":"变量 @ / :"}]}]}});
        let [at, graph] = both(&mut host, &doc);
        assert_eq!(graph["valid"], true, "{graph}");
        assert_eq!(graph["truncated"], true);
        assert!(graph["steps"][0].get("profile").is_none());
        assert_eq!(candidate(&at, "变量 @ / :")["kind"], "input");
        for reply in [&caps, &at, &graph] {
            assert!(!reply.to_string().contains(&json!(alias).to_string()));
        }
    }
    host.finish();
}

#[test]
fn large_literal_arrays_do_not_expand_the_path_index() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let large = json!({"literal":{("k".repeat(16_700)):vec![1;1024]}});
    let mut doc = json!({"schema_version":2,"flow":{"name":"literal",
        "inputs":[{"name":"payload","default":large}],"steps":[{"kind":"iteration_outcome","id":"seed"}],
        "outputs":[{"name":"result","value":{"input":"payload"}}]}});
    assert!((18_000..20_000).contains(&doc.to_string().len()));
    for _ in 0..2 {
        let checked = validate(&mut host, &doc);
        assert_eq!(checked["valid"], true, "{checked}");
        assert!(checked["canonical_yaml"]
            .as_str()
            .unwrap()
            .contains("kkkkkkkkkk"));
        let graph = explain(&mut host, &doc);
        assert_eq!(graph["valid"], true, "{graph}");
        assert!(!graph.to_string().contains("kkkkkkkkkk"));
        assert_eq!(
            candidate(&scope(&mut host, &doc, "flow.outputs"), "payload")["kind"],
            "input"
        );
        doc["flow"]["inputs"][0]["default"] = json!([]);
        doc["flow"]["outputs"][0]["value"] = large.clone();
    }
    host.finish();
}

#[test]
fn empty_flow_still_points_to_broken_output_expressions() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let doc = json!({"schema_version":version,"flow":{"name":"repair","inputs":[{"name":"known"}],
            "steps":[],"outputs":[{"name":"out","value":{"input":"missing"}}]}});
        let reply = explain(&mut host, &doc);
        assert_eq!(reply["valid"], false);
        assert_eq!(
            reply["scope_fields"],
            json!(["flow.outputs[0].value"]),
            "{reply}"
        );
        assert_eq!(reply["next_tool"], "resolve_scope");
        let at = scope(&mut host, &doc, "flow.outputs[0].value");
        assert_eq!(candidate(&at, "known")["kind"], "input");
    }
    host.finish();
}

#[test]
fn diagnostic_truncation_preserves_a_late_duplicate_declaration() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let step = if version == 1 {
            json!({"id":"first","request":{"kind":"http","method":"GET","url":{"literal":"https://example.invalid"}}})
        } else {
            json!({"kind":"iteration_outcome","id":"first"})
        };
        let mut outputs: Vec<_> = (0..45)
            .map(|i| json!({"name":format!("out{i}"),"value":{"input":format!("x{i}")}}))
            .collect();
        outputs.push(json!({"name":"out0","value":{"literal":1}}));
        let doc = json!({"schema_version":version,"flow":{"name":"duplicate","steps":[step],"outputs":outputs}});
        for reply in both(&mut host, &doc) {
            assert_eq!(reply["truncated"], true);
            let errors = reply["diagnostics"].as_array().unwrap();
            assert_eq!(errors.len(), 32);
            assert!(
                errors.iter().any(|d| d["code"] == "DuplicateName"),
                "{reply}"
            );
        }
    }
    host.finish();
}

#[test]
fn whole_predicates_and_calc_symbols_are_valid_at_their_insertion_site() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let mut step = json!({"kind":"http","method":"GET","url":{"calc":"n+1"}});
        if version == 1 {
            step = json!({"request":step});
        }
        step["id"] = json!("read");
        step["when"] = json!({"eq":[{"input":"enabled"},{"literal":true}]});
        let huge = "k".repeat(65536);
        let mut doc = json!({"schema_version":version,"flow":{"name":"contexts","steps":[step],"inputs":[
            {"name":"enabled"},{"name":"n"},{"name":huge}]}});
        let predicate = scope(&mut host, &doc, "flow.steps[0].when");
        let operand = scope(&mut host, &doc, "flow.steps[0].when.eq[0]");
        assert_eq!(
            candidate(&operand, "enabled")["reference"],
            json!({"input":"enabled"})
        );
        let reference = &candidate(&predicate, "enabled")["reference"];
        assert_eq!(
            reference,
            &json!({"eq":[{"input":"enabled"},{"literal":true}]})
        );
        doc["flow"]["steps"][0]["when"] = reference.clone();
        let field = if version == 1 {
            "flow.steps[0].request.url.calc"
        } else {
            "flow.steps[0].url.calc"
        };
        let symbols = scope(&mut host, &doc, field);
        assert_eq!(symbols["valid"], true, "{symbols}");
        assert_eq!(symbols["truncated"], true);
        assert!(candidate(&symbols, &huge).is_null());
        let request = &mut doc["flow"]["steps"][0];
        let request = if version == 1 {
            &mut request["request"]
        } else {
            request
        };
        request["url"]["calc"] = candidate(&symbols, "n")["reference"].clone();
        assert_eq!(validate(&mut host, &doc)["valid"], true);
    }
    host.finish();
}

#[test]
fn dotted_api_diagnostics_keep_the_escaped_definition_path() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    for version in [1, 2] {
        let step = if version == 1 {
            json!({"id":"call","request":{"kind":"api","api":"demo.v1"}})
        } else {
            json!({"kind":"iteration_outcome","id":"other"})
        };
        let doc = json!({"schema_version":version,"apis":{"demo.v1":{"request":{"method":"GET","url":{"input":"absent"}}}},
            "flow":{"name":"dotted","steps":[step]}});
        let field = r"apis.demo\.v1.request.url";
        for reply in [
            validate(&mut host, &doc),
            scope(&mut host, &doc, field),
            explain(&mut host, &doc),
        ] {
            let diagnostic = &reply["diagnostics"][0];
            assert_eq!(diagnostic["code"], "UnknownInput", "{reply}");
            let at = &diagnostic["location"];
            assert_eq!(at["api_id"], "demo.v1", "{reply}");
            assert!(at["field"].as_str().unwrap().starts_with(field), "{reply}");
        }
    }
    host.finish();
}
