use super::*;

macro_rules! seed {
    ($name:literal) => {
        include_str!(concat!("../../corpus/versioned_document/", $name))
    };
}

// Matrix order follows DOMAINS. Pin both sides independently so a seed that
// unexpectedly stops parsing or compiling cannot silently lose coverage.
const HTTP: [bool; 4] = [true, true, false, false];
const SQL: [bool; 4] = [true, false, true, false];
const MIXED: [bool; 4] = [true, false, false, false];
const KERNEL: [bool; 4] = [true; 4];
const REJECT: [bool; 4] = [false; 4];

#[test]
fn canonical_examples_preserve_domains_and_plans() {
    for (source, expected) in [
        (seed!("minimal_v1.json"), HTTP),
        (seed!("httpbingo_catalog.http.yml"), HTTP),
        (seed!("minimal_v2.yml"), KERNEL),
        (seed!("nested_http.yml"), HTTP),
        (seed!("typed_aliases.yml"), KERNEL),
        (seed!("expressions.json"), KERNEL),
        (seed!("sql_transaction.yml"), SQL),
        (seed!("api_db_verification.flow.yaml"), MIXED),
    ] {
        assert_eq!(
            round_trip(source).unwrap(),
            (expected, expected),
            "{source}"
        );
    }
}

#[test]
fn v1_compiles_only_referenced_apis_but_validates_the_whole_catalog() {
    let source = seed!("unused_api_v1.yml");
    assert_eq!(round_trip(source).unwrap(), (REJECT, HTTP));

    let mut called = canonical_wire(source);
    called["flow"]["steps"][0]["request"] = serde_json::json!({
        "kind": "api", "api": "draft", "bindings": {"": {"literal": "value"}}
    });
    assert_eq!(round_trip(&called.to_string()).unwrap(), (REJECT, REJECT));
}

#[test]
fn editor_node_ids_are_plain_mapping_keys() {
    let source = seed!("editor_key_v2.yml");
    assert_eq!(round_trip(source).unwrap(), (KERNEL, KERNEL));
    let doc = multi::parse_document(source).unwrap();
    let wire = canonical_wire(&multi::write_document_yaml(&doc).unwrap());
    let id = "$serde_json::private::RawValue";
    assert_eq!(wire["flow"]["steps"][0]["id"], id);
    let node = &wire["editor"]["nodes"][id];
    assert_eq!(node["x"].as_f64(), Some(10.0));
    assert_eq!(node["y"].as_f64(), Some(20.0));
}

#[test]
fn editable_drafts_and_semantic_errors_still_round_trip() {
    for (source, structure) in [
        (seed!("empty_draft.json"), REJECT),
        (seed!("missing_input_v1.yml"), HTTP),
        (seed!("wrong_url_type.yml"), REJECT),
        (seed!("invalid_template.yml"), HTTP),
        (seed!("denied_write.yml"), SQL),
        (seed!("repeated_step.yml"), KERNEL),
    ] {
        assert_eq!(round_trip(source).unwrap(), (structure, REJECT), "{source}");
    }
}

fn rejected(source: &str, code: &str) {
    let error = round_trip(source).unwrap_err();
    assert_eq!(error.diagnostics()[0].code, code);
}

#[test]
fn malformed_documents_have_controlled_diagnostics() {
    for (source, code) in [
        (seed!("unsupported_version.json"), "UnsupportedVersion"),
        (seed!("custom_tag.yml"), "YamlTag"),
        (seed!("duplicate_key.yml"), "DuplicateKey"),
        (seed!("oversized_index.yml"), "InvalidGetPath"),
        (seed!("nesting_limit.yml"), "NestingLimit"),
        ("schema_version: 2\nflow: [", "Syntax"),
    ] {
        rejected(source, code);
    }
}

#[test]
fn exact_numeric_segments_and_item_limits_survive_json_and_yaml() {
    let source = seed!("expressions.json");
    let doc = multi::parse_document(source).unwrap();
    let yaml = multi::write_document_yaml(&doc).unwrap();
    let wire = canonical_wire(&yaml);
    let outputs = &wire["flow"]["outputs"];
    assert_eq!(
        outputs[1]["value"]["get"]["path"][0],
        9_007_199_254_740_993_u64
    );
    assert_eq!(outputs[0]["value"]["map"]["max_items"], 1);
    assert_eq!(
        outputs[0]["value"]["map"]["items"]["filter"]["max_items"],
        100
    );
    rejected(
        &source.replace("1e2", "1.00000000000000001"),
        "InvalidExpression",
    );
    rejected(
        &seed!("oversized_index.yml").replace("18446744073709551616.0", "1.00000000000000001"),
        "InvalidGetPath",
    );
}

#[test]
fn size_and_nesting_guards_apply_before_compilation() {
    let source = seed!("minimal_v2.yml");
    let mut padded = format!("{source}#{}", "x".repeat(LIMIT - source.len() - 1));
    assert_eq!(round_trip(&padded).unwrap(), (KERNEL, KERNEL));
    padded.push('x');
    rejected(&padded, "DocumentTooLarge");
    assert!(crate::text(padded.as_bytes(), LIMIT + 1).is_some());
    padded.push('x');
    assert!(crate::text(padded.as_bytes(), LIMIT + 1).is_none());

    // The input default is four levels below the root.
    let at_limit = seed!("nesting_limit.yml").replace("[0]", "0");
    assert_eq!(round_trip(&at_limit).unwrap(), (KERNEL, KERNEL));
}

#[test]
fn expansion_can_reach_the_writer_limits_after_a_successful_parse() {
    let source = format!(
        r#"schema_version: 2
flow:
  name: expanded
  inputs:
    - {{name: a, default: &text {}}}
    - {{name: b, default: *text}}
  steps: [{{id: state, kind: iteration_outcome}}]
"#,
        "x".repeat(LIMIT / 2)
    );
    for (source, code) in [
        (source.as_str(), "DocumentTooLarge"),
        (seed!("typed_expansion.yml"), "NestingLimit"),
    ] {
        assert!(multi::parse_document(source).is_ok());
        rejected(source, code);
    }
}
