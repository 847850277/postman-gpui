use super::{fs, json, BTreeSet, Command, Host, Value};

fn producer(version: u64) -> Value {
    if version == 1 {
        json!({"id":"read","request":{"kind":"http","method":"GET","url":{"literal":"https://fixture.test"}},
            "exports":[{"name":"value","path":"$.value"}]})
    } else {
        json!({"id":"state","kind":"iteration_outcome"})
    }
}

// Supply only the surrounding context. The snippet itself comes from the wire.
fn document(version: u64, key: &str, snippet: &Value) -> Value {
    let mut doc =
        json!({"schema_version":version,"flow":{"name":"Snippet","steps":[producer(version)]}});
    if matches!(key, "scope" | "api_bindings") {
        doc["flow"]["inputs"] = json!([{"name":"customer"}]);
    }
    if let Some(name) = snippet["datasource"].as_str() {
        doc["datasources"] = json!({(name):{"dialect":snippet["dialect"]}});
    }
    match key {
        "calc" if version == 1 => {
            let request = &mut doc["flow"]["steps"][0]["request"];
            request["method"] = json!("POST");
            request["body"] = json!({"kind":"json","value":snippet});
        }
        "references" | "scope" | "calc" | "get" | "merge" | "map" | "filter" => {
            doc["flow"]["outputs"] = json!([{"name":"result","value":snippet}]);
        }
        "loop_exports" => {
            doc["flow"]["steps"] = json!([{"id":"each","kind":"for_each","items":{"literal":[1]},
                "as":"item","max_iterations":1,"steps":[producer(version)],"exports":[snippet]}]);
        }
        "includes" | "iteration_outcome" | "sql_parameters" => {
            doc["flow"]["steps"] = json!([snippet]);
        }
        "api_bindings" => {
            doc["apis"] = json!({"lookup":{"parameters":["key"],"request":{"method":"GET","url":{"input":"key"}}}});
            doc["flow"]["steps"] = json!([snippet]);
        }
        "assertions" if snippet["kind"] == "status" => {
            if version == 2 {
                doc["flow"]["steps"] = json!([{"id":"read","kind":"http","method":"GET","url":"https://fixture.test"}]);
            }
            doc["flow"]["steps"][0]["checks"] = json!([snippet]);
        }
        "assertions" => {
            doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
            doc["flow"]["steps"] = json!([{"id":"read","kind":"sql","datasource":"db",
                "dialect":"sqlite","sql":"SELECT 1","assertions":[snippet]}]);
        }
        "transactions" => {
            doc["flow"]["steps"] = json!([snippet,{"id":"finish","kind":"sql_transaction","dialect":snippet["dialect"],
                "datasource":snippet["datasource"],"transaction":snippet["transaction"],"action":"commit"}]);
        }
        _ => panic!("unhandled snippet {key}"),
    }
    doc
}

fn by_field<'a>(schema: &'a Value, field: &str) -> &'a Value {
    schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["properties"].get(field).is_some())
        .unwrap_or_else(|| panic!("no variant with field {field}"))
}

fn by_kind<'a>(schema: &'a Value, kind: &str) -> &'a Value {
    schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["properties"]["kind"]["const"] == kind)
        .unwrap_or_else(|| panic!("no variant with kind {kind}"))
}

fn fields(list: &Value) -> BTreeSet<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

// A required nested object is represented by its required leaf paths in help.
fn nested_fields(parent: &Value, key: &str, child: &Value) -> BTreeSet<String> {
    let mut names = fields(&parent["required"]);
    assert!(names.remove(key));
    names.extend(
        fields(&child["required"])
            .into_iter()
            .map(|name| format!("{key}.{name}")),
    );
    names
}

