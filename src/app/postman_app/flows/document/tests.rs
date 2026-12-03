use super::*;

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
