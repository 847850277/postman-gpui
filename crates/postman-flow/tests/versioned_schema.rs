use postman_flow::VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON;
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

#[path = "support/versioned_schema.rs"]
mod support;

fn schema() -> Value {
    serde_json::from_str(VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON).unwrap()
}

fn refs<'a>(value: &'a Value, root: &'a Value, seen: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref") {
                let pointer = reference
                    .as_str()
                    .unwrap()
                    .strip_prefix('#')
                    .expect("local reference");
                let definition = root
                    .pointer(pointer)
                    .expect("resolved reference from the document root");
                if seen.insert(pointer.strip_prefix("/$defs/").unwrap()) {
                    refs(definition, root, seen);
                }
            }
            for (key, value) in fields {
                if key != "$defs" {
                    refs(value, root, seen);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|value| refs(value, root, seen)),
        _ => (),
    }
}

fn assert_root_layout(value: &Value, root: &Value, is_root: bool) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(key.as_str(), "$schema" | "$id" | "$defs") {
                    assert!(is_root, "{key} must appear only at the document root");
                }
                if key == "$ref" {
                    let pointer = value.as_str().unwrap().strip_prefix('#').unwrap();
                    let name = pointer.strip_prefix("/$defs/").expect("root definition");
                    assert!(name.starts_with("v1_") || name.starts_with("v2_"));
                    assert!(root.pointer(pointer).is_some(), "unresolved {pointer}");
                }
                assert_root_layout(value, root, false);
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|value| assert_root_layout(value, root, false)),
        _ => (),
    }
}