// Select the schema variant illustrated by each snippet, including v1's
// nested request, named step references, and both HTTP and SQL assertions.
fn check_required_fields(version: u64, defs: &Value, key: &str, topic: &Value) {
    let v1 = version == 1;
    let expr = &defs[if v1 { "value_reference" } else { "expr" }];
    let steps = &defs["step"];
    let expected = match key {
        "references" | "loop_exports" => {
            let reference = if v1 {
                &defs["step_ref"]
            } else {
                by_field(&defs["stepRef"], "name")
            };
            if key == "references" {
                nested_fields(by_field(expr, "output"), "output", reference)
            } else {
                let export = if v1 {
                    &defs["collection_export"]
                } else {
                    &by_kind(steps, "for_each")["properties"]["exports"]["items"]
                };
                nested_fields(export, "collect", reference)
            }
        }
        "scope" => fields(&by_field(expr, "input")["required"]),
        "calc" => {
            let expressions = if v1 { &defs["json_expression"] } else { expr };
            fields(&by_field(expressions, "calc")["required"])
        }
        "get" | "map" | "filter" => fields(&by_field(expr, key)["properties"][key]["required"]),
        "merge" => fields(&by_field(expr, key)["required"]),
        "includes" => fields(&defs["include"]["required"]),
        "iteration_outcome" => fields(&by_kind(steps, "iteration_outcome")["required"]),
        "api_bindings" if v1 => nested_fields(
            &defs["http_step"],
            "request",
            by_kind(&defs["request"], "api"),
        ),
        "api_bindings" => fields(&by_field(steps, "api")["required"]),
        "assertions" if topic["example"].get("actual").is_some() => {
            fields(&by_kind(steps, "sql")["properties"]["assertions"]["items"]["required"])
        }
        "assertions" => {
            let checks = &defs[if v1 { "check" } else { "httpCheck" }];
            fields(&by_kind(checks, "status")["required"])
        }
        "sql_parameters" => fields(&by_kind(steps, "sql")["required"]),
        "transactions" => fields(&by_kind(steps, "sql_transaction")["required"]),
        _ => panic!("missing schema comparison for {key}"),
    };
    assert_eq!(
        fields(&topic["required_fields"]),
        expected,
        "v{version} {key}"
    );
}

#[test]
fn every_help_snippet_compiles_with_its_version_and_domains() {
    for (version, domains) in [
        (1, "http"),
        (2, "http"),
        (2, "sql"),
        (2, "none"),
        (2, "http,sql"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let fragment = json!({"flow":{"steps":[producer(version)]}});
        fs::write(root.path().join("steps.yml"), fragment.to_string()).unwrap();
        let mut host = Host::start(
            Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
                .arg("--root")
                .arg(root.path())
                .args(["--domains", domains]),
        );
        let args = json!({"schema_version":version});
        let schema = host.tool("get_dsl_schema", args.clone());
        let index = host.tool("get_dsl_help", args);
        assert_eq!(schema["domains"], index["domains"]);
        for summary in index["topics"].as_array().unwrap() {
            let key = summary["key"].as_str().unwrap();
            if version == 1 {
                assert!(
                    matches!(
                        key,
                        "references"
                            | "scope"
                            | "calc"
                            | "loop_exports"
                            | "includes"
                            | "api_bindings"
                            | "assertions"
                    ),
                    "{key}"
                );
            }
            let detail = host.tool(
                "get_dsl_help",
                json!({"schema_version":version,"topic":key}),
            );
            let topic = &detail["topic"];
            assert_eq!(summary["summary"], topic["summary"]);
            for field in ["required_fields", "common_mistakes", "related_topics"] {
                assert!(
                    !topic[field].as_array().unwrap().is_empty(),
                    "{key}.{field}"
                );
            }
            check_required_fields(version, &schema["schema"]["$defs"], key, topic);
            let doc = document(version, key, &topic["example"]);
            let result = host.tool("validate_flow", json!({"document":doc}));
            assert_eq!(
                result["valid"], true,
                "v{version} {domains} {key}: {result}"
            );
        }
        host.finish();
    }
}

#[test]
fn conditional_fields_match_api_parameters_and_sql_placeholders() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root.path()),
    );
    for (version, path, error) in [
        (1, "request.bindings", "MissingArgument"),
        (2, "bindings", "HttpBindings"),
    ] {
        let detail = host.tool(
            "get_dsl_help",
            json!({"schema_version":version,"topic":"api_bindings"}),
        );
        let topic = &detail["topic"];
        assert!(topic["conditional_fields"][path]
            .as_str()
            .unwrap()
            .contains("parameters"));
        let mut doc = document(version, "api_bindings", &topic["example"]);
        // Keep the request valid both with and without a declared parameter.
        doc["apis"]["lookup"]["request"]["url"] = json!({"literal":"https://fixture.test"});
        let step = &mut doc["flow"]["steps"][0];
        let request = if version == 1 {
            &mut step["request"]
        } else {
            step
        };
        request.as_object_mut().unwrap().remove("bindings");
        let missing = host.tool("validate_flow", json!({"document":doc}));
        assert_eq!(missing["diagnostics"][0]["code"], error, "{missing}");
        doc["apis"]["lookup"]["parameters"] = json!([]);
        let valid = host.tool("validate_flow", json!({"document":doc}));
        assert_eq!(valid["valid"], true, "{valid}");
    }

    let detail = host.tool("get_dsl_help", json!({"topic":"sql_parameters"}));
    let topic = &detail["topic"];
    assert!(topic["conditional_fields"]["params"]
        .as_str()
        .unwrap()
        .contains("placeholders"));
    let mut doc = document(2, "sql_parameters", &topic["example"]);
    doc["flow"]["steps"][0]
        .as_object_mut()
        .unwrap()
        .remove("params");
    let missing = host.tool("validate_flow", json!({"document":doc}));
    assert_eq!(
        missing["diagnostics"][0]["code"], "SqlParameters",
        "{missing}"
    );
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 1");
    let valid = host.tool("validate_flow", json!({"document":doc}));
    assert_eq!(valid["valid"], true, "{valid}");
    host.finish();
}

