use postman_flow::{
    files::{FileLoader, MergedDocument, ReadBudget},
    multi::{self, CompileOptions, DomainSet},
};
use serde_json::{json, Value};
use std::{fs, path::Path};

fn write(root: &Path, name: &str, value: Value) {
    fs::write(root.join(name), value.to_string()).unwrap();
}
fn step(id: &str) -> Value {
    json!({"id":id,"kind":"iteration_outcome"})
}
fn entry(steps: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"entry","steps":steps}})
}
fn load(root: &Path) -> MergedDocument {
    FileLoader::new(root)
        .unwrap()
        .load("entry.flow.yml")
        .unwrap()
}
fn value(merged: &MergedDocument) -> Value {
    yaml_serde::from_str(&merged.yaml).unwrap()
}
fn compile(merged: &MergedDocument) -> multi::CompiledFlow {
    multi::parse_document(&merged.yaml)
        .unwrap()
        .compile(&CompileOptions::default())
        .unwrap_or_else(|e| panic!("{}", merged.describe(&e)))
}
fn error(root: &Path) -> String {
    match FileLoader::new(root).unwrap().load("entry.flow.yml") {
        Ok(_) => panic!("expected rejection"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn single_file_is_byte_identical_and_uses_the_existing_compiler() {
    let dir = tempfile::tempdir().unwrap();
    let source = "# untouched\nschema_version: 2\nflow: {name: plain, steps: [{id: a, kind: iteration_outcome}]}\n";
    fs::write(dir.path().join("entry.flow.yml"), source).unwrap();
    let merged = load(dir.path());
    assert_eq!(merged.yaml, source);
    assert_eq!(compile(&merged).step_count(), 1);
}

#[test]
fn snapshot_charges_each_loaded_file_once_and_never_parses_a_partial_fragment() {
    let root = tempfile::tempdir().unwrap();
    let main =
        entry(json!([{"include":"part.yml"},{"include":"part.yml","prefix":"again"}])).to_string();
    let part = json!({"flow":{"steps":[step("inner")]}}).to_string();
    fs::write(root.path().join("entry.flow.yml"), &main).unwrap();
    fs::write(root.path().join("part.yml"), &part).unwrap();
    let disk = FileLoader::new(root.path()).unwrap();
    let memory = FileLoader::from_memory(
        [
            ("entry.flow.yml".into(), main.clone()),
            ("part.yml".into(), part.clone()),
        ]
        .into(),
    );
    for loader in [disk, memory] {
        let mut bytes = ReadBudget::new(main.len() + part.len());
        let result = loader.snapshot("entry.flow.yml", &mut bytes).unwrap();
        assert_eq!(bytes.remaining(), 0);
        assert!(!bytes.exceeded());
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.includes.len(), 2);
        assert_eq!(result.includes[1].prefix.as_deref(), Some("again"));
        assert_eq!(compile(&result.merged.unwrap()).step_count(), 2);

        let mut short = ReadBudget::new(main.len() + part.len() - 1);
        let result = loader.snapshot("entry.flow.yml", &mut short).unwrap();
        assert!(short.exceeded());
        assert_eq!(short.remaining(), part.len() - 1);
        assert_eq!(result.files.len(), 1);
        assert_eq!(
            result.merged.err().unwrap().diagnostics()[0].code,
            "IncludeRead"
        );
    }
}

#[test]
fn wide_literals_are_opaque_but_keys_named_literal_still_have_origins() {
    let dir = tempfile::tempdir().unwrap();
    let large = json!({"literal":{("k".repeat(16_700)):vec![1;1024]}});
    let fragment = json!({"flow":{
        "inputs":[{"name":"payload","default":large}],
        "steps":[step("local")],
        "outputs":[{"name":"out","value":{"object":{"literal":{"step":"local","output":"failure_count"}}}}]
    }});
    write(dir.path(), "part.yml", fragment);
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let doc = value(&merged);
    assert_eq!(doc["flow"]["inputs"][0]["default"], large);
    let field = "flow.outputs[0].value.object.literal";
    assert_eq!(merged.field_origin(field), Some(("part.yml", field)));
    assert_eq!(
        doc["flow"]["outputs"][0]["value"]["object"]["literal"]["step"],
        "p_local"
    );
    assert_eq!(compile(&merged).step_count(), 1);
}

#[test]
fn virtual_snapshot_and_workspace_compose_the_same_example() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/includes");
    let workspace = FileLoader::new(&root).unwrap();
    let names = [
        "entry.flow.yml",
        "a.yml",
        "b.yml",
        "common.yml",
        "steps.yml",
    ];
    let files = names
        .into_iter()
        .map(|name| (name.to_owned(), workspace.read(name).unwrap()))
        .collect();
    let memory = FileLoader::from_memory(files);
    let merged = memory.load("entry.flow.yml").unwrap();
    assert_eq!(merged.yaml, workspace.load("entry.flow.yml").unwrap().yaml);
    assert_eq!(compile(&merged).step_count(), 4);
    assert!(FileLoader::from_memory(Default::default())
        .read("Cargo.toml")
        .is_err());
}

#[test]
fn virtual_paths_are_validated_even_when_the_exact_key_exists() {
    for name in [
        "",
        ".",
        "/part.yml",
        "./part.yml",
        "../part.yml",
        "sub/../part.yml",
        "sub/./part.yml",
        "sub//part.yml",
        "part.yml/",
        "C:/part.yml",
        "C:part.yml",
        "sub\\part.yml",
        "sub/\0part.yml",
    ] {
        let loader = FileLoader::from_memory([(name.into(), "{}".into())].into());
        let reason = loader.read(name).unwrap_err();
        assert!(reason.starts_with("path must"), "{name:?}: {reason}");
        let error = loader.load(name).err().unwrap().diagnostics().remove(0);
        assert_eq!(error.code, "IncludeRead");
        assert_eq!(error.message, reason);

        let source = json!({"schema_version":2,"includes":name}).to_string();
        let problem = loader.merge(&source, "entry.yml").err().unwrap();
        let diagnostic = &problem.diagnostics()[0];
        if name.ends_with(".yml") {
            assert_eq!(diagnostic.code, "IncludeRead", "{name:?}");
            assert_eq!(diagnostic.message, reason);
        } else {
            assert_eq!(diagnostic.code, "IncludePath", "{name:?}");
        }
    }
}

#[test]
fn included_get_paths_are_checked_before_merge_can_round_numeric_scalars() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "entry.flow.yml",
        json!({
            "schema_version":2,"includes":"part.yml",
            "flow":{"name":"exact indices","steps":[step("state")]}
        }),
    );
    for number in ["0.99999999999999999", "-1e-400", "18446744073709551615.0"] {
        fs::write(dir.path().join("part.yml"), format!(
            "flow:\n  outputs:\n    - name: result\n      value: {{get: {{value: {{literal: []}}, path: [{number}], default: {{literal: true}}}}}}\n"
        )).unwrap();
        let merged = load(dir.path());
        if number == "18446744073709551615.0" {
            compile(&merged);
            assert_eq!(
                value(&merged)["flow"]["outputs"][0]["value"]["get"]["path"][0],
                u64::MAX
            );
        } else {
            let error = multi::parse_document(&merged.yaml).err().unwrap();
            let diagnostics = merged.diagnostics(&error);
            assert_eq!(diagnostics[0].code, "InvalidGetPath");
            assert_eq!(diagnostics[0].location.file.as_deref(), Some("part.yml"));
            assert_eq!(
                diagnostics[0].location.field,
                "flow.outputs[0].value.get.path[0]"
            );
        }
    }
}

