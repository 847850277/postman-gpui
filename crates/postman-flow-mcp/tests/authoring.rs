use postman_flow::multi::{self, CompileOptions, DomainSet};
use postman_flow_mcp::*;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};

fn server(root: &Path, domains: DomainSet) -> FlowMcpServer {
    FlowMcpServer::with_config(FlowMcpConfig {
        root: root.into(),
        domains,
        ..Default::default()
    })
    .unwrap()
}
fn source(v: &Value) -> Parameters<FlowSource> {
    Parameters(FlowSource {
        yaml: Some(v.to_string()),
        ..Default::default()
    })
}

#[test]
fn cleanup_and_group_validation_preserves_nested_projection() {
    let dir = tempfile::tempdir().unwrap();
    let draft: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/cleanup.flow.yml"
    ))
    .unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let host = server(dir.path(), domains);
        let result = host.validate_flow(source(&draft)).unwrap().0;
        assert!(result.valid, "{:?}", result.diagnostics);
        let summary = result.summary.unwrap();
        assert_eq!(summary.cleanup.len(), 1);
        assert_eq!(summary.steps[0].request_kind, "group");
        let mut bad = draft.clone();
        bad["flow"]["finally"]["timeout_ms"] = json!(0);
        let invalid = host.validate_flow(source(&bad)).unwrap().0;
        assert!(!invalid.valid);
        assert!(invalid
            .diagnostics
            .iter()
            .any(|d| d.location.field.contains("finally")));
    }
}
fn document(steps: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"agent draft","steps":steps}})
}
fn query(text: &str) -> Value {
    json!({"kind":"sql","id":"read","sql":text,"datasource":"db","dialect":"sqlite"})
}

#[test]
fn encoding_and_conversion_schemas_match_authoring_and_safe_reference_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let draft: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/encoding.flow.yml"
    ))
    .unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        assert!(
            server(dir.path(), domains)
                .validate_flow(source(&draft))
                .unwrap()
                .0
                .valid
        );
    }
    let host = server(dir.path(), DomainSet::HTTP);
    let invalid = document(
        json!([{"kind":"http","id":"send","method":"GET","url":"https://example.test","query":[{"name":"q","value":{"to_int":{"input":"missing"}}}]}]),
    );
    let result = host.validate_flow(source(&invalid)).unwrap().0;
    assert!(!result.valid);
    assert!(result
        .diagnostics
        .iter()
        .any(|d| d.location.field.ends_with("query[0].value")));
}

#[test]
fn pure_assertions_and_json_checks_are_validated_in_their_selected_domains() {
    let dir = tempfile::tempdir().unwrap();
    let draft: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/assert.flow.yml"
    ))
    .unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let host = server(dir.path(), domains);
        let result = host.validate_flow(source(&draft)).unwrap().0;
        assert!(result.valid);
        assert_eq!(result.summary.unwrap().steps[1].request_kind, "assert");
        let mut invalid = draft.clone();
        invalid["flow"]["steps"][1]["condition"] =
            json!({"eq":[{"input":"undeclared"},{"literal":"synthetic-input"}]});
        let invalid = host.validate_flow(source(&invalid)).unwrap().0;
        assert!(!invalid.valid);
        assert!(invalid.diagnostics.iter().any(|d| d.code == "UnknownInput"));
        let http = document(
            json!([{"kind":"http","id":"check","method":"GET","url":"https://example.test/","checks":[{"kind":"json","path":"$['items'][*]","predicate":"len","expected":{"literal":2}}]}]),
        );
        assert_eq!(
            host.validate_flow(source(&http)).unwrap().0.valid,
            domains.http
        );
    }
}
fn args(path: &str, draft: &Value) -> Parameters<CreateFlowArguments> {
    Parameters(CreateFlowArguments {
        path: path.into(),
        document: serde_json::from_value(draft.clone()).unwrap(),
        overwrite: false,
    })
}