#[test]
fn sql_snippets_use_only_visible_profiles_and_match_their_dialect() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("catalog.yml");
    for (profiles, target) in [
        ("{demo: {dialect: sqlite}}", Some(("demo", "sqlite"))),
        (
            "{'/hidden': {dialect: sqlite}, reports: {dialect: mysql}}",
            Some(("reports", "mysql")),
        ),
        ("{'/hidden': {dialect: sqlite}}", None),
        ("{}", None),
    ] {
        fs::write(&catalog, format!("datasources: {profiles}")).unwrap();
        let mut host = Host::start(
            Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
                .arg("--root")
                .arg(root.path())
                .arg("--datasources")
                .arg(&catalog),
        );
        for key in ["sql_parameters", "transactions"] {
            let detail = host.tool("get_dsl_help", json!({"topic":key}));
            assert!(!detail.to_string().contains("/hidden"));
            let topic = &detail["topic"];
            let snippet = &topic["example"];
            if let Some((name, dialect)) = target {
                assert!(topic.get("example_note").is_none());
                assert_eq!(snippet["datasource"], name);
                assert_eq!(snippet["dialect"], dialect);
                let doc = document(2, key, snippet);
                let validation = host.tool("validate_flow", json!({"document":doc}));
                assert_eq!(validation["valid"], true, "{key}: {validation}");
            } else {
                let note = topic["example_note"].as_str().unwrap();
                assert!(note.contains("placeholder") && note.contains("dialect"));
            }
        }
        host.finish();
    }
}

#[test]
fn sql_cell_help_distinguishes_an_absent_row_from_an_absent_column() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("flows");
    fs::create_dir(&root).unwrap();
    let policy = temp.path().join("policy.yml");
    fs::write(
        &policy,
        "domains: [sql]\ndatasources: {db: {dialect: sqlite, path: query.sqlite}}",
    )
    .unwrap();
    let mut host = Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .arg("--root")
            .arg(root)
            .args(["--enable-run", "--policy"])
            .arg(policy),
    );
    let help = host.tool("get_dsl_help", json!({"topic":"assertions"}));
    let guidance = help["topic"]["common_mistakes"].to_string();
    assert!(
        guidance.contains("row returns null") && guidance.contains("column raises SqlProjection")
    );
    let check = json!({"actual":{"kind":"cell","row":0,"column":"value"},"predicate":"eq","expected":{"literal":null}});
    let mut doc = document(2, "assertions", &check);
    doc["flow"]["steps"][0]["sql"] = json!("SELECT 1 AS value WHERE 0");
    let absent_row = host.tool("run_flow", json!({"document":doc}));
    assert_eq!(absent_row["outcome"], "succeeded", "{absent_row}");
    doc["flow"]["steps"][0]["assertions"][0]["actual"]["column"] = json!("unknown");
    let absent_column = host.tool("run_flow", json!({"document":doc}));
    assert_eq!(absent_column["outcome"], "failed", "{absent_column}");
    assert_eq!(absent_column["diagnostics"][0]["code"], "SqlProjection");
    host.finish();
}