#[test]
fn common_a_b_merge_in_order_with_entry_name_and_diamond_deduplication() {
    let dir = tempfile::tempdir().unwrap();
    let common = json!({"flow":{"inputs":[{"name":"n","default":1}],"outputs":[{"name":"answer","value":{"literal":42}}]}});
    write(dir.path(), "common.yml", common);
    for id in ["a", "b"] {
        write(
            dir.path(),
            &format!("{id}.yml"),
            json!({"includes":"common.yml","flow":{"name":"ignored","steps":[step(id)]}}),
        );
    }
    let mut e = entry(json!([step("last")]));
    e["includes"] = json!(["common.yml", "a.yml", "b.yml"]);
    write(dir.path(), "entry.flow.yml", e);
    let merged = load(dir.path());
    assert_eq!(
        value(&merged),
        json!({"schema_version":2,"flow":{"name":"entry","inputs":[{"name":"n","default":1}],"outputs":[{"name":"answer","value":{"literal":42}}],"steps":[step("a"),step("b"),step("last")]}})
    );
    assert_eq!(compile(&merged).step_count(), 3);
}

#[test]
fn inline_expansion_preserves_before_and_after_positions_in_both_loop_kinds() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"inputs":[{"name":"n","default":1}],"steps":[step("inside")]}}),
    );
    let mut e = entry(json!([
        step("before"), {"include":"part.yml"}, step("after"),
        {"id":"each","kind":"for_each","items":{"literal":[1]},"as":"item","max_iterations":1,
         "steps":[step("first"),{"include":"part.yml","prefix":"loop"},step("last")],
         "exports":[{"name":"count","collect":{"step":"loop_inside","output":"failure_count"}}]},
        {"id":"poll","kind":"repeat_until","max_iterations":1,"interval_ms":1,"timeout_ms":20,
         "steps":[{"include":"part.yml","prefix":"poll"}],"until":{"eq":[{"literal":1},{"literal":1}]},
         "carry":[{"name":"count","initial":{"literal":0},"from":{"step":"poll_inside","name":"failure_count"}}]}
    ]));
    e["includes"] = json!([]);
    write(dir.path(), "entry.flow.yml", e);
    let merged = load(dir.path());
    let v = value(&merged);
    assert_eq!(v["flow"]["steps"][1]["id"], "inside");
    assert_eq!(v["flow"]["steps"][2]["id"], "after");
    assert_eq!(v["flow"]["steps"][3]["steps"][1]["id"], "loop_inside");
    assert_eq!(v["flow"]["steps"][4]["steps"][0]["id"], "poll_inside");
    for path in [
        "flow.steps[1].id",
        "flow.steps[3].steps[1].id",
        "flow.steps[4].steps[0].id",
    ] {
        assert_eq!(
            merged.field_origin(path),
            Some(("part.yml", "flow.steps[0].id"))
        );
    }
    assert_eq!(merged.field_origin("flow.steps[1].missing"), None);
    assert_eq!(v["flow"]["inputs"].as_array().unwrap().len(), 1);
    assert_eq!(compile(&merged).step_count(), 5);
}

