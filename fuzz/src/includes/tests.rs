use super::*;
use serde_json::{json, Value};

macro_rules! graph {
    ($name:literal) => {
        include_str!(concat!("../../corpus/file_includes/", $name, ".graph"))
    };
}

fn run(source: &str) -> Result<MergedDocument, Vec<FlowDiagnostic>> {
    let (entry, files) = split(source.as_bytes()).expect("valid graph framing");
    compose(entry, files)
}

fn valid(source: &str) -> Value {
    yaml_serde::from_str(&run(source).unwrap().yaml).unwrap()
}

fn failure(source: &str) -> FlowDiagnostic {
    run(source).err().expect("expected rejection").remove(0)
}

fn ids(steps: &Value) -> Vec<&str> {
    steps
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect()
}

#[test]
fn framing_selects_the_entry_and_rejects_ambiguous_or_oversized_maps() {
    let plain = "# unchanged\nschema_version: 2\nflow: {name: a, steps: [{id: a, kind: iteration_outcome}]}\n";
    assert_eq!(run(plain).unwrap().yaml, plain);
    let (entry, files) =
        split(b"a.yml\r\n--- file ../b.yml\r\n{}\r\n--- file a.yml\r\nxyz").unwrap();
    assert_eq!(entry, "a.yml");
    assert_eq!(files["../b.yml"], "{}");
    assert_eq!(files[entry], "xyz");
    assert_eq!(
        failure("absent.yml\n--- file a.yml\n{}").code,
        "IncludeRead"
    );
    assert!(split(b"a.yml\n--- file a.yml").is_none());
    assert!(split(b"a.yml\n--- file a.yml\n{}\n--- file a.yml\n{}").is_none());
    assert!(split(&vec![b'a'; INPUT_BYTES + 1]).is_none());
    let mut source = "0.yml".to_owned();
    for i in 0..MAX_FILES {
        source.push_str(&format!("{HEADER}{i}.yml\n{{}}"));
    }
    assert_eq!(split(source.as_bytes()).unwrap().1.len(), MAX_FILES);
    source.push_str("\n--- file extra.yml\n{}");
    assert!(split(source.as_bytes()).is_none());
}

#[test]
fn empty_files_can_precede_another_header_with_lf_or_crlf() {
    for newline in ["\n", "\r\n"] {
        let document = [
            "schema_version: 2",
            "flow: {name: demo, steps: [{id: a, kind: iteration_outcome}]}",
        ]
        .join(newline);
        let graph = [
            "entry.yml",
            "--- file first.yml",
            "--- file entry.yml",
            &document,
            "--- file middle.yml",
            "--- file last.yml",
            "",
        ]
        .join(newline);
        let (entry, files) = split(graph.as_bytes()).unwrap();
        assert_eq!(files.len(), 4);
        for name in ["first.yml", "middle.yml", "last.yml"] {
            assert_eq!(files[name], "");
        }
        assert_eq!(compose(entry, files).unwrap().yaml, document);
        let with_include = graph.replace("flow:", &format!("includes: middle.yml{newline}flow:"));
        check_error(&with_include, "IncludeShape", "middle.yml", "$");
    }
}

#[test]
fn diamond_deduplicates_definitions_and_keeps_step_order() {
    let doc = valid(graph!("diamond"));
    let flow = &doc["flow"];
    assert_eq!(flow["name"], "composed");
    assert_eq!(
        flow["inputs"],
        json!([{"name":"label","default":"example"}])
    );
    assert_eq!(
        ids(&flow["steps"]),
        ["first", "second", "state", "again_state"]
    );
}

#[test]
fn nested_prefixes_rewrite_local_references_and_preserve_external_names_and_data() {
    let doc = valid(graph!("nested_prefix"));
    let flow = &doc["flow"];
    assert_eq!(
        ids(&flow["steps"]),
        [
            "call-er",
            "outer_inner_local-id",
            "outer_inner_check",
            "last"
        ]
    );
    assert_eq!(
        flow["steps"][2]["when"]["eq"][0]["calc"],
        r"`outer_inner_local-id.failure_count` + outer_inner_local-id.failure_count + `call\-er.failure_count`"
    );
    let obj = &flow["outputs"][0]["value"]["object"];
    assert_eq!(obj["local"]["output"]["step"], "outer_inner_local-id");
    assert_eq!(obj["external"]["step"], "call-er");
    assert_eq!(obj["data"]["literal"]["step"], "local-id");
    assert_eq!(obj["text"]["literal"]["calc"], "local-id.failure_count");
    assert_eq!(flow["inputs"][0]["default"]["step"], "local-id");
    assert_eq!(
        doc["editor"]["nodes"],
        json!({"outer_inner_local-id":{"x":1,"y":2},"call-er":{"x":3,"y":4}})
    );
}

