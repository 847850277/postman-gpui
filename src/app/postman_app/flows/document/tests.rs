use super::*;

#[test]
fn file_includes_are_preserved_without_file_io_or_partial_execution() {
    for version in [1, 2] {
        for body in [
            "includes: missing.yml\nflow: {name: referenced}\n",
            "flow: {name: referenced, steps: [{include: missing.yml, prefix: p}]}\n",
            "flow: {name: referenced, steps: [{id: loop, kind: for_each, items: {literal: []}, as: item, steps: [{include: missing.yml}]}]}\n",
        ] {
            let source = format!("# preserve references\nschema_version: {version}\n{body}");
            let doc = Snapshot::parse(&source).unwrap();
            assert!(doc.is_raw());
            assert_eq!(doc.yaml().unwrap(), source);
            assert!(doc.flow().steps.is_empty());
            let problem = doc.compile(&Default::default()).err().unwrap();
            assert_eq!(problem.diagnostics()[0].code, "FileIncludes");
            assert!(problem.to_string().contains("CLI") || problem.to_string().contains("postman-g"));
            assert!(doc.summary().is_err());
        }
    }
}

const MIXED: &str = "# keep this comment\nschema_version: 2\ndatasources: {db: {dialect: sqlite}}\nflow:\n  name: 混合流程\n  steps:\n    - id: fetch\n      kind: http\n      method: GET\n      url: https://example.test\n    # SQL formatting must survive HTTP edits\n    - id: read\n      kind: sql\n      datasource: db\n      dialect: sqlite\n      sql: |\n        SELECT 1 AS n\n      exports: {n: {projection: {kind: scalar}}}\n";