#[test]
fn prefixed_coordinates_and_dotted_node_ids_have_distinct_origins() {
    for version in [2, 1] {
        if version == 1 && !cfg!(feature = "http") {
            continue;
        }
        for (x, other, file, field) in [
            (
                json!("bad"),
                json!({"x":1,"y":2}),
                "part.yml",
                "editor.nodes.a.x",
            ),
            (json!(1), json!("bad"), "entry.yml", r"editor.nodes.p_a\.x"),
            (
                json!(1),
                json!({"x":1,"y":"bad"}),
                "entry.yml",
                r"editor.nodes.p_a\.x.y",
            ),
        ] {
            let entry = json!({
                "schema_version":version, "includes":[{"path":"part.yml","prefix":"p"}],
                "flow":{"name":"layout"}, "editor":{"nodes":{"p_a.x":other}}
            });
            let child = if version == 1 {
                json!({"id":"a","request":{"kind":"http","method":"GET","url":{"literal":"https://example.test/"}}})
            } else {
                step("a")
            };
            let part = json!({
                "flow":{"steps":[child]}, "editor":{"nodes":{"a":{"x":x,"y":2}}}
            });
            let loader = FileLoader::from_memory(
                [
                    ("entry.yml".into(), entry.to_string()),
                    ("part.yml".into(), part.to_string()),
                ]
                .into(),
            );
            let merged = loader.load("entry.yml").unwrap();
            let problem = multi::parse_document(&merged.yaml).err().unwrap();
            let d = &merged.diagnostics(&problem)[0];
            assert_eq!(d.location.file.as_deref(), Some(file), "v{version} {d:?}");
            assert_eq!(d.location.field, field, "v{version} {d:?}");
            assert_eq!(
                merged.field_origin("editor.nodes.p_a.x"),
                Some(("part.yml", "editor.nodes.a.x"))
            );
            assert_eq!(
                merged.field_origin(r"editor.nodes.p_a\.x"),
                Some(("entry.yml", r"editor.nodes.p_a\.x"))
            );
        }
    }
}

#[test]
fn batch_diagnostics_keep_each_original_step_index() {
    let steps = vec![step("same"); 1_000];
    let loader = FileLoader::from_memory(
        [
            (
                "entry.yml".into(),
                entry(json!([step("same"), {"include":"part.yml"}])).to_string(),
            ),
            (
                "part.yml".into(),
                json!({"flow":{"steps":steps}}).to_string(),
            ),
        ]
        .into(),
    );
    let merged = loader.load("entry.yml").unwrap();
    let problem = multi::parse_document(&merged.yaml)
        .unwrap()
        .compile(&CompileOptions::default())
        .err()
        .unwrap();
    let diagnostics = merged.diagnostics(&problem);
    assert_eq!(diagnostics.len(), steps.len());
    for (i, d) in diagnostics.iter().enumerate() {
        assert_eq!(d.code, "DuplicateName");
        assert_eq!(d.location.file.as_deref(), Some("part.yml"));
        assert_eq!(d.location.field, format!("flow.steps[{i}].id"));
    }
}

#[test]
fn default_never_renames_or_deduplicates_steps_and_compiler_reports_the_source() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("same")]}}),
    );
    let mut e = entry(json!([step("same")]));
    e["includes"] = json!("part.yml");
    write(dir.path(), "entry.flow.yml", e);
    let merged = load(dir.path());
    let v = value(&merged);
    assert_eq!(v["flow"]["steps"][0], v["flow"]["steps"][1]);
    let problem = multi::parse_document(&merged.yaml)
        .unwrap()
        .compile(&Default::default())
        .err()
        .unwrap();
    let ds = merged.diagnostics(&problem);
    assert_eq!(ds[0].code, "DuplicateName");
    assert_eq!(ds[0].location.file.as_deref(), Some("entry.flow.yml"));
    assert_eq!(ds[0].location.field, "flow.steps[0].id");
}

