use super::*;

const HTTP: &str =
    "    - id: fetch\n      kind: http\n      method: GET\n      url: https://example.test\n";

fn source(steps: &str) -> String {
    format!("schema_version: 2\nflow:\n  name: Review\n  steps:\n{steps}")
}

#[test]
fn synthetic_ids_cannot_redirect_edits_to_unknown_steps() {
    let unknown = "    - {kind: future}\n";
    let yaml = source(&format!(
        "{unknown}{}",
        HTTP.replace("fetch", "__studio_step_0")
    ));
    let mut doc = Snapshot::parse(&yaml).unwrap();
    assert_ne!(doc.rows()[0].id, doc.rows()[1].id);
    doc.edit_raw("__studio_step_0", &StepEdit::Method(HttpMethod::POST))
        .unwrap();
    assert!(doc.yaml().unwrap().contains(unknown));
    assert_eq!(doc.flow().steps.len(), 1);
    assert_eq!(doc.rows()[1].method, Some(HttpMethod::POST));
}

#[test]
fn input_edits_and_splices_preserve_untouched_declarations() {
    for inputs in [
        "  inputs:\n    - name: first\n      default: 1 # retain this comment\n    # second input\n    - {name: second, default: 2}\n",
        "  inputs: [{name: first, default: 1}, {name: second, default: 2}] # retain this comment\n",
    ] {
        let yaml = source(HTTP).replace("  steps:", &format!("{inputs}  steps:"));
        let mut doc = Snapshot::parse(&yaml).unwrap();
        let mut values = doc.flow().inputs.clone();
        values[1].default = Some(json!(3));
        doc.set_inputs(&values).unwrap();
        assert_eq!(doc.yaml().unwrap(), yaml.replace("default: 2", "default: 3"));
        values.push(InputDraft {name:"third".into(), default:Some(json!(4)), sensitive:false});
        doc.set_inputs(&values).unwrap();
        assert!(doc.yaml().unwrap().contains("# retain this comment"));
        values.remove(1);
        doc.set_inputs(&values).unwrap();
        assert!(doc.yaml().unwrap().contains("# retain this comment"));
        assert_eq!(doc.flow().inputs, values);
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn inserting_and_removing_inputs_preserves_other_source_bytes() {
    for inputs in [
        "  inputs:\n    - {name: first, default: 1} # first comment\n    # second comment\n    - {name: second, default: 2}\n",
        "  inputs:\n    -\n      name: first\n      default: 1 # first comment\n    # second comment\n    -\n      name: second\n      default: 2\n",
        "  inputs: [{name: first, default: 1}, {name: second, default: 2}]\n",
    ] {
        for index in 0..=2 {
            let yaml = source(HTTP).replace("  steps:", &format!("{inputs}  steps:"));
            let mut doc = Snapshot::parse(&yaml).unwrap();
            let original = doc.flow().inputs.clone();
            let mut values = original.clone();
            values.insert(index, InputDraft { name: "inserted".into(), default: None, sensitive: false });
            doc.set_inputs(&values).unwrap();
            assert_eq!(doc.flow().inputs, values);
            doc.set_inputs(&original).unwrap();
            assert_eq!(doc.yaml().unwrap(), yaml);
        }
    }
}

#[test]
fn removing_a_standalone_sequence_entry_removes_its_dash() {
    let yaml = source(HTTP).replace("  steps:", "  inputs:\n    -\n      name: first\n      default: 1\n    # keep second\n    -\n      name: second\n      default: 2\n  steps:");
    for index in [0, 1] {
        let mut doc = Snapshot::parse(&yaml).unwrap();
        let mut values = doc.flow().inputs.clone();
        values.remove(index);
        doc.set_inputs(&values).unwrap();
        assert_eq!(doc.flow().inputs, values);
        assert!(doc.yaml().unwrap().contains("# keep second"));
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn changing_an_anchored_key_value_preserves_aliases_but_removal_is_rejected() {
    let yaml = source(HTTP).replace("  steps:", "  inputs:\n    - name: first\n      ? &field default\n      : 1\n    - name: second\n      ? *field\n      : 2\n  steps:");
    let mut doc = Snapshot::parse(&yaml).unwrap();
    doc.compile(&Default::default()).unwrap();
    let mut values = doc.flow().inputs.clone();
    values[0].default = Some(json!(3));
    doc.set_inputs(&values).unwrap();
    let saved = doc.yaml().unwrap();
    assert_eq!(saved, yaml.replace(": 1\n", ": 3\n"));
    doc.compile(&Default::default()).unwrap();
    values[0].default = None;
    assert!(doc.set_inputs(&values).is_err());
    assert_eq!(doc.yaml().unwrap(), saved);
}

#[test]
fn input_patches_keep_unmodified_anchors_and_reject_changes_to_shared_values() {
    let yaml = source(HTTP).replace("  steps:", "  inputs:\n    - {name: first, default: &shared 1}\n    - {name: second, default: *shared}\n    - {name: third, default: 3}\n  steps:");
    let mut doc = Snapshot::parse(&yaml).unwrap();
    let mut values = doc.flow().inputs.clone();
    values[2].default = Some(json!(4));
    doc.set_inputs(&values).unwrap();
    assert_eq!(
        doc.yaml().unwrap(),
        yaml.replace("default: 3", "default: 4")
    );
    values[0].default = Some(json!(2));
    assert!(doc.set_inputs(&values).is_err());
    assert_eq!(
        doc.yaml().unwrap(),
        yaml.replace("default: 3", "default: 4")
    );
}

#[test]
fn removing_inline_inputs_preserves_comments_between_entries() {
    let inputs = "  inputs: [\n    {name: first, default: 1}, # first comment, including a comma\n    # second comment\n    {name: second, default: 2}\n  ]\n";
    let yaml = source(HTTP).replace("  steps:", &format!("{inputs}  steps:"));
    for removed in [0, 1] {
        let mut doc = Snapshot::parse(&yaml).unwrap();
        let mut values = doc.flow().inputs.clone();
        values.remove(removed);
        doc.set_inputs(&values).unwrap();
        let saved = doc.yaml().unwrap();
        assert!(saved.contains("# first comment, including a comma"));
        assert!(saved.contains("# second comment"));
        assert_eq!(doc.flow().inputs, values);
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn removing_adjacent_inline_inputs_preserves_every_intervening_comment() {
    let inputs = "  inputs: [\n    {name: a, default: 1}, # comment A\n    {name: b, default: 2}, # comment B\n    {name: c, default: 3}\n  ]\n";
    let yaml = source(HTTP).replace("  steps:", &format!("{inputs}  steps:"));
    for removed in [0..2, 1..3] {
        let mut doc = Snapshot::parse(&yaml).unwrap();
        let mut values = doc.flow().inputs.clone();
        values.drain(removed);
        doc.set_inputs(&values).unwrap();
        let saved = doc.yaml().unwrap();
        assert!(saved.contains("# comment A"));
        assert!(saved.contains("# comment B"));
        assert_eq!(doc.flow().inputs, values);
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn form_projection_preserves_block_scalar_chomping() {
    for chomp in ["|", "|-", "|+"] {
        let yaml = source(&format!(
            "{HTTP}      body:\n        kind: raw\n        value: {chomp}\n          hello\n\n"
        ));
        let doc = Snapshot::parse(&yaml).unwrap();
        let decoded: Value = yaml_serde::from_str(&yaml).unwrap();
        let projected: Value = yaml_serde::from_str(&doc.step_yaml("fetch").unwrap()).unwrap();
        assert_eq!(
            projected["body"]["value"],
            decoded["flow"]["steps"][0]["body"]["value"]
        );
        assert_eq!(doc.flow().steps.len(), 1);
    }
}

#[test]
fn form_accepts_lowercase_method_without_rewriting_source() {
    let yaml = source(&HTTP.replace("GET", "gEt"));
    let mut doc = Snapshot::parse(&yaml).unwrap();
    doc.compile(&Default::default()).unwrap();
    assert_eq!(doc.rows()[0].method, Some(HttpMethod::GET));
    doc.edit_raw("fetch", &StepEdit::Name("Edited".into()))
        .unwrap();
    assert!(doc.yaml().unwrap().contains("method: gEt"));
}

#[test]
fn clearing_block_condition_preserves_following_comment_and_indentation() {
    let condition = "      when:\n        eq: [{literal: 1}, {literal: 1}]\n";
    let comment = "      # keep method explanation\n";
    let yaml = source(&HTTP.replace(
        "      method:",
        &format!("{condition}{comment}      method:"),
    ));
    let mut doc = Snapshot::parse(&yaml).unwrap();
    doc.edit_raw("fetch", &StepEdit::Condition(None)).unwrap();
    assert_eq!(doc.yaml().unwrap(), yaml.replace(condition, ""));
    doc.compile(&Default::default()).unwrap();
}

#[test]
fn yaml_numeric_schema_version_matches_shared_parser() {
    for version in ["0x2", "0o2", "+2"] {
        let yaml = source(HTTP).replace("schema_version: 2", &format!("schema_version: {version}"));
        multi::parse_document(&yaml).unwrap();
        let doc = Snapshot::parse(&yaml).unwrap();
        assert_eq!(doc.yaml().unwrap(), yaml);
    }
}

#[test]
fn repeat_carry_outputs_are_available_in_later_http_hints() {
    let yaml = source(&format!("    - id: poll\n      kind: repeat_until\n      interval_ms: 1\n      timeout_ms: 1000\n      max_iterations: 1\n      until: {{eq: [{{input: cursor}}, {{literal: 1}}]}}\n      carry: [{{name: cursor, initial: {{literal: 0}}, from: {{step: child, name: value}}}}]\n      steps: [{{id: child, kind: http, method: GET, url: https://example.test, exports: [{{name: value, path: '$.value'}}]}}]\n{HTTP}"));
    let doc = Snapshot::parse(&yaml).unwrap();
    assert_eq!(doc.summary().unwrap().steps[0].exports, ["cursor"]);
    doc.compile(&Default::default()).unwrap();
    assert!(doc.variables("fetch").contains(&"steps.poll.cursor".into()));
}

#[test]
fn unsupported_versions_are_rejected_before_creating_a_draft() {
    for version in ["1", "3", "'2'", "false", "null"] {
        let err = Snapshot::parse(&format!("flow: {{}}\nschema_version: {version}")).unwrap_err();
        for expected in [
            "UnsupportedVersion",
            "schema_version: 2",
            "Flow v2 reference",
            "MCP schema {}",
        ] {
            assert!(err.contains(expected), "{err}");
        }
    }
}

#[test]
fn alias_graph_cannot_bypass_validation() {
    let mut yaml = "schema_version: 2\nflow:\n  name: Alias graph\n  inputs:\n    - {name: n0, default: &n0 {kind: http}}\n".to_owned();
    // Exponential expansion would visit > 4 billion nodes, from a tiny file.
    for n in 1..=32 {
        yaml.push_str(&format!(
            "    - {{name: n{n}, default: &n{n} {{kind: for_each, steps: [*n{}, *n{}]}}}}\n",
            n - 1,
            n - 1
        ));
    }
    yaml.push_str("  steps: [*n32]\n");
    if let Ok(snapshot) = Snapshot::parse(&yaml) {
        assert!(snapshot.compile(&Default::default()).is_err());
    }
}

#[test]
fn adding_field_before_explicit_yaml_key_preserves_the_entry() {
    let yaml = source(&HTTP.replace("- id: fetch", "- ? id\n      : fetch"));
    let mut doc = Snapshot::parse(&yaml).unwrap();
    doc.edit_raw("fetch", &StepEdit::Name("Named".into()))
        .unwrap();
    doc.compile(&Default::default()).unwrap();
    assert!(doc.yaml().unwrap().contains("? id\n      : fetch"));
    assert_eq!(doc.flow().steps[0].name, "Named");
}

#[test]
fn nested_anchor_redefinition_keeps_the_latest_declaration() {
    let yaml = "schema_version: 2\nflow:\n  name: Anchors\n  inputs: [{name: data, default: &shared {items: &shared [{id: fetch, kind: http, method: GET, url: 'https://example.test'}]}}]\n  steps: *shared\n";
    multi::parse_document(yaml)
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let doc = Snapshot::parse(yaml).unwrap();
    assert_eq!(doc.rows()[0].id, "fetch");
    assert_eq!(doc.yaml().unwrap(), yaml);
    assert!(doc.flow().steps.is_empty());
}

#[test]
fn editing_http_preserves_sql_transactions_comments_and_shared_input_bytes() {
    let yaml = r#"schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Mixed
  inputs:
    - {name: first, default: &value 7}
    - {name: second, default: *value}
  steps:
    - {id: fetch, kind: http, method: GET, url: 'https://example.test'} # keep endpoint
    # preserve the entire transaction
    - {id: begin, kind: sql_transaction, datasource: db, dialect: sqlite, action: begin, transaction: t}
    - id: query
      kind: sql
      transaction: t
      datasource: db
      dialect: sqlite
      sql: |
        SELECT 1
    - {id: end, kind: sql_transaction, datasource: db, dialect: sqlite, action: commit, transaction: t}
"#;
    let mut doc = Snapshot::parse(yaml).unwrap();
    assert!(doc.is_raw());
    assert_eq!(doc.flow().steps.len(), 1);
    assert_eq!(doc.rows().len(), 4);
    for id in ["begin", "query", "end"] {
        assert!(doc.step_yaml(id).unwrap().contains("kind: sql"));
        assert!(doc.edit_raw(id, &StepEdit::Name("ignored".into())).is_err());
    }
    doc.edit_raw("fetch", &StepEdit::Method(HttpMethod::PATCH))
        .unwrap();
    assert_eq!(
        doc.yaml().unwrap(),
        yaml.replace("method: GET", "method: \"PATCH\"")
    );
    assert_eq!(doc.summary().unwrap().step_count, 4);
    assert_eq!(doc.compile(&Default::default()).unwrap().step_count(), 4);
}

#[test]
fn singleton_and_nested_concat_keep_their_v2_text_conversion() {
    let checks = "checks: [{kind: status, equals: 200}, {kind: body_contains, equals: {concat: [{input: payload}]}}]";
    for field in [
        checks,
        "body: {kind: raw, value: {concat: [{input: payload}]}}",
        "headers: [{name: X-Test, value: {concat: [{input: payload}]}}]",
        "headers: [{name: X-Test, value: {concat: [{concat: [a, b]}, {input: payload}]}}]",
    ] {
        let yaml = source(&format!(
            "{HTTP}      {field}\n{}",
            HTTP.replace("fetch", "other")
        ))
        .replace(
            "  steps:",
            "  inputs: [{name: payload, default: 9.99}]\n  steps:",
        );
        let mut doc = Snapshot::parse(&yaml).unwrap();
        doc.compile(&Default::default()).unwrap();
        assert_eq!(doc.flow().steps.len(), 1, "{field}");
        assert!(doc
            .edit_raw(
                "fetch",
                &StepEdit::Checks(vec![postman_flow::ResponseCheck::StatusEquals(201)])
            )
            .is_err());
        doc.edit_raw("other", &StepEdit::Method(HttpMethod::POST))
            .unwrap();
        assert!(doc.yaml().unwrap().contains(field));
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn duplicate_yaml_check_keys_are_readonly_but_repeated_header_rows_are_editable() {
    let yaml = source(&format!(
        "{HTTP}      checks: [{{kind: status, equals: 200, equals: 204}}]\n{}      headers: [{{name: X-Tag, value: one}}, {{name: X-Tag, value: two}}]\n",
        HTTP.replace("fetch", "other")
    ));
    let mut doc = Snapshot::parse(&yaml).unwrap();
    assert!(doc.compile(&Default::default()).is_err());
    assert_eq!(doc.flow().steps.len(), 1);
    assert!(doc.edit_raw("fetch", &StepEdit::Checks(vec![])).is_err());
    let request = &doc.flow().steps[0].request;
    assert_eq!(request.headers.len(), 2);
    doc.edit_raw("other", &StepEdit::Method(HttpMethod::POST))
        .unwrap();
    assert!(doc.yaml().unwrap().contains("equals: 200, equals: 204"));
    assert!(doc.compile(&Default::default()).is_err());
}

#[test]
fn clearing_inline_conditions_keeps_adjacent_comments_and_commas() {
    let condition = "when: {eq: [{literal: 1}, {literal: 1}]}";
    for fields in [
        format!("id: fetch, {condition}, # keep, this\n       kind: http"),
        format!("id: fetch, kind: http, # keep, this\n       {condition}"),
        format!("id: fetch, {condition} # keep, this\n       , kind: http"),
    ] {
        let yaml = source(&format!(
            "    - {{method: GET, url: 'https://example.test', {fields}}}\n"
        ));
        let mut doc = Snapshot::parse(&yaml).unwrap();
        doc.edit_raw("fetch", &StepEdit::Condition(None)).unwrap();
        let saved = doc.yaml().unwrap();
        assert!(saved.contains("# keep, this"), "{saved}");
        assert!(!saved.contains("when:"));
        doc.compile(&Default::default()).unwrap();
    }
}

#[test]
fn preview_masks_raw_defaults_and_refuses_sensitive_alias_targets() {
    let yaml = source(HTTP).replace("  steps:", "  inputs:\n    - name: value\n      sensitive: true\n      default: |\n        secret-404\n    - {name: visible, default: 5}\n  steps:");
    let doc = Snapshot::parse(&yaml).unwrap();
    let preview = doc.preview_yaml(None).unwrap();
    assert!(!preview.contains("secret-404"));
    assert!(preview.contains("default: 5"));
    assert!(Snapshot::parse(&preview).is_ok());
    assert_eq!(doc.yaml().unwrap(), yaml);

    let shared = r#"schema_version: 2
flow:
  name: Shared
  inputs:
    - name: value
      sensitive: true
      default: &shared {id: hidden, kind: unknown, secret: secret-404}
  steps: [*shared]
"#;
    let doc = Snapshot::parse(shared).unwrap();
    assert!(doc.preview_yaml(None).is_err());
    assert!(doc.preview_yaml(Some("hidden")).is_err());
    assert_eq!(doc.yaml().unwrap(), shared);
}

#[test]
fn unsupported_json_version_survives_range_parser_failure() {
    let source = r#"{"flow":{"name":"\uD834\uDD1E"},
    "schema_version":1}"#;
    let error = Snapshot::parse(source).unwrap_err();
    assert!(
        error.contains("UnsupportedVersion at schema_version (2:5)"),
        "{error}"
    );
}

#[test]
fn malformed_typed_defaults_are_private_even_in_uncompiled_source() {
    let yaml = r#"schema_version: 2
flow:
  name: Invalid input
  inputs:
    - name: payload
      default: {typed: {sensitive: true, value: {type: unknown, value: draft-CANARY}}}
  steps:
    - {id: state, kind: iteration_outcome}
"#;
    let doc = Snapshot::parse(yaml).unwrap();
    assert!(doc.compile(&Default::default()).is_err());
    assert!(doc.has_sensitive_defaults());
    assert_eq!(doc.yaml().unwrap(), yaml);
    let text = doc.preview_yaml(None).unwrap();
    assert!(text.contains("[REDACTED]"));
    assert!(!text.contains("CANARY"));
}
