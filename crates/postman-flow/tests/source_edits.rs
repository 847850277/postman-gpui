use postman_flow::files::{edit_source, SourceEdit::*};
use serde_json::json;

#[test]
fn replace_one_binding_preserves_utf8_comments_and_crlf() {
    let source = "# 说明\r\nflow:\r\n  name: '中文'\r\n  steps:\r\n    - id: query\r\n      params:\r\n        'a.b': {literal: 42} # keep\r\n        other: {literal: 42}\r\n";
    let patched = edit_source(
        source,
        r"flow.steps[0].params.a\.b.literal",
        Replace(&json!("true")),
    )
    .unwrap();
    assert_eq!(patched, source.replacen("42", "\"true\"", 1));
    let patched = edit_source(
        source,
        r"flow.steps[0].params.a\.b",
        Replace(&json!({"input":"n"})),
    )
    .unwrap();
    assert_eq!(
        patched,
        source.replacen("{literal: 42}", r#"{"input":"n"}"#, 1)
    );
}

#[test]
fn inserts_and_removes_block_steps_around_comments_and_without_final_newline() {
    let source = "flow:\r\n  steps:\r\n    - id: a\r\n      kind: http # keep\r\n    # before b\r\n    - id: b";
    for index in 0..=2 {
        let target = format!("flow.steps[{index}]");
        let added = edit_source(source, &target, InsertStep(&json!({"id":"new"}))).unwrap();
        assert!(!added.replace("\r\n", "").contains('\n'));
        assert!(added.contains("# keep\r\n    # before b"));
        let removed = edit_source(&added, &target, RemoveStep).unwrap();
        assert_eq!(removed.trim_end(), source);
    }
    let removed = edit_source(source, "flow.steps[0]", RemoveStep).unwrap();
    assert!(removed.contains("# keep\r\n    # before b\r\n    - id: b"));
    let single = "flow:\n  steps:\n    - id: only # keep\n  name: last\n";
    assert_eq!(
        edit_source(single, "flow.steps[0]", RemoveStep).unwrap(),
        single.replace("- id: only", "[]")
    );
}

#[test]
fn inline_steps_support_empty_lists_nested_loops_and_json() {
    let source = r#"{"flow":{"steps":[{"id":"loop","steps":[]}]}}"#;
    let path = "flow.steps[0].steps[0]";
    let added = edit_source(source, path, InsertStep(&json!({"id":"one"}))).unwrap();
    assert_eq!(added, source.replace("[]", r#"[{"id":"one"}]"#));
    assert_eq!(edit_source(&added, path, RemoveStep).unwrap(), source);
    let source = "flow: {steps: [{id: a}, {id: b}, {id: c}]} # keep";
    for index in 0..=3 {
        let path = format!("flow.steps[{index}]");
        let added = edit_source(source, &path, InsertStep(&json!({"id":"new"}))).unwrap();
        assert_eq!(edit_source(&added, &path, RemoveStep).unwrap(), source);
    }
    assert_eq!(
        edit_source("flow: {steps: [{id: a}, ]}", "flow.steps[0]", RemoveStep).unwrap(),
        "flow: {steps: []}"
    );
}

#[test]
fn ambiguous_or_destructive_edits_are_rejected() {
    let source = "schema_version: 2\nflow:\n  steps:\n    - include: x.yml\n      prefix: base\n    - id: b # inline\n      kind: http\n";
    for field in [
        "flow.steps",
        "flow",
        "flow.steps[0]",
        "flow.steps[0].prefix",
        "flow.steps[1].",
        "flow.steps[1].missing",
        "flow.steps[01].id",
        "schema_version",
    ] {
        assert!(
            edit_source(source, field, Replace(&json!("value"))).is_err(),
            "{field}"
        );
    }
    for field in [
        "flow.steps[0]",
        "flow.steps[1]",
        "flow.steps[2]",
        "flow.steps[1].id",
        "flow.inputs[0]",
    ] {
        assert!(edit_source(source, field, RemoveStep).is_err(), "{field}");
    }
    assert!(edit_source(
        "flow: {name: &a test, other: *a}",
        "flow.name",
        Replace(&json!("new"))
    )
    .is_err());
    assert!(edit_source(
        "flow:\n  name: |\n    some\n    text\n",
        "flow.name",
        Replace(&json!("new"))
    )
    .is_err());
}

#[test]
fn include_named_binding_is_ordinary_data() {
    let source = "flow: {steps: [{id: query, params: {include: {literal: 42}}}]}";
    let edited = edit_source(
        source,
        "flow.steps[0].params.include.literal",
        Replace(&json!(43)),
    )
    .unwrap();
    assert_eq!(edited, source.replace("42", "43"));
}