#[test]
fn prefix_rewrites_local_references_calc_collect_carry_and_layout_only() {
    let dir = tempfile::tempdir().unwrap();
    let fragment = json!({"flow":{
        "inputs":[{"name":"literal_data","default":{"step":"local","output":"failure_count","calc":"local.failure_count"}}],
        "steps":[step("local"), {"id":"next","kind":"iteration_outcome","when":{"eq":[{"calc":"local.failure_count + caller.failure_count"},{"literal":0}]}},
            {"id":"each","kind":"for_each","items":{"array":[{"step":"local","output":"failure_count"}]},"as":"item","max_iterations":1,
             "steps":[step("child")],"exports":[{"name":"counts","collect":{"step":"child","name":"failure_count"}}]},
            {"id":"poll","kind":"repeat_until","max_iterations":1,"interval_ms":1,"timeout_ms":20,"steps":[step("probe")],
             "until":{"eq":[{"calc":"probe.failure_count"},{"literal":0}]},
             "carry":[{"name":"count","initial":{"output":{"step":"local","name":"failure_count"}},"from":{"step":"probe","output":"failure_count"}}]}],
        "outputs":[{"name":"result","value":{"object":{"inside":{"output":{"step":"local","name":"failure_count"}},"outside":{"step":"caller","output":"failure_count"},"literal":{"literal":{"step":"local","output":"failure_count","calc":"local.failure_count"}},"calc":{"concat":[{"calc":"local.failure_count"}]}}}}]
    },"editor":{"nodes":{"local":{"x":1,"y":2},"caller":{"x":3,"y":4}}}});
    write(dir.path(), "part.yml", fragment.clone());
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([step("caller"),{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    let steps = &v["flow"]["steps"];
    assert_eq!(steps[1]["id"], "p_local");
    assert_eq!(
        steps[2]["when"]["eq"][0]["calc"],
        "p_local.failure_count + caller.failure_count"
    );
    assert_eq!(steps[3]["exports"][0]["collect"]["step"], "p_child");
    assert_eq!(steps[4]["carry"][0]["from"]["step"], "p_probe");
    assert_eq!(steps[4]["carry"][0]["initial"]["output"]["step"], "p_local");
    assert_eq!(v["flow"]["inputs"], fragment["flow"]["inputs"]);
    let out = &v["flow"]["outputs"][0]["value"]["object"];
    assert_eq!(out["outside"]["step"], "caller");
    assert_eq!(out["inside"]["output"]["step"], "p_local");
    assert_eq!(out["calc"]["concat"][0]["calc"], "p_local.failure_count");
    assert_eq!(
        out["literal"],
        fragment["flow"]["outputs"][0]["value"]["object"]["literal"]
    );
    assert_eq!(v["editor"]["nodes"]["p_local"], json!({"x":1,"y":2}));
    assert_eq!(v["editor"]["nodes"]["caller"], json!({"x":3,"y":4}));
    compile(&merged);
}

#[test]
fn prefix_rewrites_nested_get_sources_and_defaults_without_touching_path_keys_or_literals() {
    let dir = tempfile::tempdir().unwrap();
    let expr = json!({"get":{
        "value":{"object":{
            "step":{"step":"local","output":"failure_count"},
            "output":{"get":{"value":{"array":[{"step":"local","output":"has_failure"}]},"path":[0]}},
            "literal":{"literal":{"step":"local","output":"failure_count"}}
        }},
        "path":["local.failure_count","step","output","a.b/c","0",0],
        "default":{"get":{"value":{"step":"local","output":"failures"},"path":[],
            "default":{"object":{"local":{"step":"local","output":"failure_count"}}}}}
    }});
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("local")],"outputs":[{"name":"result","value":expr}]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    let out = &v["flow"]["outputs"][0]["value"]["get"];
    assert_eq!(out["value"]["object"]["step"]["step"], "p_local");
    assert_eq!(
        out["value"]["object"]["output"]["get"]["value"]["array"][0]["step"],
        "p_local"
    );
    assert_eq!(
        out["value"]["object"]["literal"],
        expr["get"]["value"]["object"]["literal"]
    );
    assert_eq!(out["path"], expr["get"]["path"]);
    assert_eq!(out["default"]["get"]["value"]["step"], "p_local");
    assert_eq!(
        out["default"]["get"]["default"]["object"]["local"]["step"],
        "p_local"
    );
    compile(&merged);
}

#[test]
fn prefix_rewrites_all_merge_operands_including_overwritten_and_default_branches() {
    let dir = tempfile::tempdir().unwrap();
    let expr = json!({"merge":[
        {"object":{
            "step":{"step":"local","output":"failure_count"},
            "literal":{"literal":{"step":"local","output":"failure_count"}},
            "local.failure_count":{"get":{"value":{"array":[{"step":"local","output":"failure_count"}]},"path":[0]}}
        }},
        {"object":{
            "step":{"literal":null},
            "nested":{"get":{"value":{"literal":{}},"path":[],"default":{"merge":[{"object":{"n":{"step":"local","output":"failure_count"}}}]}}}
        }}
    ]});
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("local")],"outputs":[{"name":"result","value":expr}]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let value = value(&merged);
    let out = &value["flow"]["outputs"][0]["value"]["merge"];
    assert_eq!(out[0]["object"]["step"]["step"], "p_local");
    assert_eq!(
        out[0]["object"]["literal"],
        expr["merge"][0]["object"]["literal"]
    );
    assert_eq!(
        out[0]["object"]["local.failure_count"]["get"]["value"]["array"][0]["step"],
        "p_local"
    );
    assert_eq!(
        out[0]["object"]["local.failure_count"]["get"]["path"],
        json!([0])
    );
    assert_eq!(
        out[1]["object"]["nested"]["get"]["default"]["merge"][0]["object"]["n"]["step"],
        "p_local"
    );
    compile(&merged);
}

#[test]
fn nested_prefixes_compose_and_calculations_handle_hyphens_and_backticks() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "leaf.yml",
        json!({"flow":{"steps":[step("local-id"),{"id":"after","kind":"iteration_outcome","when":{"eq":[{"calc":"`local-id.failure_count` + local-id.failure_count + `call\\-er.failure_count`"},{"literal":0}]}}]}}),
    );
    write(
        dir.path(),
        "middle.yml",
        json!({"includes":[{"path":"leaf.yml","prefix":"inner"}]}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([step("call-er"),{"include":"middle.yml","prefix":"outer"}])),
    );
    let merged = load(dir.path());
    assert_eq!(value(&merged)["flow"]["steps"][2]["when"]["eq"][0]["calc"], "`outer_inner_local-id.failure_count` + outer_inner_local-id.failure_count + `call\\-er.failure_count`");
    compile(&merged);
}

#[test]
fn prefix_preserves_dotted_inputs_declared_in_any_fragment() {
    for declaration in ["part.yml", "entry.flow.yml", "later.yml"] {
        let dir = tempfile::tempdir().unwrap();
        let mut part = json!({"flow":{"steps":[step("local")],"outputs":[
            {"name":"input","value":{"calc":"local.failure_count + `local.failure_count`"}},
            {"name":"step","value":{"step":"local","output":"failure_count"}}
        ]}});
        let mut root = entry(json!([]));
        root["includes"] = json!([{"path":"part.yml","prefix":"p"},"later.yml"]);
        let mut later = json!({"flow":{}});
        let declared = match declaration {
            "part.yml" => &mut part,
            "entry.flow.yml" => &mut root,
            _ => &mut later,
        };
        declared["flow"]["inputs"] = json!([{"name":"local.failure_count","default":7}]);
        write(dir.path(), "part.yml", part);
        write(dir.path(), "later.yml", later);
        write(dir.path(), "entry.flow.yml", root);
        let merged = load(dir.path());
        let v = value(&merged);
        assert_eq!(
            v["flow"]["outputs"][0]["value"]["calc"], "local.failure_count + `local.failure_count`",
            "{declaration}"
        );
        assert_eq!(v["flow"]["outputs"][1]["value"]["step"], "p_local");
        let plan = compile(&merged);
        let events = futures::executor::block_on(async {
            use futures::StreamExt;
            postman_flow::kernel::execute_flow(
                plan.typed_plan().unwrap().clone(),
                Default::default(),
            )
            .unwrap()
            .collect::<Vec<_>>()
            .await
        });
        let postman_flow::kernel::FlowEvent::FlowFinished { report } = events.last().unwrap()
        else {
            panic!("missing report")
        };
        assert_eq!(
            report.outputs["input"].to_json(),
            json!({"$flow":"decimal","value":"14"})
        );
        assert_eq!(report.outputs["step"].to_json(), json!(0));
    }
}