#[test]
fn mixed_source_keeps_sql_bytes_while_http_forms_edit_fields() {
    let mut doc = Snapshot::parse(MIXED).unwrap();
    assert_eq!(doc.yaml().unwrap(), MIXED);
    assert_eq!(doc.rows().len(), 2);
    assert_eq!(doc.flow().steps.len(), 1);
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
    assert_eq!(doc.flow().name, "Renamed");
    assert!(doc.flow().steps[0].when.is_none());
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn empty_yaml_scalar_can_be_repaired_without_losing_the_document() {
    let mut doc = Snapshot::parse(&MIXED.replace("name: 混合流程", "name:")).unwrap();
    doc.rename("Repaired".into()).unwrap();
    doc.compile(&Default::default()).unwrap();
    assert_eq!(doc.flow().name, "Repaired");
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
    assert!(doc.flow().steps.is_empty());
    assert_eq!(doc.flow().inputs[1].default, Some(json!(42)));
    assert_eq!(doc.yaml().unwrap(), source);
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn shared_examples_keep_all_steps_after_http_edits() {
    const TRANSFORM: &str = include_str!(
        "../../../../../crates/postman-flow/examples/multi_domain/json_transform.flow.yaml"
    );
    for source in [
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/api_db_verification.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/binance_price_monitor.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/json_get.flow.yaml"),
        include_str!("../../../../../crates/postman-flow/examples/multi_domain/json_merge.flow.yaml"),
        TRANSFORM,
    ] {
        let mut doc = Snapshot::parse(source).unwrap();
        assert_eq!(doc.rows().len(), doc.summary().unwrap().step_count);
        assert_eq!(doc.yaml().unwrap(), source);
        let before: serde_json::Value = yaml_serde::from_str(source).unwrap();
        if let Some(step) = doc.flow().steps.first() {
            doc.edit_raw(&step.id.clone(), &StepEdit::Name("Edited HTTP".into())).unwrap();
        }
        doc.compile(&Default::default()).unwrap();
        let saved = doc.yaml().unwrap();
        let after: serde_json::Value = yaml_serde::from_str(&saved).unwrap();
        if source == TRANSFORM {
            let body = before.pointer("/apis/place_order/request/body/value").unwrap();
            // The entire merge includes the nested map/filter and their bindings,
            // predicates, limits and projections. Compilation alone would also
            // accept a silently replaced literal or an empty items expression.
            assert!(body.pointer("/merge/1/object/items/map/items/filter").is_some());
            assert_eq!(after.pointer("/apis/place_order/request/body/value"), Some(body));
            assert!(saved.contains("Edited HTTP"));
        }
    }
}

#[test]
fn aliased_sensitive_input_keeps_masking() {
    let source = "schema_version: 2\nflow:\n  name: Aliases\n  inputs:\n    - {name: first, default: first-secret, sensitive: &secret true}\n    - {name: second, default: second-secret, sensitive: *secret}\n  steps: [{id: fetch, kind: http, method: GET, url: https://example.test}]\n";
    let snapshot = Snapshot::parse(source).unwrap();
    snapshot.compile(&Default::default()).unwrap();
    assert!(snapshot.summary().unwrap().inputs[1].sensitive);
    assert!(
        snapshot.flow().inputs[1].sensitive,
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
    assert!(snapshot.flow().steps.is_empty());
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
    assert_eq!(snapshot.flow().steps.len(), 1);
    assert_eq!(snapshot.flow().steps[0].id, "other");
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
    assert!(snapshot.flow().steps.is_empty());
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
        snapshot.flow().inputs[0].sensitive,
        "Typed sensitive default appears unmasked in Inputs"
    );
}

#[test]
fn unsupported_http_expressions_remain_readonly_in_the_complete_v2_document() {
    let source = r#"schema_version: 2
flow:
  name: Expressions
  inputs: [{name: data, default: {url: 'https://example.test'}}]
  steps:
    - id: dynamic
      kind: http
      method: GET
      url: {get: {value: {input: data}, path: [url]}}
    - {id: plain, kind: http, method: GET, url: https://example.test}
"#;
    let mut doc = Snapshot::parse(source).unwrap();
    assert_eq!(doc.flow().steps.len(), 1);
    assert_eq!(doc.flow().steps[0].id, "plain");
    assert!(doc.step_yaml("dynamic").unwrap().contains("get:"));
    assert!(doc
        .edit_raw("dynamic", &StepEdit::Method(HttpMethod::PUT))
        .is_err());
    doc.edit_raw("plain", &StepEdit::Name("Edited".into()))
        .unwrap();
    assert!(doc
        .yaml()
        .unwrap()
        .starts_with(source.split("    - {id: plain").next().unwrap()));
    assert_eq!(doc.compile(&Default::default()).unwrap().step_count(), 2);
}

#[test]
fn malformed_export_shapes_stay_readonly() {
    for export in ["{name: missing_path}", "[missing_path, null, null, false]"] {
        let source = format!(
            "schema_version: 2\nflow:\n  name: Draft\n  steps:\n    - id: fetch\n      kind: http\n      method: GET\n      url: https://example.test\n      exports: [{export}]\n"
        );
        let doc = Snapshot::parse(&source).unwrap();
        assert!(doc.flow().steps.is_empty());
        assert!(doc.step_yaml("fetch").unwrap().contains(export));
        assert_eq!(doc.yaml().unwrap(), source);
    }
}

#[test]
fn native_v2_preserves_http_options_auth_and_explicit_null_inputs() {
    use postman_flow::{
        AuthTemplate, HttpRequestTemplate, HttpStepDefinition, RequestOptionOverrides, TextTemplate,
    };
    let mut flow = FlowDefinition::new("Options");
    flow.inputs = vec![
        FlowInputSpec::with_default("empty", Value::Null),
        FlowInputSpec::required("key").sensitive(),
    ];
    let mut request = HttpRequestTemplate::new(
        HttpMethod::GET,
        TextTemplate::literal("https://example.test"),
    );
    request.auth = Some(AuthTemplate::HmacSha256 {
        secret: TextTemplate::parts([postman_flow::TemplatePart::input("key")]),
        param: "sig".into(),
    });
    request.options = RequestOptionOverrides {
        timeout_ms: Some(0),
        redirect_policy: Some(postman_http::request::RedirectPolicy::DoNotFollow),
        max_redirect_hops: Some(2),
    };
    flow.steps
        .push(HttpStepDefinition::new("fetch", "Fetch", request));
    let mut send = HttpRequestTemplate::new(
        HttpMethod::POST,
        TextTemplate::literal("https://example.test"),
    );
    send.body = postman_flow::BodyTemplate::Raw(TextTemplate::literal(
        "first\n  indented\n# literal text\n\n",
    ));
    flow.steps
        .push(HttpStepDefinition::new("send", "Send", send));
    let doc = Snapshot::HttpV2(flow);
    let saved = doc.yaml().unwrap();
    let reopened = Snapshot::parse(&saved).unwrap();
    assert_eq!(reopened, doc);
    let summary = reopened.summary().unwrap();
    assert!(!summary.inputs[0].required);
    assert!(summary.inputs[1].required && summary.inputs[1].sensitive);
    reopened.compile(&Default::default()).unwrap();
}
