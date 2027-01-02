use postman_flow::FLOW_DOCUMENT_SCHEMA_JSON;
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

fn schema() -> Value {
    serde_json::from_str(FLOW_DOCUMENT_SCHEMA_JSON).unwrap()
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
                    assert!(pointer.starts_with("/$defs/"));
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
fn document_is_draft_2020_12_with_only_root_definitions_and_references() {
    let schema = schema();
    jsonschema::draft202012::meta::validate(&schema).unwrap();
    jsonschema::validator_for(&schema).unwrap();
    assert_root_layout(&schema, &schema, true);
    assert_eq!(schema["properties"]["schema_version"]["const"], 2);
    assert!(schema.get("oneOf").is_none());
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
fn editor_schema_exactly_tracks_the_all_domain_runtime_schema() {
    let runtime = postman_flow::multi_flow_schema_json(postman_flow::DomainSet::ALL);
    let mut saved = schema();
    adapt_item_limits(&mut saved, u64::MAX, usize::MAX as u64);
    assert_eq!(
        saved, runtime,
        "Synchronize flow.schema.json when changing the runtime schema"
    );
}

#[test]
fn item_limit_portability_adjustment_changes_only_the_two_platform_bounds() {
    let original = schema();
    let mut portable = original.clone();
    adapt_item_limits(&mut portable, u64::MAX, u32::MAX.into());
    adapt_item_limits(&mut portable, u32::MAX.into(), u64::MAX);
    assert_eq!(portable, original);
}

#[test]
fn absent_or_empty_includes_require_local_steps() {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    let step = json!({"id":"state","kind":"iteration_outcome"});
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
            let mut document = json!({"schema_version":2,"flow":{"name":"includes contract"}});
            if let Some(includes) = &includes {
                document["includes"] = includes.clone();
            }
            if let Some(steps) = steps {
                document["flow"]["steps"] = steps;
            }

            assert_eq!(
                validator.is_valid(&document),
                supplies_steps || nonempty,
                "{document}"
            );
        }
    }
}

#[test]
fn every_shipped_document_validates_with_the_editor_schema() {
    let schema = schema();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = vec![root.join("examples/includes/entry.flow.yml")];
    let mut directories = vec![
        ("examples/flows".into(), ".yml"),
        ("examples/multi_domain".into(), ".flow.yaml"),
        ("tests/fixtures".into(), ".http.yml"),
        ("../postman-cli/tests/fixtures".into(), ".http.yml"),
        ("../../tests/fixtures/flows/v2".into(), ".http.yml"),
        ("../postman-flow-mcp/examples/workspace".into(), ".flow.yml"),
    ];
    for suite in std::fs::read_dir(root.join("../postman-flow-e2e/suites")).unwrap() {
        let directory = suite.unwrap().path().join("flows");
        if directory.is_dir() {
            directories.push((directory, ".http.yml"));
        }
    }
    for (directory, suffix) in directories {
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
                paths.push(path);
                count += 1;
            }
        }
        assert!(count > 0);
    }
    paths.sort();
    for path in paths {
        let value: Value = yaml_serde::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["schema_version"], 2, "{}", path.display());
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
fn unsupported_versions_are_located_before_domain_validation() {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    for version in [
        json!(1),
        json!(0),
        json!(-1),
        json!(999),
        json!("2"),
        json!(null),
        json!(true),
    ] {
        let doc = json!({"schema_version":version,"flow":{"name":"test","steps":[{"id":"state","kind":"iteration_outcome"}]}});
        assert!(!validator.is_valid(&doc));
        for source in [
            doc.to_string(),
            format!("flow: {{steps: [private-canary]}}\nschema_version: {version}\n"),
        ] {
            let problem = postman_flow::multi::compile_flow(&source, &Default::default())
                .err()
                .unwrap();
            let d = &problem.diagnostics()[0];
            assert_eq!(d.code, "UnsupportedVersion");
            assert_eq!(d.location.field, "schema_version");
            assert_eq!(d.location.line, Some(source.lines().count()));
            assert!(d.location.column.is_some());
            for guide in ["schema_version: 2", "Flow v2 reference", "MCP schema {}"] {
                assert!(d.hint.contains(guide));
            }
            assert!(!format!("{problem:?}").contains("private-canary"));
        }
    }
    assert!(!validator.is_valid(&json!({"flow":{}})));
}

#[test]
fn json_version_location_ignores_nested_fields_and_handles_surrogate_pairs() {
    let source = r#"{"flow":{"name":"\uD83D\uDE80","schema_version":2},
  "schema_version":1}"#;
    let problem = postman_flow::multi::parse_document(source).err().unwrap();
    let d = &problem.diagnostics()[0];
    assert_eq!(d.code, "UnsupportedVersion");
    assert_eq!((d.location.line, d.location.column), (Some(2), Some(3)));
}

#[test]
fn version_location_requires_the_entire_scalar_key() {
    let source = r#"{"schema_version": 1, "schema_version\u0000other": 3}"#;
    let problem = postman_flow::multi::parse_document(source).err().unwrap();
    let diagnostic = &problem.diagnostics()[0];
    assert_eq!(diagnostic.code, "UnsupportedVersion");
    assert_eq!(diagnostic.location.column, Some(2));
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
}