#[test]
fn prefix_rewrites_transform_sources_and_bodies_with_lexical_local_names() {
    let dir = tempfile::tempdir().unwrap();
    let expr = json!({"map":{
        "items":{"array":[{"calc":"1e2-local.failure_count"}]},
        "as":"local.failure_count","index_as":"local.has_failure","max_items":1,
        "value":{"object":{
            "local.failure_count":{"calc":"local.failure_count + local.has_failure"},
            "direct":{"step":"local","output":"failure_count"},
            "nested":{"map":{"items":{"array":[{"calc":"local.failure_count"}]},"as":"local.failure_count","max_items":1,
                "value":{"calc":"local.failure_count + local.has_failure"}}},
            "selected":{"filter":{"items":{"array":[{"step":"local","output":"failure_count"}]},"as":"local.failure_count","max_items":1,
                "where":{"eq":[{"calc":"local.failure_count"},{"step":"local","output":"failure_count"}]}}},
            "literal":{"literal":{"map":{"as":"local.failure_count","value":{"calc":"local.failure_count"}}}}
        }}
    }});
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("local")],"outputs":[
            {"name":"result","value":expr},{"name":"outer","value":{"calc":"local.failure_count"}}
        ]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    let mapping = &v["flow"]["outputs"][0]["value"]["map"];
    assert_eq!(
        mapping["items"]["array"][0]["calc"],
        "1e2-p_local.failure_count"
    );
    assert_eq!(mapping["as"], "local.failure_count");
    assert_eq!(mapping["index_as"], "local.has_failure");
    let fields = &mapping["value"]["object"];
    assert_eq!(
        fields["local.failure_count"]["calc"],
        "local.failure_count + local.has_failure"
    );
    assert_eq!(fields["direct"]["step"], "p_local");
    assert_eq!(
        fields["nested"]["map"]["items"]["array"][0]["calc"],
        "local.failure_count"
    );
    assert_eq!(
        fields["nested"]["map"]["value"]["calc"],
        "local.failure_count + local.has_failure"
    );
    assert_eq!(
        fields["selected"]["filter"]["items"]["array"][0]["step"],
        "p_local"
    );
    assert_eq!(
        fields["selected"]["filter"]["where"]["eq"][0]["calc"],
        "local.failure_count"
    );
    assert_eq!(
        fields["selected"]["filter"]["where"]["eq"][1]["step"],
        "p_local"
    );
    assert_eq!(fields["literal"], expr["map"]["value"]["object"]["literal"]);
    assert_eq!(
        v["flow"]["outputs"][1]["value"]["calc"],
        "p_local.failure_count"
    );
    compile(&merged);
}

#[test]
fn prefix_rejects_calculation_rewrites_that_would_capture_a_transform_local() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["p_local.failure_count", "p_local.has_failure"] {
        write(
            dir.path(),
            "part.yml",
            json!({"flow":{"steps":[step("local")],"outputs":[
                {"name":"result","value":{"map":{"items":{"literal":[1]},"as":"p_local.failure_count","index_as":"p_local.has_failure","max_items":1,
                    "value":{"calc":name.trim_start_matches("p_")}}}}
            ]}}),
        );
        write(
            dir.path(),
            "entry.flow.yml",
            entry(json!([{"include":"part.yml","prefix":"p"}])),
        );
        let problem = error(dir.path());
        assert!(
            problem.contains("IncludeConflict")
                && problem.contains("part.yml")
                && problem.contains("calc"),
            "{problem}"
        );
    }
}

#[test]
fn prefix_scientific_numbers_and_subtraction_follow_the_shared_lexer() {
    let dir = tempfile::tempdir().unwrap();
    let expressions = [
        "1e2-local.failure_count",
        "1e-2-local.failure_count",
        "1E+2-local.failure_count",
        ".5-local.failure_count",
        "1e2-`local.failure_count`",
    ];
    let outputs: Vec<_> = expressions
        .iter()
        .enumerate()
        .map(|(i, calc)| json!({"name":format!("n{i}"),"value":{"calc":calc}}))
        .collect();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("local")],"outputs":outputs}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    for (i, calc) in expressions.iter().enumerate() {
        assert_eq!(
            value(&merged)["flow"]["outputs"][i]["value"]["calc"],
            calc.replace("local.", "p_local.")
        );
    }
    compile(&merged);
}

#[test]
fn prefix_bounds_calculation_scanning_before_compilation() {
    let dir = tempfile::tempdir().unwrap();
    for calc in [vec!["a"; 20_000].join("-"), "a".repeat(65_537)] {
        write(
            dir.path(),
            "part.yml",
            json!({"flow":{"steps":[step("local")],"outputs":[{"name":"n","value":{"calc":calc}}]}}),
        );
        write(
            dir.path(),
            "entry.flow.yml",
            entry(json!([{"include":"part.yml","prefix":"p"}])),
        );
        let e = error(dir.path());
        assert!(
            e.contains("InvalidExpression") && e.contains("part.yml") && e.contains("calc"),
            "{e}"
        );
    }
}

