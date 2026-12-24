use super::*;
use serde_json::json;
use std::fs;
use tempfile::tempdir;

fn minimal_document() -> BTreeMap<String, Value> {
    serde_json::from_value(json!({
        "schema_version": 1,
        "flow": {
            "name": "generated",
            "inputs": [{"name": "host", "default": "https://example.com"}],
            "steps": [{
                "id": "status",
                "request": {
                    "kind": "http",
                    "method": "GET",
                    "url": {"concat": [
                        {"input": "host"},
                        {"literal": "/status/200"}
                    ]}
                },
                "checks": [{"kind": "status", "equals": 200}]
            }]
        }
    }))
    .unwrap()
}

#[test]
fn creates_canonical_yaml_inside_root() {
    let directory = tempdir().unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    let output = server
        .create_flow(Parameters(CreateFlowArguments {
            path: "flows/generated.http.yml".to_owned(),
            document: minimal_document(),
            overwrite: false,
        }))
        .unwrap()
        .0;

    assert!(output.created);
    assert_eq!(output.summary.name, "generated");
    assert_eq!(output.summary.step_count, 1);
    let saved = fs::read_to_string(directory.path().join(&output.path)).unwrap();
    assert_eq!(saved, output.canonical_yaml.unwrap());
    multi::parse_document(&saved).unwrap();
}

#[test]
fn rejects_parent_traversal_and_absolute_paths() {
    let directory = tempdir().unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    for path in ["../escape.http.yml", "/tmp/escape.http.yml"] {
        let result = server.create_flow(Parameters(CreateFlowArguments {
            path: path.to_owned(),
            document: minimal_document(),
            overwrite: false,
        }));
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("unsafe path should be rejected"),
        };
        assert!(error.contains("relative path") || error.contains("must not contain"));
    }
}

#[test]
fn rejects_invalid_references_without_writing() {
    let directory = tempdir().unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    let mut document = serde_json::to_value(minimal_document()).unwrap();
    document["flow"]["steps"][0]["request"]["url"] =
        json!({"output": {"step": "later", "name": "id"}});
    let document = serde_json::from_value(document).unwrap();
    let result = server.create_flow(Parameters(CreateFlowArguments {
        path: "flows/invalid.http.yml".to_owned(),
        document,
        overwrite: false,
    }));
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("invalid flow should be rejected"),
    };

    assert!(error.contains("UnavailableOutput"));
    assert!(!directory.path().join("flows/invalid.http.yml").exists());
}

#[test]
fn embedded_schema_and_examples_are_available() {
    let directory = tempdir().unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    let schema = server
        .get_dsl_schema(Parameters(SchemaArguments {
            schema_version: Some(1),
            domains: None,
        }))
        .unwrap()
        .0;
    assert_eq!(schema.schema_version, 1);
    assert_eq!(
        schema.schema,
        serde_json::from_str::<serde_json::Value>(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap()
    );
    assert!(schema.schema.get("oneOf").is_none());
    assert_eq!(schema.schema["properties"]["schema_version"]["const"], 1);
    assert_eq!(
        schema.schema["$defs"]["for_each_step"]["properties"]["kind"]["const"],
        "for_each"
    );
    assert_eq!(
        schema.schema["$defs"]["repeat_until_step"]["properties"]["kind"]["const"],
        "repeat_until"
    );

    let examples = server.list_flow_examples().unwrap().0.examples;
    assert!(examples.len() >= 6);
    assert!(examples.iter().all(|example| example.document.is_object()));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escape() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().unwrap();
    let outside = tempdir().unwrap();
    symlink(outside.path(), directory.path().join("flows")).unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    let result = server.create_flow(Parameters(CreateFlowArguments {
        path: "flows/escape.http.yml".to_owned(),
        document: minimal_document(),
        overwrite: false,
    }));
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("symlink escape should be rejected"),
    };

    assert!(error.contains("symlinked path"));
    assert!(!outside.path().join("escape.http.yml").exists());
}

#[test]
fn concurrent_applies_of_one_preview_publish_exactly_once() {
    let directory = tempdir().unwrap();
    let file = directory.path().join("entry.flow.yml");
    let source =
        "schema_version: 2\nflow: {name: old, steps: [{id: s, kind: iteration_outcome}]} # keep\n";
    fs::write(&file, source).unwrap();
    let server = FlowMcpServer::new(directory.path(), None).unwrap();
    let info = server
        .read_flow(Parameters(ReadFlowArguments {
            path: "entry.flow.yml".into(),
            fragment: None,
            include_source: false,
        }))
        .unwrap()
        .0;
    let mut args = json!({"path":info.info.path,"source_path":info.source_path,
        "revision":info.revision, "source_revision":info.source_revision,
        "operations":[{"op":"replace","field":"flow.name","value":"new"}]});
    let preview = server
        .patch_flow(Parameters(serde_json::from_value(args.clone()).unwrap()))
        .unwrap()
        .0;
    args["apply"] = json!(true);
    args["preview_revision"] = json!(preview.preview_revision);

    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let apply = || {
            let request = Parameters(serde_json::from_value(args.clone()).unwrap());
            barrier.wait();
            server.patch_flow(request).map(|r| r.0.revision)
        };
        let first = scope.spawn(apply);
        let second = scope.spawn(apply);
        let results = [first.join().unwrap(), second.join().unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results
            .iter()
            .any(|r| r.as_ref().is_err_and(|e| e.contains("stale"))));
        assert!(results.contains(&Ok(preview.preview_revision.clone())));
    });
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        source.replace("old", "\"new\"")
    );
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}