#[test]
fn schemas_and_examples_respect_the_host_scope() {
    let dir = tempfile::tempdir().unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let server = server(dir.path(), domains);
        let schema = |version, subset: Option<Vec<&str>>| {
            server.get_dsl_schema(Parameters(SchemaArguments {
                schema_version: version,
                domains: subset.map(|v| v.into_iter().map(String::from).collect()),
            }))
        };
        let default = schema(None, None).unwrap().0;
        assert_eq!(default.schema_version, 2);
        assert_eq!(default.schema, multi::multi_flow_schema_json(domains));
        assert_eq!(default.domains.contains(&"http".into()), domains.http);
        assert_eq!(default.domains.contains(&"sql".into()), domains.sql);
        assert_eq!(
            default.rules.iter().any(|s| s.contains("HTTP")),
            domains.http
        );
        assert_eq!(default.rules.iter().any(|s| s.contains("SQL")), domains.sql);
        assert_eq!(schema(Some(1), None).is_ok(), domains.http);
        assert!(schema(Some(1), Some(vec!["sql"])).is_err());
        assert!(schema(Some(3), None).is_err());
        assert!(schema(None, Some(vec!["unknown"])).is_err());
        assert_eq!(schema(Some(2), Some(vec!["sql"])).is_ok(), domains.sql);
        assert_eq!(schema(None, Some(vec!["http"])).is_ok(), domains.http);
        assert_eq!(
            schema(None, Some(vec![])).unwrap().0.schema,
            multi::multi_flow_schema_json(DomainSet::NONE)
        );
        let examples = server.list_flow_examples().unwrap().0.examples;
        let names: Vec<_> = examples.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names.contains(&"sql_scalar"), domains.sql);
        assert_eq!(names.contains(&"minimal"), domains.http);
        for name in [
            "api_db_verification",
            "binance_price_monitor",
            "controlled_batch_renewal",
        ] {
            assert_eq!(names.contains(&name), domains == DomainSet::ALL);
        }
        for example in examples {
            multi::parse_document(&example.document.to_string())
                .unwrap()
                .compile(&CompileOptions {
                    domains,
                    ..Default::default()
                })
                .unwrap();
            assert!(
                server
                    .validate_flow(source(&example.document))
                    .unwrap()
                    .0
                    .valid
            );
        }
        assert!(server.get_dsl_reference().contains("iteration_outcome"));
    }
}

