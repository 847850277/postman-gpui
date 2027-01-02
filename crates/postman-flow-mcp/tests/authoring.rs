use postman_flow::multi::{self, DomainSet};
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
fn document(steps: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"agent draft","steps":steps}})
}
fn query(text: &str) -> Value {
    json!({"kind":"sql","id":"read","sql":text,"datasource":"db","dialect":"sqlite"})
}

#[test]
fn schemas_respect_the_host_scope() {
    let dir = tempfile::tempdir().unwrap();
    for domains in [
        DomainSet::NONE,
        DomainSet::HTTP,
        DomainSet::SQL,
        DomainSet::ALL,
    ] {
        let server = server(dir.path(), domains);
        let schema = |version, subset: Option<Vec<&str>>| {
            server.schema(Parameters(SchemaArguments {
                schema_version: version,
                domains: subset.map(|v| v.into_iter().map(String::from).collect()),
            }))
        };
        let default = schema(None, None).unwrap().0;
        assert_eq!(default.schema_version, 2);
        assert_eq!(default.schema.to_string().contains("postgres"), domains.sql);
        assert_eq!(default.schema, multi::multi_flow_schema_json(domains));
        assert_eq!(default.domains.contains(&"http".into()), domains.http);
        assert_eq!(default.domains.contains(&"sql".into()), domains.sql);
        assert_eq!(
            default.rules.iter().any(|s| s.contains("HTTP")),
            domains.http
        );
        assert_eq!(default.rules.iter().any(|s| s.contains("SQL")), domains.sql);
        assert!(schema(Some(1), None).is_err());
        assert!(schema(Some(1), Some(vec!["sql"])).is_err());
        assert!(schema(Some(3), None).is_err());
        assert!(schema(None, Some(vec!["unknown"])).is_err());
        assert!(schema(Some(1), Some(vec![])).is_err());
        assert!(schema(Some(1), Some(vec!["http", "sql"])).is_err());
        assert!(schema(None, Some(vec!["none", "http"])).is_err());
        assert_eq!(
            schema(None, Some(vec!["none"])).unwrap().0.domains,
            Vec::<String>::new()
        );
        assert!(serde_json::from_value::<SchemaArguments>(json!({"extra":true})).is_err());
        let nullable: SchemaArguments =
            serde_json::from_value(json!({"schema_version":null,"domains":null})).unwrap();
        assert!(nullable.schema_version.is_none() && nullable.domains.is_none());
        assert_eq!(
            schema(Some(3), None).err().as_deref(),
            Some(
                multi::FlowDiagnostic::unsupported_version()
                    .to_string()
                    .as_str()
            )
        );
        assert_eq!(
            schema(None, Some(vec!["unknown"])).err().as_deref(),
            Some("unknown domain (expected http, sql or none)")
        );
        assert_eq!(
            schema(None, Some(vec!["none", "http"])).err().as_deref(),
            Some("none must be the only domain")
        );
        for (name, enabled) in [("http", domains.http), ("sql", domains.sql)] {
            if !enabled {
                assert_eq!(
                    schema(Some(2), Some(vec![name])).err().as_deref(),
                    Some("requested domain is disabled on this server")
                );
            }
        }
        assert_eq!(schema(Some(2), Some(vec!["sql"])).is_ok(), domains.sql);
        assert_eq!(schema(None, Some(vec!["http"])).is_ok(), domains.http);
        assert_eq!(
            schema(None, Some(vec![])).unwrap().0.schema,
            multi::multi_flow_schema_json(DomainSet::NONE)
        );
    }
}

#[test]
fn unsupported_versions_are_located_even_without_domains() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path(), DomainSet::NONE);
    for version in [1, 3] {
        let result = server
            .check(Parameters(FlowSource {
                yaml: Some(format!("flow: {{}}\nschema_version: {version}")),
                ..Default::default()
            }))
            .unwrap()
            .0;
        assert!(!result.valid);
        let d = &result.diagnostics[0];
        assert_eq!(d.code, "UnsupportedVersion");
        assert_eq!(d.location.field, "schema_version");
        assert_eq!((d.location.line, d.location.column), (Some(2), Some(1)));
        assert!(d.hint.contains("schema_version: 2"));
    }
}

#[test]
fn check_reports_repairable_parse_scope_and_guardrail_errors() {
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
        let result = server.check(source(&bad)).unwrap().0;
        assert!(!result.valid && result.summary.is_none());
        let d = &result.diagnostics[0];
        assert_eq!(d.code, code, "{}", d.message);
        assert!(!d.location.field.is_empty() && !d.hint.is_empty() && !d.message.is_empty());
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains("private-canary"));
    }
    let result = server.check(source(&good)).unwrap().0;
    assert!(result.valid && result.diagnostics.is_empty());
    let summary = result.summary.unwrap();
    assert_eq!(summary.schema_version, 2);
    assert_eq!(summary.step_count, 1);
    assert_eq!(summary.name, "agent draft");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn datasource_files_accept_mixed_profiles_and_reject_duplicate_names() {
    let dir = tempfile::tempdir().unwrap();
    let one = dir.path().join("one.yml");
    let two = dir.path().join("two.json");
    fs::write(
        &one,
        "datasources: {db: {dialect: sqlite, path: db.sqlite}, draft: {dialect: mysql}}",
    )
    .unwrap();
    fs::write(
        &two,
        r#"{"datasources":{"extra":{"dialect":"sqlite","path":"extra.sqlite"}}}"#,
    )
    .unwrap();
    let config = FlowMcpConfig {
        root: dir.path().into(),
        datasources: vec![one, two.clone()],
        ..Default::default()
    };
    FlowMcpServer::with_config(config.clone()).unwrap();
    assert!(!dir.path().join("db.sqlite").exists());
    for duplicate in ["db", "draft"] {
        fs::write(
            &two,
            json!({"datasources":{duplicate:{"dialect":"sqlite"}}}).to_string(),
        )
        .unwrap();
        assert!(FlowMcpServer::with_config(config.clone()).is_err());
    }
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
    for key in ["url", "url_env", "dsn", "password"] {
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
        assert!(!server.check(source(&doc)).unwrap().0.valid);
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn rejects_invalid_invocations_and_confines_every_file_operation() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(dir.path(), DomainSet::NONE);
    for invalid in [
        FlowSource::default(),
        FlowSource {
            document: Some(BTreeMap::new()),
            yaml: Some("x".into()),
            ..Default::default()
        },
    ] {
        assert!(server.check(Parameters(invalid)).is_err());
    }
    for path in [
        "",
        "bad.txt",
        "a/../b.flow.yml",
        "a/./b.flow.yaml",
        "/b.http.yaml",
        "C:/b.flow.yaml",
    ] {
        assert!(server
            .check(Parameters(FlowSource {
                path: Some(path.into()),
                ..Default::default()
            }))
            .is_err());
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
