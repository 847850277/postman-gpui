use postman_flow::multi::{self, MultiDocument};
use serde_json::{json, Value};

fn document(expr: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"JSON decoding","steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[{"name":"result","value":expr}]}})
}

fn json_readers(source: &str) -> [Result<MultiDocument, serde_json::Error>; 3] {
    [
        serde_json::from_str(source),
        serde_json::from_slice(source.as_bytes()),
        serde_json::from_reader(source.as_bytes()),
    ]
}

#[test]
fn json_surrogate_pairs_and_escapes_survive_every_public_entry_point() {
    let source = r#"{
        "schema_version":2,
        "flow":{"name":"\uD83D\uDE00","steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[{"name":"result","value":{"object":{
            "\uD83D\uDE00":{"get":{"value":{"literal":{"\uD83D\uDE00":["\uD834\uDD1E","\u0000\n\/\\\""]}},"path":["\uD83D\uDE00",1.0]}},
            "mapped":{"map":{"items":{"filter":{"items":{"literal":["\uD83D\uDE00"]},"as":"item","max_items":1e2,"where":{"eq":[{"input":"item"},{"literal":"\uD83D\uDE00"}]}}},"as":"item","max_items":1.0,"value":{"input":"item"}}}
        }}}]}
    }"#;
    let expected_string = serde_json::from_str::<Value>(source).unwrap();
    let documents = json_readers(source);
    let canonical = serde_json::to_value(documents[0].as_ref().unwrap()).unwrap();
    assert_eq!(canonical["flow"]["name"], "😀");
    let object = &canonical["flow"]["outputs"][0]["value"]["object"];
    assert_eq!(object["😀"]["get"]["path"], json!(["😀", 1]));
    assert_eq!(
        object["😀"]["get"]["value"]["literal"],
        expected_string["flow"]["outputs"][0]["value"]["object"]["😀"]["get"]["value"]["literal"]
    );
    assert_eq!(object["mapped"]["map"]["max_items"], 1);
    assert_eq!(object["mapped"]["map"]["items"]["filter"]["max_items"], 100);
    for result in documents {
        assert_eq!(serde_json::to_value(result.unwrap()).unwrap(), canonical);
    }
    let materialized: MultiDocument = serde_json::from_value(expected_string).unwrap();
    assert_eq!(serde_json::to_value(materialized).unwrap(), canonical);
    let parsed = multi::parse_document(source).unwrap();
    let yaml = multi::write_document_yaml(&parsed).unwrap();
    let from_yaml: MultiDocument = yaml_serde::from_str(&yaml).unwrap();
    assert_eq!(serde_json::to_value(from_yaml).unwrap(), canonical);
    let reparsed = multi::parse_document(&yaml).unwrap();
    assert_eq!(multi::write_document_yaml(&reparsed).unwrap(), yaml);
}

#[test]
fn raw_json_numbers_remain_exact_alongside_surrogate_pairs() {
    for kind in ["map", "filter"] {
        let mut expr = json!({kind:{"items":{"literal":[]},"as":"item","max_items":"NUMBER"}});
        if kind == "map" {
            expr[kind]["value"] = json!({"input":"item"});
        } else {
            expr[kind]["where"] = json!({"and":[]});
        }
        let mut value = document(expr);
        value["flow"]["name"] = json!("NAME");
        let template = value.to_string().replace("NAME", r"\uD83D\uDE00");
        for (number, accepted) in [
            ("1.0", true),
            ("1e2", true),
            ("1.00000000000000001", false),
            ("0", false),
            ("-1", false),
            ("1.5", false),
            ("18446744073709551616", false),
            ("\"1\"", false),
            ("true", false),
            ("null", false),
        ] {
            let source = template.replace("\"NUMBER\"", number);
            for result in json_readers(&source) {
                assert_eq!(
                    result.is_ok(),
                    accepted,
                    "{kind} {number}: {:?}",
                    result.err()
                );
            }
            assert_eq!(
                multi::parse_document(&source).is_ok(),
                accepted,
                "{kind} {number}"
            );
        }
    }
    let source = document(json!({"get":{"value":{"literal":[]},"path":["INDEX"]}})).to_string();
    for (number, accepted) in [
        ("1.0", true),
        ("1e2", true),
        ("9007199254740993.0", true),
        ("1.00000000000000001", false),
        ("-1e-400", false),
        ("18446744073709551616", false),
    ] {
        let source = source.replace("\"INDEX\"", number);
        for result in json_readers(&source) {
            assert_eq!(result.is_ok(), accepted, "path {number}");
            if let Ok(doc) = result {
                let value = serde_json::to_value(doc).unwrap();
                let actual = value["flow"]["outputs"][0]["value"]["get"]["path"][0].to_string();
                assert_eq!(
                    actual.parse::<bigdecimal::BigDecimal>().unwrap(),
                    number.parse::<bigdecimal::BigDecimal>().unwrap()
                );
            }
        }
        assert_eq!(
            multi::parse_document(&source).is_ok(),
            accepted,
            "path {number}"
        );
    }
}

#[test]
fn duplicates_size_depth_and_invalid_unicode_are_rejected_before_model_decoding() {
    let base = document(json!({"literal":"DATA"})).to_string();
    for data in [r#"{"key":1,"key":2}"#, r#"{"😀":1,"\uD83D\uDE00":2}"#] {
        let source = base.replace("\"DATA\"", data);
        for result in json_readers(&source) {
            assert!(result.err().unwrap().to_string().contains("DuplicateKey"));
        }
        assert_eq!(
            multi::parse_document(&source).err().unwrap().diagnostics()[0].code,
            "DuplicateKey"
        );
    }
    let duplicate_root = base.replacen(
        "\"schema_version\":2",
        "\"schema_version\":2,\"schema_version\":2",
        1,
    );
    for result in json_readers(&duplicate_root) {
        assert!(result.err().unwrap().to_string().contains("DuplicateKey"));
    }
    for data in [r#""\uD83D""#, r#""\uDE00""#, r#""\uD83D\u0041""#] {
        for result in json_readers(&base.replace("\"DATA\"", data)) {
            assert!(result.is_err());
        }
    }
    let long = base.replace("DATA", &"x".repeat(2 * 1024 * 1024));
    let deep = base.replace(
        "\"DATA\"",
        &format!("{}0{}", "[".repeat(97), "]".repeat(97)),
    );
    for (source, code) in [(long, "DocumentTooLarge"), (deep, "NestingLimit")] {
        for result in json_readers(&source) {
            assert!(result.err().unwrap().to_string().contains(code));
        }
        assert_eq!(
            multi::parse_document(&source).err().unwrap().diagnostics()[0].code,
            code
        );
        let value: Value = serde_json::from_str(&source).unwrap();
        assert!(serde_json::from_value::<MultiDocument>(value).is_err());
        assert!(yaml_serde::from_str::<MultiDocument>(&source).is_err());
    }
    // Non-JSON Serde must not silently overwrite duplicates inside literal data.
    let yaml = "schema_version: 2\nflow:\n  name: duplicate\n  steps: [{id: state, kind: iteration_outcome}]\n  outputs: [{name: result, value: {literal: {key: 1, key: 2}}}]\n";
    assert!(yaml_serde::from_str::<MultiDocument>(yaml)
        .err()
        .unwrap()
        .to_string()
        .contains("DuplicateKey"));
}