#[test]
fn agent_can_repair_parse_scope_and_guardrail_errors_before_saving() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path(), DomainSet::SQL);
    let mut good = document(json!([query("SELECT :n AS n")]));
    good["flow"]["steps"][0]["params"] = json!({"n":{"literal":3}});
    good["flow"]["steps"][0]["exports"] = json!({"n":{"projection":{"kind":"scalar"}}});
    good["flow"]["steps"][0]["assertions"] =
        json!([{"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":1}}]);
    good["datasources"] = json!({"db":{"dialect":"sqlite"}});
    for (code, mut bad) in [
        ("UnknownField", {
            let mut d = good.clone();
            d["flow"]["stray"] = json!("private-canary");
            d
        }),
        (
            "DomainDisabled",
            document(json!([{"id":"http","kind":"http","method":"GET","url":"u"}])),
        ),
        (
            "UnknownStepKind",
            document(json!([{"id":"bad","kind":"unregistered"}])),
        ),
        ("InvalidDatasource", {
            let mut d = good.clone();
            d["datasources"]["db"]["url"] = json!("mysql://user:private-canary@host/db");
            d
        }),
        ("UnavailableOutput", {
            let mut d = good.clone();
            d["flow"]["steps"][0]["params"]["n"] = json!({"step":"later","output":"id"});
            d
        }),
        (
            "SqlReadOnly",
            document(json!([query("DELETE FROM t WHERE id=1")])),
        ),
        ("SqlWhereRequired", {
            let mut q = query("UPDATE t SET id=1");
            q["mode"] = json!("write");
            document(json!([q]))
        }),
        (
            "SqlInterpolation",
            document(json!([query("SELECT '{{private-canary}}'")])),
        ),
    ] {
        if bad.get("datasources").is_none() {
            bad["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"update":true,"table_allowlist":["t"]}}});
        }
        let result = server.validate_flow(source(&bad)).unwrap().0;
        assert!(!result.valid && result.summary.is_none() && result.canonical_yaml.is_none());
        assert_eq!(result.schema_version, Some(2));
        let d = &result.diagnostics[0];
        assert_eq!(d.code, code, "{}", d.message);
        assert!(!d.location.field.is_empty() && !d.hint.is_empty() && !d.message.is_empty());
        for message in [
            server.inspect_flow(source(&bad)).err().unwrap(),
            server
                .create_flow(args("bad.flow.yml", &bad))
                .err()
                .unwrap(),
        ] {
            assert!(!message.contains("private-canary"));
            assert_eq!(
                serde_json::from_str::<Value>(&message).unwrap()[0]["code"],
                code
            );
        }
        assert!(!dir.path().join("bad.flow.yml").exists());
    }
    let result = server.validate_flow(source(&good)).unwrap().0;
    assert!(result.valid && result.diagnostics.is_empty());
    let saved = server
        .create_flow(args("out/valid.flow.yaml", &good))
        .unwrap()
        .0;
    assert_eq!(
        result.canonical_yaml.as_deref(),
        Some(saved.canonical_yaml.as_str())
    );
    let summary = server
        .inspect_flow(Parameters(FlowSource {
            path: Some(saved.path.clone()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert_eq!(summary.schema_version, 2);
    assert_eq!(summary.steps[0].checks, 1);
    assert_eq!(summary.steps[0].exports, ["n"]);
    assert_eq!(
        fs::read_to_string(dir.path().join(saved.path)).unwrap(),
        saved.canonical_yaml
    );
}

#[test]
fn static_catalog_is_credential_free_and_restricts_all_authoring_tools() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata.yml");
    let config = FlowMcpConfig {
        root: dir.path().into(),
        datasources: vec![path.clone()],
        ..Default::default()
    };
    for key in ["url", "url_env", "path", "dsn", "password"] {
        fs::write(
            &path,
            format!("datasources: {{db: {{dialect: sqlite, {key}: private-canary}}}}"),
        )
        .unwrap();
        let e = FlowMcpServer::with_config(config.clone()).err().unwrap();
        assert!(!e.contains("private-canary"));
    }
    fs::write(&path, "datasources: {db: {dialect: sqlite}}").unwrap();
    let server = FlowMcpServer::with_config(config).unwrap();
    let mut doc = document(json!([query("SELECT 1")]));
    for metadata in [
        json!({"absent":{"dialect":"sqlite"}}),
        json!({"db":{"dialect":"mysql"}}),
        json!({"db":{"dialect":"sqlite","sensitive":true}}),
        json!({"db":{"dialect":"sqlite","write_policy":{"update":true,"table_allowlist":["t"]}}}),
    ] {
        doc["datasources"] = metadata;
        assert!(!server.validate_flow(source(&doc)).unwrap().0.valid);
        assert!(server.inspect_flow(source(&doc)).is_err());
        assert!(server.create_flow(args("invalid.flow.yml", &doc)).is_err());
    }
    assert!(dir.path().read_dir().unwrap().count() == 1);
    assert!(server
        .list_flow_examples()
        .unwrap()
        .0
        .examples
        .iter()
        .all(|e| e.name != "api_db_verification"));
}

#[test]
fn rejects_invalid_invocations_and_confines_every_file_operation() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path(), DomainSet::NONE);
    let doc = document(json!([{"id":"s","kind":"iteration_outcome"}]));
    for invalid in [
        FlowSource::default(),
        FlowSource {
            document: Some(BTreeMap::new()),
            yaml: Some("x".into()),
            ..Default::default()
        },
    ] {
        assert!(server.validate_flow(Parameters(invalid)).is_err());
    }
    for path in [
        "",
        "bad.txt",
        "a/../b.flow.yml",
        "a/./b.flow.yaml",
        "/b.http.yaml",
        "C:/b.flow.yaml",
    ] {
        assert!(server.create_flow(args(path, &doc)).is_err(), "{path}");
        assert!(server
            .validate_flow(Parameters(FlowSource {
                path: Some(path.into()),
                ..Default::default()
            }))
            .is_err());
    }
    let path = "safe.http.yaml";
    server.create_flow(args(path, &doc)).unwrap();
    assert!(server.create_flow(args(path, &doc)).is_err());
    let mut overwrite = args(path, &doc);
    overwrite.0.overwrite = true;
    server.create_flow(overwrite).unwrap();
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("escape")).unwrap();
        assert!(server
            .create_flow(args("escape/sub/file.flow.yaml", &doc))
            .is_err());
        assert!(!outside.path().join("sub").exists());
        std::os::unix::fs::symlink(dir.path().join(path), dir.path().join("link.flow.yaml"))
            .unwrap();
        assert!(server
            .inspect_flow(Parameters(FlowSource {
                path: Some("link.flow.yaml".into()),
                ..Default::default()
            }))
            .is_err());
    }
}

