use super::*;

#[test]
fn structured_parameters_and_conversion_expressions_preserve_read_only_yaml() {
    let source="schema_version: 2\nflow: {name: Encoding, steps: [{kind: http, id: send, method: POST, url: 'https://example.test', query: [{name: id, value: {to_string: {literal: 7}}}], body: {kind: url_encoded, fields: [{name: value, value: 'a +&'}]}}]}\n";
    let doc = Snapshot::parse(source).unwrap();
    assert_eq!(doc.yaml().unwrap(), source);
    assert!(doc.http.flow.steps.is_empty());
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn pure_assertions_preserve_yaml_and_read_only_metadata() {
    let source = include_str!("../../../../../crates/postman-flow/tests/fixtures/assert.flow.yml");
    let doc = Snapshot::parse(source).unwrap();
    assert_eq!(doc.yaml().unwrap(), source);
    assert!(doc.http.flow.steps.is_empty());
    assert_eq!(doc.summary().unwrap().steps[1].request_kind, "assert");
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn group_and_cleanup_have_lossless_read_only_projection() {
    let source = include_str!("../../../../../crates/postman-flow/tests/fixtures/cleanup.flow.yml");
    let snapshot = Snapshot::parse(source).unwrap();
    assert_eq!(snapshot.yaml().unwrap(), source);
    assert!(snapshot.http.flow.steps.is_empty());
    assert_eq!(snapshot.rows().len(), 1);
    let summary = snapshot.summary().unwrap();
    assert_eq!(summary.steps[0].request_kind, "group");
    assert_eq!(summary.cleanup.len(), 1);
    snapshot.compile(&Default::default()).unwrap();
}

const MIXED: &str = "# keep this comment\nschema_version: 2\ndatasources: {db: {dialect: sqlite}}\nflow:\n  name: 混合流程\n  steps:\n    - id: fetch\n      kind: http\n      method: GET\n      url: https://example.test\n    # SQL formatting must survive HTTP edits\n    - id: read\n      kind: sql\n      datasource: db\n      dialect: sqlite\n      sql: |\n        SELECT 1 AS n\n      exports: {n: {projection: {kind: scalar}}}\n";

#[test]
fn mixed_source_keeps_sql_bytes_while_http_forms_edit_fields() {
    let mut doc = Snapshot::parse(MIXED).unwrap();
    assert_eq!(doc.yaml().unwrap(), MIXED);
    assert_eq!(doc.rows().len(), 2);
    assert_eq!(doc.http.flow.steps.len(), 1);
    let sql = MIXED.split("    # SQL").nth(1).unwrap();
    doc.edit_raw(
        "fetch",
        &StepEdit::Url(postman_flow::TextTemplate::literal("https://changed.test")),
    )
    .unwrap();
    doc.edit_raw("fetch", &StepEdit::Name("Edited HTTP".into()))
        .unwrap();
    let saved = doc.yaml().unwrap();
    assert_eq!(saved.split("    # SQL").nth(1).unwrap(), sql);
    assert!(saved.contains("name: 混合流程"));
    doc.compile(&Default::default()).unwrap();
    assert_eq!(Snapshot::parse(&saved).unwrap().rows().len(), 2);
}

#[test]
fn unknown_steps_and_tags_round_trip_without_weakening_the_compiler() {
    for tail in [
        "    - {id: future, kind: grpc, payload: {odd: [1, null, true]}}\n",
        "    - id: future\n      kind: grpc\n      payload: !future &payload {mode: precise}\n",
    ] {
        let source = format!("{MIXED}{tail}");
        let mut doc = Snapshot::parse(&source).unwrap();
        assert_eq!(doc.yaml().unwrap(), source);
        assert!(doc.compile(&Default::default()).is_err());
        doc.edit_raw("fetch", &StepEdit::Method(HttpMethod::POST))
            .unwrap();
        assert!(doc.yaml().unwrap().ends_with(tail));
        assert!(doc.compile(&Default::default()).is_err());
    }
}

#[test]
fn field_patches_handle_flow_maps_and_remove_conditions() {
    let source = "schema_version: 2\nflow: {name: inline, steps: [{id: fetch, kind: http, method: GET, url: https://example.test, when: {eq: [{literal: 1}, {literal: 1}]}}]}\n";
    let mut doc = Snapshot::parse(source).unwrap();
    doc.edit_raw("fetch", &StepEdit::Condition(None)).unwrap();
    doc.edit_raw("fetch", &StepEdit::Name("Name".into()))
        .unwrap();
    doc.rename("Renamed".into()).unwrap();
    assert_eq!(doc.http.flow.name, "Renamed");
    assert!(doc.http.flow.steps[0].when.is_none());
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn empty_yaml_scalar_can_be_repaired_without_losing_the_document() {
    let mut doc = Snapshot::parse(&MIXED.replace("name: 混合流程", "name:")).unwrap();
    doc.rename("Repaired".into()).unwrap();
    doc.compile(&Default::default()).unwrap();
    assert_eq!(doc.http.flow.name, "Repaired");
}

#[test]
fn replacing_block_fields_keeps_following_comments_and_opaque_steps() {
    let source = MIXED.replace(
        "      url: https://example.test\n",
        "      url: https://example.test\n      headers:\n        - {name: X-Old, value: old}\n",
    );
    let mut doc = Snapshot::parse(&source).unwrap();
    doc.edit_raw(
        "fetch",
        &StepEdit::Headers(vec![(
            postman_flow::TextTemplate::literal("X-New"),
            postman_flow::TextTemplate::literal("新值"),
        )]),
    )
    .unwrap();
    assert_eq!(
        doc.yaml().unwrap().split("    # SQL").nth(1),
        source.split("    # SQL").nth(1)
    );
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn anchored_http_uses_readonly_fallback_and_defaults_resolve_shared_aliases() {
    let source = MIXED.replace("  steps:", "  inputs:\n    - {name: original, default: &shared 42}\n    - {name: alias, default: *shared}\n  steps:")
        .replace("      url: https://example.test", "      url: &endpoint https://example.test");
    let doc = Snapshot::parse(&source).unwrap();
    assert!(doc.http.flow.steps.is_empty());
    assert_eq!(doc.http.flow.inputs[1].default, Some(json!(42)));
    assert_eq!(doc.yaml().unwrap(), source);
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn shared_examples_keep_all_steps_after_http_edits() {
    for source in [
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/api_db_verification.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/binance_price_monitor.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml"),
    ] {
        let mut doc = Snapshot::parse(source).unwrap();
        assert_eq!(doc.rows().len(), doc.summary().unwrap().step_count);
        assert_eq!(doc.yaml().unwrap(), source);
        if let Some(step) = doc.http.flow.steps.first() {
            doc.edit_raw(&step.id.clone(), &StepEdit::Name("Edited HTTP".into())).unwrap();
        }
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn aliased_sensitive_input_keeps_masking() {
    let source = "schema_version: 2\nflow:\n  name: Aliases\n  inputs:\n    - {name: first, default: first-secret, sensitive: &secret true}\n    - {name: second, default: second-secret, sensitive: *secret}\n  steps: [{id: fetch, kind: http, method: GET, url: https://example.test}]\n";
    let snapshot = Snapshot::parse(source).unwrap();
    snapshot.compile(&Default::default()).unwrap();
    assert!(snapshot.summary().unwrap().inputs[1].sensitive);
    assert!(
        snapshot.http.flow.inputs[1].sensitive,
        "Desktop input loses engine sensitivity"
    );
}

#[test]
fn aliased_step_sequence_opens() {
    let source = "schema_version: 2\nflow:\n  name: Aliases\n  inputs: [{name: fixture, default: &steps [{id: fetch, kind: http, method: GET, url: 'https://example.test'}]}]\n  steps: *steps\n";
    postman_flow::multi::parse_document(source)
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let mut snapshot = Snapshot::parse(source).expect("valid compiler document must open");
    assert_eq!(snapshot.rows().len(), 1);
    assert_eq!(snapshot.rows()[0].id, "fetch");
    assert_eq!(snapshot.yaml().unwrap(), source);
    assert!(snapshot.http.flow.steps.is_empty());
    assert!(snapshot
        .step_yaml("fetch")
        .unwrap()
        .contains("https://example.test"));
    assert!(snapshot
        .edit_raw("fetch", &StepEdit::Name("Changed".into()))
        .is_err());
    assert_eq!(snapshot.yaml().unwrap(), source);
    snapshot.rename("Renamed".into()).unwrap();
    assert!(snapshot.yaml().unwrap().contains("steps: *steps"));
    snapshot.compile(&Default::default()).unwrap();
}

#[test]
fn shared_steps_remain_readonly_while_unrelated_http_edits_preserve_aliases() {
    let source = "schema_version: 2\nflow:\n  name: Aliases\n  inputs: [{name: fixture, default: &shared {id: fetch, kind: http, method: GET, url: 'https://example.test'}}]\n  steps:\n    - *shared\n    - {id: other, kind: http, method: GET, url: 'https://other.test'}\n";
    let mut snapshot = Snapshot::parse(source).unwrap();
    assert_eq!(snapshot.rows()[0].id, "fetch");
    assert_eq!(snapshot.http.flow.steps.len(), 1);
    assert_eq!(snapshot.http.flow.steps[0].id, "other");
    assert!(snapshot.step_yaml("fetch").unwrap().contains("kind: http"));
    snapshot
        .edit_raw(
            "other",
            &StepEdit::Url(postman_flow::TextTemplate::literal("https://changed.test")),
        )
        .unwrap();
    assert!(snapshot.yaml().unwrap().contains("    - *shared\n"));
    assert!(snapshot.yaml().unwrap().contains(
        "default: &shared {id: fetch, kind: http, method: GET, url: 'https://example.test'}"
    ));
    snapshot.compile(&Default::default()).unwrap();

    let source = "schema_version: 2\nflow:\n  name: Anchored steps\n  steps: &shared [{id: fetch, kind: http, method: GET, url: https://example.test}]\n";
    let mut snapshot = Snapshot::parse(source).unwrap();
    assert!(snapshot.http.flow.steps.is_empty());
    assert!(snapshot
        .edit_raw("fetch", &StepEdit::Name("Changed".into()))
        .is_err());
    assert_eq!(snapshot.yaml().unwrap(), source);
}

#[test]
fn typed_sensitive_default_keeps_masking() {
    let value =
        postman_flow::kernel::FlowValue::from_json(json!("typed-review-secret")).sensitive();
    let source = json!({"schema_version": 2, "flow": {"name":"Typed input", "inputs":[{"name":"value", "default":{"typed":value.to_typed_json()}}], "steps":[{"id":"fetch", "kind":"http", "method":"GET", "url":"https://example.test"}]}}).to_string();
    let snapshot = Snapshot::parse(&source).unwrap();
    snapshot.compile(&Default::default()).unwrap();
    assert!(snapshot.summary().unwrap().inputs[0].sensitive);
    assert!(
        snapshot.http.flow.inputs[0].sensitive,
        "Typed sensitive default appears unmasked in Inputs"
    );
}

#[test]
fn module_calls_remain_readonly_and_compile_relative_to_saved_flow() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("modules")).unwrap();
    std::fs::write(
        dir.path().join("modules/encode.flow.yml"),
        include_str!("../../../../../crates/postman-flow/tests/fixtures/modules/encode.flow.yml"),
    )
    .unwrap();
    let source =
        include_str!("../../../../../crates/postman-flow/tests/fixtures/modules/entry.flow.yml");
    let doc = Snapshot::parse(source).unwrap();
    assert!(doc.http.flow.steps.is_empty());
    assert_eq!(doc.rows()[0].kind, "subflow");
    assert_eq!(doc.yaml().unwrap(), source);
    let plan = doc
        .compile_at(
            &Default::default(),
            Some(&dir.path().join("entry.flow.yml")),
        )
        .unwrap();
    assert!(plan.steps().contains_key("encode::validate"));
}

#[test]
fn classifications_preserve_lossless_yaml_and_http_steps_are_read_only() {
    let source =
        include_str!("../../../../../crates/postman-flow/tests/fixtures/outcomes.flow.yml");
    let doc = Snapshot::parse(source).unwrap();
    assert_eq!(doc.yaml().unwrap(), source);
    assert!(doc.http.flow.steps.is_empty());
    doc.compile(&Default::default()).unwrap();
    let source="schema_version: 2\nflow: {name: Conditional request, steps: [{id: call, kind: http, method: GET, url: 'https://example.test/', precondition: {condition: {eq: [{literal: false}, {literal: true}]}, reason: Required sample}}]}";
    let doc = Snapshot::parse(source).unwrap();
    assert!(doc.http.flow.steps.is_empty());
    assert_eq!(doc.yaml().unwrap(), source);
}