#[test]
fn loop_bindings_shadow_local_step_outputs_only_inside_their_scope() {
    let doc = valid(graph!("loop_scopes"));
    let steps = &doc["flow"]["steps"];
    let each = &steps[0];
    assert_eq!(
        ids(&each["steps"]),
        [
            "parent_before",
            "parent_row_local",
            "parent_row_check",
            "parent_after"
        ]
    );
    assert_eq!(
        each["steps"][2]["when"]["eq"][0]["calc"],
        "local.failure_count"
    );
    assert_eq!(each["exports"][0]["collect"]["step"], "parent_row_local");
    let poll = &steps[1];
    assert_eq!(poll["carry"][0]["from"]["step"], "parent_poll_local");
    assert_eq!(
        poll["steps"][1]["when"]["eq"][0]["calc"],
        "local.failure_count"
    );
    assert_eq!(poll["until"]["eq"][0]["calc"], "local.failure_count");
    assert_eq!(
        steps[3]["when"]["eq"][0]["calc"],
        "parent_outside_local.failure_count"
    );
}

#[test]
fn api_parameters_are_local_to_the_v1_template() {
    let doc = valid(graph!("api_v1"));
    assert_eq!(
        doc["apis"]["status"]["request"]["url"]["concat"][1]["calc"],
        "fetch.n"
    );
    assert_eq!(
        doc["flow"]["steps"][1]["request"]["bindings"]["fetch.n"]["calc"],
        "1e2-p_fetch.n"
    );
}

fn check_error(source: &str, code: &str, file: &str, field: &str) -> FlowDiagnostic {
    let d = failure(source);
    assert_eq!(d.code, code, "{d:?}");
    assert_eq!(d.location.file.as_deref(), Some(file), "{d:?}");
    assert_eq!(d.location.field, field, "{d:?}");
    d
}

fn check_tampered_diagnostic(source: &str, tamper: impl FnOnce(&mut FlowDiagnostic)) {
    let (entry, files) = split(source.as_bytes()).unwrap();
    let names = files.keys().cloned().collect();
    let merged = FileLoader::from_memory(files).load(entry).unwrap();
    let problem = multi::parse_document(&merged.yaml)
        .and_then(|doc| doc.compile(&CompileOptions::default()))
        .err()
        .unwrap();
    let mut diagnostics = merged.diagnostics(&problem);
    check_diagnostics(&names, &merged, &problem, &diagnostics);
    tamper(&mut diagnostics[0]);
    check_diagnostics(&names, &merged, &problem, &diagnostics);
}

#[test]
#[should_panic(expected = "wrong diagnostic file")]
fn rejects_a_prefixed_step_diagnostic_attributed_to_an_existing_caller() {
    check_tampered_diagnostic(graph!("invalid_step"), |d| {
        d.location.file = Some("entry.yml".into());
    });
}

#[test]
#[should_panic(expected = "wrong diagnostic field")]
fn rejects_a_merged_step_index_in_the_original_fragment() {
    check_tampered_diagnostic(graph!("invalid_step"), |d| {
        d.location.field = "flow.steps[1].kind".into();
    });
}

#[test]
#[should_panic(expected = "wrong diagnostic field")]
fn rejects_a_wrong_v1_binding_subfield() {
    check_tampered_diagnostic(graph!("binding_error_v1"), |d| {
        d.location.field = "flow.steps[0].request.bindings.url.parts[1]".into();
    });
}

#[test]
fn a_dotted_sibling_cannot_capture_a_prefixed_coordinate_error() {
    let graph = graph!("dotted_layout");
    // Use the known source, independent of the merged document's origin map.
    let baseline = failure(&graph.replace("p_a.x:", "other:"));
    assert_eq!(baseline.location.file.as_deref(), Some("part.yml"));
    assert_eq!(baseline.location.field, "editor.nodes.a.x");
    assert_eq!(failure(graph), baseline);
}