#[test]
fn module_validation_uses_host_root_and_keeps_declarations_lossless() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("modules")).unwrap();
    std::fs::write(
        dir.path().join("modules/encode.flow.yml"),
        include_str!("../../postman-flow/tests/fixtures/modules/encode.flow.yml"),
    )
    .unwrap();
    let server = FlowMcpServer::new(dir.path(), None).unwrap();
    let source = include_str!("../../postman-flow/tests/fixtures/modules/entry.flow.yml");
    let result = server
        .validate_flow(Parameters(FlowSource {
            yaml: Some(source.into()),
            ..Default::default()
        }))
        .unwrap()
        .0;
    assert!(result.valid, "{:?}", result.diagnostics);
    assert!(result
        .canonical_yaml
        .unwrap()
        .contains("modules/encode.flow.yml"));
    for path in [
        "../encode.flow.yml",
        "/encode.flow.yml",
        "C:/encode.flow.yml",
        "missing.flow.yml",
    ] {
        let source = source.replace("modules/encode.flow.yml", path);
        let result = server
            .validate_flow(Parameters(FlowSource {
                yaml: Some(source),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert!(!result.valid);
        assert!(result.diagnostics[0].location.source.is_some());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            dir.path().join("modules/encode.flow.yml"),
            dir.path().join("escape.flow.yml"),
        )
        .unwrap();
        let result = server
            .validate_flow(Parameters(FlowSource {
                yaml: Some(source.replace("modules/encode.flow.yml", "escape.flow.yml")),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert_eq!(result.diagnostics[0].code, "ModuleRead");
    }
}

#[test]
fn outcome_annotations_share_domain_closed_schema_validation_and_safe_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let draft: Value = yaml_serde::from_str(include_str!(
        "../../postman-flow/tests/fixtures/outcomes.flow.yml"
    ))
    .unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let host = server(dir.path(), domains);
        let valid = host.validate_flow(source(&draft)).unwrap().0;
        assert!(valid.valid, "{:?}", valid.diagnostics);
        assert!(valid.summary.unwrap().steps[0].conditional);
        let schema = host
            .get_dsl_schema(Parameters(SchemaArguments {
                schema_version: Some(2),
                domains: None,
            }))
            .unwrap()
            .0
            .schema;
        assert_eq!(schema, multi::multi_flow_schema_json(domains));
        let mut bad = draft.clone();
        bad["flow"]["steps"][0]["steps"][0]["known_issue"]["expected"]["assertions"] =
            json!(["synthetic-invalid-reference"]);
        let result = host.validate_flow(source(&bad)).unwrap().0;
        assert!(!result.valid);
        let text = serde_json::to_string(&result).unwrap();
        assert!(text.contains("InvalidClassification"));
        assert!(!text.contains("synthetic-invalid-reference"));
    }
}
