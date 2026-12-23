use super::{fs, json, Command, Host, Value};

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
    if matches!(key, "sql_parameters" | "transactions") || snippet.get("actual").is_some() {
        doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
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
            doc["flow"]["steps"] = json!([{"id":"read","kind":"sql","datasource":"db",
                "dialect":"sqlite","sql":"SELECT 1","assertions":[snippet]}]);
        }
        "transactions" => {
            doc["flow"]["steps"] = json!([snippet,{"id":"finish","kind":"sql_transaction","dialect":"sqlite",
                "datasource":"db","transaction":"tx","action":"commit"}]);
        }
        _ => panic!("unhandled snippet {key}"),
    }
    doc
}

// Cross-check the advertised fields against the same schema a client obtains.
// Context-dependent forms (e.g. named SQL parameters) have additional rules.
fn check_required_fields(defs: &Value, key: &str, topic: &Value) {
    let expected = match key {
        "get" | "merge" | "map" | "filter" | "calc" | "scope" => {
            let field = if key == "scope" { "input" } else { key };
            let variant = defs["expr"]["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["properties"].get(field).is_some())
                .unwrap();
            variant["properties"][field]
                .get("required")
                .unwrap_or(&variant["required"])
        }
        "includes" => &defs["include"]["required"],
        "iteration_outcome" | "transactions" => {
            let kind = &topic["example"]["kind"];
            let step = defs["step"]["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| &v["properties"]["kind"]["const"] == kind)
                .unwrap();
            &step["required"]
        }
        _ => return,
    };
    let fields = |list: &Value| {
        list.as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(fields(&topic["required_fields"]), fields(expected), "{key}");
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
            if version == 2 {
                check_required_fields(&schema["schema"]["$defs"], key, topic);
            }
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