#[test]
fn diagnostics_follow_prefixed_steps_back_to_the_original_field() {
    let step = check_error(
        graph!("invalid_step"),
        "UnknownStepKind",
        "part.yml",
        "flow.steps[0].kind",
    );
    assert_eq!(step.location.step_id.as_deref(), Some("p_child"));
    assert_eq!((step.location.line, step.location.column), (None, None));
    let binding = check_error(
        graph!("binding_error_v1"),
        "UnknownInput",
        "steps.yml",
        "flow.steps[0].request.bindings.url.parts[0]",
    );
    assert_eq!(binding.location.step_id.as_deref(), Some("test_fetch"));
    for (graph, owner) in [
        (graph!("duplicate_prefix"), "second.yml"),
        (graph!("collision"), "entry.yml"),
    ] {
        let d = check_error(graph, "DuplicateName", owner, "flow.steps[0].id");
        assert_eq!(d.location.step_id.as_deref(), Some("p_local"));
    }
}

#[test]
fn invalid_graphs_report_the_offending_fragment_and_include_chain() {
    let direct = check_error(graph!("direct_cycle"), "IncludeCycle", "a.yml", "includes");
    assert!(direct.message.contains("a.yml -> a.yml"));
    let indirect = check_error(
        graph!("indirect_cycle"),
        "IncludeCycle",
        "c.yml",
        "includes",
    );
    assert!(indirect
        .message
        .contains("a.yml -> b.yml -> c.yml -> a.yml"));
    let conflict = check_error(
        graph!("conflict"),
        "IncludeConflict",
        "b.yml",
        "datasources.accounts",
    );
    assert!(conflict.message.contains("a.yml"));
    check_error(
        graph!("capture"),
        "IncludeConflict",
        "part.yml",
        "flow.outputs[0].value.calc",
    );
    check_error(
        graph!("layout_conflict"),
        "IncludeConflict",
        "part.yml",
        "$",
    );
    check_error(graph!("missing"), "IncludeRead", "part.yml", "includes");
    check_error(
        graph!("invalid_path"),
        "IncludeRead",
        "entry.yml",
        "includes",
    );
    check_error(
        graph!("invalid_prefix"),
        "IncludePrefix",
        "entry.yml",
        "flow.steps[0].prefix",
    );
    check_error(
        graph!("version_mismatch"),
        "IncludeVersion",
        "part.yml",
        "schema_version",
    );
    check_error(
        graph!("invalid_shape"),
        "IncludeShape",
        "part.yml",
        "flow.steps",
    );
    let syntax = check_error(graph!("malformed"), "Syntax", "part.yml", "$");
    assert!(syntax.location.line.is_some());
}

#[test]
fn depth_and_load_limits_count_the_entry_and_repeated_references() {
    let deep = graph!("depth_limit");
    check_error(deep, "IncludeLimit", "f15.yml", "includes");
    run(&deep.replace("includes: f16.yml\n--- file f16.yml\n", "")).unwrap();
    let repeated = graph!("load_limit");
    check_error(repeated, "IncludeLimit", "entry.yml", "includes[63]");
    run(&repeated.replacen("a.yml, ", "", 1)).unwrap();
}

#[test]
fn source_limit_is_checked_before_parsing_entries_and_fragments() {
    let mut plain =
        "schema_version: 2\nflow: {name: a, steps: [{id: a, kind: iteration_outcome}]}\n#"
            .to_owned();
    plain.push_str(&"x".repeat(DOCUMENT_BYTES - plain.len()));
    assert_eq!(run(&plain).unwrap().yaml.len(), DOCUMENT_BYTES);
    plain.push('x');
    check_error(&plain, "IncludeRead", "entry.yml", "$");
    let graph = format!(
        "e.yml\n--- file e.yml\nschema_version: 2\nincludes: a.yml\n--- file a.yml\n{plain}"
    );
    let d = check_error(&graph, "IncludeRead", "e.yml", "includes");
    assert!(d.message.contains("2 MiB"));
}

#[test]
fn merged_documents_inline_steps_and_prefix_growth_are_bounded() {
    let large = "x".repeat(DOCUMENT_BYTES / 2);
    let fragment = format!("flow: {{steps: [{{id: a, kind: iteration_outcome, name: {large}}}]}}");
    for entry in [
        "includes: [a.yml, a.yml]",
        "flow: {steps: [{include: a.yml}, {include: a.yml}]}",
    ] {
        let graph = format!(
            "e.yml\n--- file e.yml\nschema_version: 2\n{entry}\n--- file a.yml\n{fragment}"
        );
        assert_eq!(failure(&graph).code, "DocumentTooLarge");
    }
    let graph = format!("e.yml\n--- file e.yml\nschema_version: 2\nincludes: [{{path: a.yml, prefix: {large}}}]\n--- file a.yml\nflow: {{steps: [{{id: a}}, {{id: b}}]}}");
    let d = failure(&graph);
    assert_eq!(d.code, "DocumentTooLarge");
    assert!(d.message.contains("Prefixed"));
}