#[test]
fn union_is_draft_2020_12_with_only_root_definitions_and_references() {
    let schema = schema();
    jsonschema::draft202012::meta::validate(&schema).unwrap();
    jsonschema::validator_for(&schema).unwrap();
    assert_root_layout(&schema, &schema, true);
    let branches = schema["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    for (index, branch) in branches.iter().enumerate() {
        assert_eq!(branch["properties"]["schema_version"]["const"], index + 1);
    }
    let mut seen = BTreeSet::new();
    refs(&schema, &schema, &mut seen);
    assert_eq!(
        seen,
        schema["$defs"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    );
}

#[test]
fn v1_branch_exactly_matches_the_pure_http_schema() {
    let v1: Value =
        serde_json::from_str(include_str!("../../http-flow/flow-v1.schema.json")).unwrap();
    let mut restored = support::standalone(&schema(), 1);
    restored["$id"] = v1["$id"].clone();
    assert_eq!(restored, v1);
    #[cfg(feature = "http")]
    assert_eq!(
        serde_json::from_str::<Value>(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap(),
        v1
    );
}

// The checked-in editor artifact describes 64-bit hosts. Only these two
// documented platform-dependent values may differ from a 32-bit runtime schema.
fn adapt_item_limits(schema: &mut Value, from: u64, to: u64) {
    for kind in ["filter", "map"] {
        let limits: Vec<_> = schema["$defs"]["expr"]["oneOf"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter_map(|branch| {
                branch.pointer_mut(&format!("/properties/{kind}/properties/max_items/maximum"))
            })
            .collect();
        assert_eq!(limits.len(), 1, "exactly one {kind} limit");
        for limit in limits {
            assert_eq!(*limit, json!(from));
            *limit = json!(to);
        }
    }
}

#[cfg(all(feature = "http", feature = "sql"))]
#[test]
fn v2_branch_exactly_tracks_the_all_domain_runtime_schema() {
    let runtime = postman_flow::multi_flow_schema_json(postman_flow::DomainSet::ALL);
    let mut saved = support::standalone(&schema(), 2);
    saved["$id"] = runtime["$id"].clone();
    adapt_item_limits(&mut saved, u64::MAX, usize::MAX as u64);
    assert_eq!(
        saved, runtime,
        "Synchronize the v2 branch in flow-v1.schema.json when changing the runtime schema"
    );
}

#[test]
fn item_limit_portability_adjustment_changes_only_the_two_platform_bounds() {
    let original = support::standalone(&schema(), 2);
    let mut portable = original.clone();
    adapt_item_limits(&mut portable, u64::MAX, u32::MAX.into());
    adapt_item_limits(&mut portable, u32::MAX.into(), u64::MAX);
    assert_eq!(portable, original);
}

#[test]
fn absent_or_empty_includes_require_local_steps_in_both_versions() {
    let union = jsonschema::validator_for(&schema()).unwrap();
    let v1: Value =
        serde_json::from_str(include_str!("../../http-flow/flow-v1.schema.json")).unwrap();
    let v2 = postman_flow::multi_flow_schema_json(postman_flow::DomainSet::ALL);
    for (version, standalone, step) in [
        (
            1,
            v1,
            json!({"id":"send","request":{"kind":"http","method":"GET","url":{"literal":"https://example.test/"}}}),
        ),
        (2, v2, json!({"id":"state","kind":"iteration_outcome"})),
    ] {
        let standalone = jsonschema::validator_for(&standalone).unwrap();
        for (includes, supplies_steps) in [
            (None, false),
            (Some(json!([])), false),
            (Some(json!("part.yml")), true),
            (Some(json!(["part.yml"])), true),
            (Some(json!([{"path":"part.yml","prefix":"part"}])), true),
        ] {
            for steps in [None, Some(json!([])), Some(json!([step]))] {
                let nonempty = steps
                    .as_ref()
                    .is_some_and(|steps| !steps.as_array().unwrap().is_empty());
                let mut document =
                    json!({"schema_version":version,"flow":{"name":"includes contract"}});
                if let Some(includes) = &includes {
                    document["includes"] = includes.clone();
                }
                if let Some(steps) = steps {
                    document["flow"]["steps"] = steps;
                }
                for validator in [&union, &standalone] {
                    assert_eq!(
                        validator.is_valid(&document),
                        supplies_steps || nonempty,
                        "{document}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_shipped_v1_and_v2_document_validates_with_the_editor_schema() {
    let schema = schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = vec![(root.join("examples/includes/entry.flow.yml"), 2)];
    for (directory, suffix, version) in [
        ("examples/flows", ".yml", 2),
        ("examples/multi_domain", ".flow.yaml", 2),
        ("tests/fixtures/v1", ".yml", 1),
    ] {
        let mut count = 0;
        for entry in std::fs::read_dir(root.join(directory)).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with(suffix)
            {
                paths.push((path, version));
                count += 1;
            }
        }
        assert!(count > 0);
    }
    paths.sort();
    for (path, version) in paths {
        let value: Value = yaml_serde::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["schema_version"], version, "{}", path.display());
        let errors: Vec<_> = validator
            .iter_errors(&value)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", path.display());
    }
}

#[cfg(feature = "http")]
#[test]
fn httpbingo_examples_compile_and_round_trip_with_only_http_enabled() {
    use postman_flow::multi::{self, CompileOptions, DomainSet};

    let options = CompileOptions {
        domains: DomainSet::HTTP,
        ..Default::default()
    };
    let http = jsonschema::validator_for(&multi::multi_flow_schema_json(options.domains)).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/flows");
    let mut count = 0;
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if postman_flow::files::classify_file(&path).is_none() {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("httpbingo_") && name.ends_with(".http.yml"),
            "{name}"
        );
        let source = std::fs::read_to_string(&path).unwrap();
        let parse = |yaml: &str| {
            let value: Value = yaml_serde::from_str(yaml).unwrap();
            http.validate(&value)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            multi::parse_document(yaml).unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        let doc = parse(&source);
        let restored = parse(&multi::write_document_yaml(&doc).unwrap());
        assert_eq!(doc.summary(), restored.summary(), "{name}");
        for doc in [doc, restored] {
            let plan = doc
                .compile(&options)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(plan.schema_version(), 2, "{name}");
        }
        count += 1;
    }
    assert_eq!(count, 8);
}

#[test]
fn v1_still_rejects_v2_syntax_and_unknown_versions_never_match() {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    let v1 = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{
        "id":"send","request":{"kind":"http","method":"GET","url":{"literal":"https://example.test/"}}
    }]}});
    assert!(validator.is_valid(&v1));
    for expr in [
        json!({"get":{"value":{"literal":{}},"path":[]}}),
        json!({"merge":[{"literal":{}}]}),
        json!({"filter":{"items":{"literal":[]},"as":"item","max_items":1,"where":{"and":[]}}}),
        json!({"map":{"items":{"literal":[]},"as":"item","max_items":1,"value":{"input":"item"}}}),
        json!({"typed":postman_flow::kernel::FlowValue::from(true).to_typed_json()}),
        json!({"iteration_failures":true}),
    ] {
        let mut source = v1.clone();
        source["flow"]["outputs"] = json!([{"name":"result","value":expr}]);
        assert!(!validator.is_valid(&source), "{expr}");
        source["schema_version"] = json!(2);
        source["flow"]["steps"] = json!([{"id":"state","kind":"iteration_outcome"}]);
        assert!(validator.is_valid(&source), "v2 must accept {expr}");
    }
    for step in [
        json!({"id":"sql","kind":"sql","dialect":"sqlite","datasource":"db","sql":"SELECT 1"}),
        json!({"id":"tx","kind":"sql_transaction","dialect":"sqlite","datasource":"db","action":"begin","transaction":"t"}),
        json!({"id":"state","kind":"iteration_outcome"}),
    ] {
        let mut source = v1.clone();
        source["flow"]["steps"] = json!([step]);
        assert!(!validator.is_valid(&source));
        source["schema_version"] = json!(2);
        assert!(validator.is_valid(&source));
    }
    let mut source = v1.clone();
    source["datasources"] = json!({});
    assert!(!validator.is_valid(&source));
    for version in [json!(0), json!(999), json!("1"), json!(null), json!(true)] {
        let mut source = v1.clone();
        source["schema_version"] = version;
        assert!(!validator.is_valid(&source));
    }
    let mut missing = v1;
    missing.as_object_mut().unwrap().remove("schema_version");
    assert!(!validator.is_valid(&missing));
}

#[test]
fn postgres_is_v2_only_and_uses_named_params() {
    let schema = schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut doc: Value =
        yaml_serde::from_str(include_str!("../examples/multi_domain/accounts.flow.yaml")).unwrap();
    assert!(validator.is_valid(&doc));
    doc["flow"]["steps"][1]["params"] = json!([{"literal":1}]);
    assert!(!validator.is_valid(&doc));
    doc["flow"]["steps"][1] = json!({"kind":"sql_transaction","id":"persisted","dialect":"postgres","transaction":"t","action":"begin","datasource":"accounts"});
    assert!(validator.is_valid(&doc));
    doc["datasources"]["accounts"]["url_env"] = json!("ACCOUNTS_DATABASE_URL");
    assert!(!validator.is_valid(&doc));
    assert!(!schema["oneOf"][0].to_string().contains("postgres"));
}