#[test]
fn prefix_respects_loop_scopes_without_leaking_them_to_outer_expressions() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[
            step("local"),
            {"id":"each","kind":"for_each","items":{"array":[{"calc":"local.failure_count"}]},
             "as":"local.failure_count","index_as":"local.has_failure","max_iterations":1,
             "steps":[{"id":"child","kind":"iteration_outcome","when":{"eq":[
                 {"calc":"local.failure_count + local.has_failure"},{"literal":0}]}}]},
            {"id":"poll","kind":"repeat_until","max_iterations":1,"interval_ms":1,"timeout_ms":20,
             "carry":[{"name":"local.failure_count","initial":{"calc":"local.failure_count"},
                       "from":{"step":"probe","output":"failure_count"}}],
             "steps":[step("probe")],"until":{"eq":[{"calc":"local.failure_count"},{"literal":0}]}},
            {"id":"after","kind":"iteration_outcome","when":{"eq":[{"calc":"local.failure_count"},{"literal":0}]}}
        ]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    let steps = &v["flow"]["steps"];
    assert_eq!(
        steps[1]["items"]["array"][0]["calc"],
        "p_local.failure_count"
    );
    assert_eq!(
        steps[1]["steps"][0]["when"]["eq"][0]["calc"],
        "local.failure_count + local.has_failure"
    );
    assert_eq!(
        steps[2]["carry"][0]["initial"]["calc"],
        "p_local.failure_count"
    );
    assert_eq!(steps[2]["until"]["eq"][0]["calc"], "local.failure_count");
    assert_eq!(steps[3]["when"]["eq"][0]["calc"], "p_local.failure_count");
    compile(&merged);
}

#[test]
fn prefix_inherits_locals_from_the_loop_containing_an_include() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("local"),
            {"id":"check","kind":"iteration_outcome","when":{"eq":[{"calc":"local.failure_count"},{"literal":0}]}}
        ]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([
            {"id":"each","kind":"for_each","items":{"literal":[0]},"as":"local.failure_count","max_iterations":1,
             "steps":[{"include":"part.yml","prefix":"each"}]},
            {"id":"poll","kind":"repeat_until","max_iterations":1,"interval_ms":1,"timeout_ms":20,
             "carry":[{"name":"local.failure_count","initial":{"literal":0},"from":{"step":"poll_local","output":"failure_count"}}],
             "until":{"eq":[{"calc":"local.failure_count"},{"literal":0}]},
             "steps":[{"include":"part.yml","prefix":"poll"}]},
            {"include":"part.yml","prefix":"outer"}
        ])),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    for i in 0..2 {
        assert_eq!(
            v["flow"]["steps"][i]["steps"][1]["when"]["eq"][0]["calc"],
            "local.failure_count"
        );
    }
    assert_eq!(
        v["flow"]["steps"][3]["when"]["eq"][0]["calc"],
        "outer_local.failure_count"
    );
    compile(&merged);
}

#[cfg(feature = "http")]
#[test]
fn prefix_respects_dotted_api_parameters_in_their_own_scope() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({
            "apis":{"status":{"parameters":["fetch.n"],"request":{"method":"GET",
                "url":{"concat":[{"literal":"https://example.test/"},{"calc":"fetch.n"}]}}}},
            "flow":{"steps":[
                {"id":"fetch","request":{"kind":"http","method":"GET","url":{"literal":"https://example.test"}},"exports":[{"name":"n","path":"$.n"}]},
                {"id":"call","request":{"kind":"api","api":"status","bindings":{"fetch.n":{"calc":"1e2-fetch.n"}}}}
            ]}
        }),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        json!({"schema_version":1,"includes":[{"path":"part.yml","prefix":"p"}],"flow":{"name":"entry"}}),
    );
    let merged = load(dir.path());
    let v = value(&merged);
    assert_eq!(
        v["apis"]["status"]["request"]["url"]["concat"][1]["calc"],
        "fetch.n"
    );
    assert_eq!(
        v["flow"]["steps"][1]["request"]["bindings"]["fetch.n"]["calc"],
        "1e2-p_fetch.n"
    );
    compile(&merged);
}

#[test]
fn large_named_merges_preserve_order_deduplication_and_first_origin() {
    let dir = tempfile::tempdir().unwrap();
    let inputs: Vec<_> = (0..40_000)
        .map(|i| json!({"name":format!("n{i}")}))
        .collect();
    write(dir.path(), "first.yml", json!({"flow":{"inputs":inputs}}));
    write(
        dir.path(),
        "second.yml",
        json!({"flow":{"inputs":[{"name":"n1"},{"name":"last"}]}}),
    );
    let mut root = entry(json!([step("ok")]));
    root["includes"] = json!(["first.yml", "second.yml"]);
    write(dir.path(), "entry.flow.yml", root.clone());
    let merged = load(dir.path());
    let v = value(&merged);
    let names = v["flow"]["inputs"].as_array().unwrap();
    assert_eq!(names.len(), 40_001);
    for (i, input) in names[..40_000].iter().enumerate() {
        assert_eq!(input["name"], format!("n{i}"));
    }
    assert_eq!(names[40_000]["name"], "last");
    write(
        dir.path(),
        "conflict.yml",
        json!({"flow":{"inputs":[{"name":"n1","default":7}]}}),
    );
    root["includes"]
        .as_array_mut()
        .unwrap()
        .push(json!("conflict.yml"));
    write(dir.path(), "entry.flow.yml", root);
    let e = error(dir.path());
    assert!(e.contains("first.yml") && e.contains("conflict.yml"), "{e}");
    assert!(!e.contains("second.yml"), "{e}");
}

#[test]
fn all_definition_groups_deduplicate_structurally_and_report_both_conflicting_files() {
    for section in ["apis", "datasources", "inputs", "outputs"] {
        let dir = tempfile::tempdir().unwrap();
        let fragment = |v| match section {
            "apis" | "datasources" => json!({section:{"same":{"value":v}}}),
            _ => json!({"flow":{section:[{"name":"same","value":v}]}}),
        };
        write(dir.path(), "a.yml", fragment(json!({"first":1,"second":2})));
        write(dir.path(), "b.yml", fragment(json!({"second":2,"first":1})));
        let mut e = entry(json!([step("ok")]));
        e["includes"] = json!(["a.yml", "b.yml"]);
        write(dir.path(), "entry.flow.yml", e);
        let _ = load(dir.path());
        write(
            dir.path(),
            "b.yml",
            fragment(json!("SYNTHETIC_CIPHERTEXT_DO_NOT_ECHO")),
        );
        let e = error(dir.path());
        assert!(
            e.contains("IncludeConflict")
                && e.contains("a.yml")
                && e.contains("b.yml")
                && e.contains(section),
            "{e}"
        );
        assert!(!e.contains("SYNTHETIC_CIPHERTEXT_DO_NOT_ECHO"));
    }
}

#[test]
fn invalid_versions_shapes_cycles_and_paths_fail_before_compilation() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("part")]}}),
    );
    for path in [
        "../part.yml",
        "/tmp/part.yml",
        "sub/../part.yml",
        "C:/part.yml",
        "sub\\part.yml",
        "https://example.test/part.yml",
    ] {
        let mut e = entry(json!([step("ok")]));
        e["includes"] = json!(path);
        write(dir.path(), "entry.flow.yml", e);
        assert!(error(dir.path()).contains("IncludeRead"));
    }
    for includes in [
        json!(null),
        json!({"path":"part.yml"}),
        json!([{"path":"part.yml","prefix":""}]),
        json!([{"path":"part.yml","prefix":"x-y"}]),
        json!([{"path":"part.yml","extra":true}]),
    ] {
        let mut e = entry(json!([]));
        e["includes"] = includes;
        write(dir.path(), "entry.flow.yml", e);
        assert!(error(dir.path()).contains("entry.flow.yml"));
    }
    write(
        dir.path(),
        "entry.flow.yml",
        json!({"schema_version":2,"includes":"part.yml","flow":{"name":"entry"}}),
    );
    write(dir.path(), "part.yml", json!({"schema_version":1}));
    assert!(error(dir.path()).contains("IncludeVersion"));
    write(dir.path(), "part.yml", json!({"includes":"entry.flow.yml"}));
    assert!(error(dir.path()).contains("entry.flow.yml -> part.yml -> entry.flow.yml"));
    write(
        dir.path(),
        "part.yml",
        json!({"unknown":"SYNTHETIC_CIPHERTEXT_DO_NOT_ECHO"}),
    );
    assert!(!error(dir.path()).contains("SYNTHETIC_CIPHERTEXT_DO_NOT_ECHO"));
}

#[test]
fn depth_count_and_final_expansion_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..17 {
        write(
            dir.path(),
            &format!("f{i}.yml"),
            json!({"includes":format!("f{}.yml",i+1)}),
        );
    }
    let mut e = entry(json!([step("ok")]));
    e["includes"] = json!("f0.yml");
    write(dir.path(), "entry.flow.yml", e.clone());
    assert!(error(dir.path()).contains("IncludeLimit"));
    write(dir.path(), "empty.yml", json!({}));
    e["includes"] = json!(vec!["empty.yml"; 64]);
    write(dir.path(), "entry.flow.yml", e.clone());
    assert!(error(dir.path()).contains("IncludeLimit"));
    let large = "x".repeat(1100 * 1024);
    write(
        dir.path(),
        "a.yml",
        json!({"flow":{"steps":[{"id":"a","kind":"iteration_outcome","name":large}]}}),
    );
    e["includes"] = json!(["a.yml", "a.yml"]);
    write(dir.path(), "entry.flow.yml", e);
    assert!(error(dir.path()).contains("DocumentTooLarge"));
    fs::write(
        dir.path().join("entry.flow.yml"),
        "x".repeat(2 * 1024 * 1024 + 1),
    )
    .unwrap();
    assert!(error(dir.path()).contains("2 MiB"));
}

#[test]
fn prefix_growth_and_layout_collisions_fail_before_overwriting_or_unbounded_allocation() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("a"),step("b")]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"x".repeat(1100*1024)}])),
    );
    assert!(error(dir.path()).contains("DocumentTooLarge"));
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[step("a")]},"editor":{"nodes":{"a":{"x":1,"y":2},"p_a":{"x":3,"y":4}}}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"part.yml","prefix":"p"}])),
    );
    assert!(error(dir.path()).contains("IncludeConflict"));
}

#[test]
fn fragment_syntax_diagnostics_never_echo_values() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([{"include":"bad.yml"}])),
    );
    for source in [
        "flow: [SYNTHETIC_SECRET_286\n",
        "flow: {}\nflow: SYNTHETIC_SECRET_286\n",
        "flow: !custom SYNTHETIC_SECRET_286\n",
    ] {
        fs::write(dir.path().join("bad.yml"), source).unwrap();
        let problem = error(dir.path());
        assert!(problem.contains("bad.yml"));
        assert!(!problem.contains("SYNTHETIC_SECRET_286"));
    }
}

#[test]
fn exactly_sixteen_nested_files_and_sixty_four_loads_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "f14.yml",
        json!({"flow":{"steps":[step("leaf")]}}),
    );
    for i in 0..14 {
        write(
            dir.path(),
            &format!("f{i}.yml"),
            json!({"includes":format!("f{}.yml",i+1)}),
        );
    }
    write(
        dir.path(),
        "entry.flow.yml",
        json!({"schema_version":2,"includes":"f0.yml","flow":{"name":"entry"}}),
    );
    compile(&load(dir.path()));
    write(dir.path(), "empty.yml", json!({}));
    let mut e = entry(json!([step("only")]));
    e["includes"] = json!(vec!["empty.yml"; 63]);
    write(dir.path(), "entry.flow.yml", e);
    compile(&load(dir.path()));
}

#[test]
fn default_prefix_leaves_all_fragment_references_byte_values_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let steps = json!([step("a"),{"id":"b","kind":"iteration_outcome","when":{"eq":[{"calc":"a.failure_count + caller.failure_count"},{"literal":0}]}}]);
    write(dir.path(), "part.yml", json!({"flow":{"steps":steps}}));
    write(
        dir.path(),
        "entry.flow.yml",
        entry(json!([step("caller"),{"include":"part.yml"}])),
    );
    let merged = load(dir.path());
    assert_eq!(
        &value(&merged)["flow"]["steps"].as_array().unwrap()[1..],
        steps.as_array().unwrap()
    );
    compile(&merged);
}

#[cfg(unix)]
#[test]
fn reader_rejects_symlinked_entries_files_and_directories() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(
        outside.path(),
        "part.yml",
        json!({"flow":{"steps":[step("external")]}}),
    );
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("part.yml"),
        dir.path().join("linked.yml"),
    )
    .unwrap();
    for path in ["linked/part.yml", "linked.yml"] {
        let mut e = entry(json!([]));
        e["includes"] = json!(path);
        write(dir.path(), "entry.flow.yml", e);
        assert!(error(dir.path()).contains("symlink"));
    }
    fs::remove_file(dir.path().join("entry.flow.yml")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("part.yml"),
        dir.path().join("entry.flow.yml"),
    )
    .unwrap();
    assert!(error(dir.path()).contains("symlink"));
}

#[test]
fn schema_accepts_include_forms_and_domain_projection_remains_closed() {
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let schema = multi::multi_flow_schema_json(domains);
        let validator = jsonschema::validator_for(&schema).unwrap();
        let mut e = entry(json!([{"include":"part.yml","prefix":"p"}]));
        e["includes"] = json!(["common.yml",{"path":"a.yml","prefix":"a"}]);
        assert!(validator.is_valid(&e));
        e["flow"].as_object_mut().unwrap().remove("steps");
        assert!(validator.is_valid(&e));
        e["includes"] = json!([{"path":"common.yml","prefix":"bad-prefix"}]);
        assert!(!validator.is_valid(&e));
    }
}

#[cfg(feature = "http")]
#[test]
fn v1_public_catalog_inline_prefix_and_shared_schema_work_without_runtime_changes() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "common.yml",
        json!({"apis":{"status":{"request":{"method":"GET","url":{"literal":"https://example.test"}}}}}),
    );
    write(
        dir.path(),
        "part.yml",
        json!({"includes":"common.yml","flow":{"steps":[{"id":"fetch","request":{"kind":"api","api":"status"},"exports":[{"name":"n","path":"$.n"}]},{"id":"next","request":{"kind":"http","method":"GET","url":{"concat":[{"literal":"https://example.test/"},{"calc":"fetch.n"}]}}}]}}),
    );
    let e = json!({"schema_version":1,"includes":"common.yml","flow":{"name":"v1","steps":[{"include":"part.yml","prefix":"p"}]}});
    write(dir.path(), "entry.flow.yml", e.clone());
    let validator = jsonschema::validator_for(
        &serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap(),
    )
    .unwrap();
    assert!(validator.is_valid(&e));
    let merged = load(dir.path());
    assert_eq!(compile(&merged).step_count(), 2);
    assert_eq!(
        value(&merged)["flow"]["steps"][1]["request"]["url"]["concat"][1]["calc"],
        "p_fetch.n"
    );
    assert!(validator.is_valid(&value(&merged)));
}

#[cfg(feature = "http")]
#[test]
fn v1_api_and_binding_errors_identify_their_fragment_fields() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "common.yml",
        json!({"apis":{"status":{"request":{"method":"GET","url":{"input":"absent"}}}}}),
    );
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[{"id":"fetch","request":{"kind":"api","api":"status"}}]}}),
    );
    write(
        dir.path(),
        "entry.flow.yml",
        json!({"schema_version":1,"includes":["common.yml","part.yml"],"flow":{"name":"entry"}}),
    );
    let merged = load(dir.path());
    let problem = multi::parse_document(&merged.yaml)
        .unwrap()
        .compile(&Default::default())
        .err()
        .unwrap();
    let ds = merged.diagnostics(&problem);
    assert_eq!(ds[0].location.file.as_deref(), Some("common.yml"));
    assert_eq!(ds[0].location.field, "apis.status.request.url.parts[0]");
    write(
        dir.path(),
        "common.yml",
        json!({"apis":{"status":{"parameters":["url"],"request":{"method":"GET","url":{"input":"url"}}}}}),
    );
    write(
        dir.path(),
        "part.yml",
        json!({"flow":{"steps":[{"id":"fetch","request":{"kind":"api","api":"status","bindings":{"url":{"input":"absent"}}}}]}}),
    );
    let merged = load(dir.path());
    let problem = multi::parse_document(&merged.yaml)
        .unwrap()
        .compile(&Default::default())
        .err()
        .unwrap();
    let ds = merged.diagnostics(&problem);
    assert_eq!(ds[0].location.file.as_deref(), Some("part.yml"));
    assert_eq!(
        ds[0].location.field,
        "flow.steps[0].request.bindings.url.parts[0]"
    );
}
