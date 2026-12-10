use futures::StreamExt;
use postman_flow::{
    kernel::{self, FlowValue, FlowValueKind, RunOutcome},
    multi::{self, CompileOptions, CompiledFlow, DomainSet, MultiEvent, MultiSession},
};
use serde_json::{json, Value};

fn document(expr: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"get fields",
        "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[{"name":"result","value":expr}]
    }})
}
fn get(value: Value, path: Value) -> Value {
    json!({"get":{"value":value,"path":path}})
}
fn compile(doc: &Value) -> Result<CompiledFlow, multi::FlowProblem> {
    multi::parse_document(&doc.to_string())?.compile(&CompileOptions::default())
}
fn validator() -> jsonschema::Validator {
    jsonschema::validator_for(&multi::multi_flow_schema_json(DomainSet::ALL)).unwrap()
}

fn numeric_path_sources(number: &str) -> [String; 2] {
    let json = document(get(
        json!({"literal":["first", "second"]}),
        json!(["INDEX"]),
    ))
    .to_string()
    .replace("\"INDEX\"", number);
    let yaml = format!(
        "schema_version: 2\nflow:\n  name: exact index\n  steps: [{{id: state, kind: iteration_outcome}}]\n  outputs:\n    - name: result\n      value: {{get: {{value: {{literal: [first, second]}}, path: [{number}]}}}}\n"
    );
    [json, yaml]
}

#[test]
fn numeric_paths_reject_fractional_and_negative_source_values_before_rounding() {
    for number in [
        "0.99999999999999999",
        "1.00000000000000001",
        "-1e-400",
        "1e-400",
        "18446744073709551615.1",
        "18446744073709551616.0",
    ] {
        for source in numeric_path_sources(number) {
            let problem = multi::parse_document(&source)
                .err()
                .unwrap_or_else(|| panic!("accepted index {number}"));
            let diagnostics = problem.diagnostics();
            assert_eq!(diagnostics[0].code, "InvalidGetPath", "{problem}");
            assert_eq!(
                diagnostics[0].location.field, "flow.outputs[0].value.get.path[0]",
                "{problem}"
            );
            assert!(!problem.to_string().contains(number));
        }
    }
}

#[test]
fn numeric_paths_canonicalize_exact_integral_source_values() {
    for (number, expected) in [
        ("0.0", 0),
        ("-0.0", 0),
        ("1e0", 1),
        ("10e-1", 1),
        ("9007199254740993.0", 9_007_199_254_740_993),
        ("18446744073709551615.0", u64::MAX),
        ("184467440737095516150e-1", u64::MAX),
    ] {
        for source in numeric_path_sources(number) {
            let doc = multi::parse_document(&source)
                .unwrap_or_else(|e| panic!("rejected index {number}: {e}"));
            let yaml = multi::write_document_yaml(&doc).unwrap();
            let value: Value = yaml_serde::from_str(&yaml).unwrap();
            assert_eq!(
                value["flow"]["outputs"][0]["value"]["get"]["path"][0],
                expected
            );
            multi::parse_document(&yaml).unwrap();
        }
    }
}

#[test]
fn numeric_paths_check_aliases_and_nested_expressions_without_retyping_literal_data() {
    let source = "schema_version: 2\nflow:\n  name: aliased index\n  inputs: [{name: n, default: &n -1e-400}]\n  steps: [{id: state, kind: iteration_outcome}]\n  outputs:\n    - name: result\n      value: {get: {value: {literal: [first]}, path: [*n]}}\n";
    let error = multi::parse_document(source).err().unwrap();
    assert_eq!(error.diagnostics()[0].code, "InvalidGetPath");
    assert_eq!(
        error.diagnostics()[0].location.field,
        "flow.outputs[0].value.get.path[0]"
    );

    let bad = get(json!({"literal":[true]}), json!(["INDEX"]));
    for expr in [
        json!({"get":{"value":bad,"path":[]}}),
        json!({"get":{"value":{"literal":true},"path":[],"default":bad}}),
        json!({"object":{"literal":bad}}),
        json!({"object":{"get":bad}}),
        json!({"array":[bad]}),
        json!({"concat":[bad]}),
    ] {
        let source = document(expr)
            .to_string()
            .replace("\"INDEX\"", "0.99999999999999999");
        let error = multi::parse_document(&source).err().unwrap();
        assert_eq!(error.diagnostics()[0].code, "InvalidGetPath", "{error}");
        assert!(error.diagnostics()[0]
            .location
            .field
            .ends_with("get.path[0]"));
    }

    // A get-shaped input default or literal is user data, not an expression.
    let data = json!({"get":{"value":{"literal":[]},"path":["INDEX"]}});
    let mut source = document(json!({"object":{
        "data":{"literal":data},
        "selected":{"get":{"value":{"literal":{"0.99999999999999999":true}},"path":["0.99999999999999999"]}},
        "numeric":{"get":{"value":{"literal":[true]},"path":[0.0]}}
    }}));
    source["flow"]["inputs"] = json!([{"name":"data","default":data}]);
    let source = source
        .to_string()
        .replace("\"INDEX\"", "0.99999999999999999");
    let doc = multi::parse_document(&source).unwrap();
    let canonical: Value =
        yaml_serde::from_str(&multi::write_document_yaml(&doc).unwrap()).unwrap();
    doc.compile(&CompileOptions::default()).unwrap();
    let original: Value = yaml_serde::from_str(&source).unwrap();
    assert_eq!(
        multi::input_value(canonical["flow"]["inputs"][0]["default"].clone()).unwrap(),
        multi::input_value(original["flow"]["inputs"][0]["default"].clone()).unwrap()
    );
    let expressions = &canonical["flow"]["outputs"][0]["value"]["object"];
    assert_eq!(
        expressions["data"],
        original["flow"]["outputs"][0]["value"]["object"]["data"]
    );
    assert_eq!(
        expressions["selected"]["get"]["path"],
        json!(["0.99999999999999999"])
    );
}

#[cfg(feature = "http")]
#[derive(Clone, Default)]
struct Transport(std::sync::Arc<std::sync::Mutex<Vec<postman_http::request::Request>>>);
#[cfg(feature = "http")]
impl postman_http::HttpTransport for Transport {
    async fn execute(
        &self,
        request: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        self.0.lock().unwrap().push(request);
        Ok(postman_http::HttpResponse::new(
            200,
            vec![],
            json!({"items":[{"skuId":42,"quantity":2}],"remark":null}).to_string(),
        ))
    }
}

async fn report(doc: &Value, session: MultiSession) -> kernel::RunReport {
    let plan = compile(doc).unwrap();
    #[cfg(feature = "http")]
    let events = multi::execute_document(plan, Transport::default(), session).unwrap();
    #[cfg(not(feature = "http"))]
    let events = multi::execute_document(plan, session).unwrap();
    terminal(events.collect::<Vec<_>>().await)
}
fn terminal(events: Vec<Result<MultiEvent, String>>) -> kernel::RunReport {
    for event in events.into_iter().rev() {
        if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = event.unwrap() {
            return report;
        }
    }
    panic!("missing terminal report")
}

#[tokio::test]
async fn yaml_json_schema_and_canonical_round_trips_preserve_get_paths_and_native_values() {
    let schema = validator();
    for value in [
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "12.340000000000000000001"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::from(false),
        FlowValue::null(),
        FlowValue::from_json(json!([1, {"x":true}])),
    ] {
        let expr = json!({"get": {
            "value":{"object":{"a.b/c":{"array":[{"typed":value.to_typed_json()}]}}},
            "path":["a.b/c",0],"default":{"calc":"1 / 0"}
        }});
        let source = document(expr);
        assert!(schema.is_valid(&source));
        let doc = multi::parse_document(&source.to_string()).unwrap();
        let yaml = multi::write_document_yaml(&doc).unwrap();
        let canonical: Value = yaml_serde::from_str(&yaml).unwrap();
        assert!(schema.is_valid(&canonical));
        assert_eq!(
            canonical["flow"]["outputs"][0]["value"]["get"]["path"],
            json!(["a.b/c", 0])
        );
        let reparsed = multi::parse_document(&yaml).unwrap();
        assert_eq!(multi::write_document_yaml(&reparsed).unwrap(), yaml);
        let actual = report(&canonical, MultiSession::default()).await;
        assert_eq!(actual.outcome, RunOutcome::Succeeded);
        assert_eq!(
            actual.outputs["result"].to_typed_json(),
            value.to_typed_json()
        );
    }
    let yaml = "schema_version: 2\nflow:\n  name: numeric string key\n  steps: [{id: state, kind: iteration_outcome}]\n  outputs:\n    - name: result\n      value: {get: {value: {literal: {'0': true}}, path: ['0']}}\n";
    let doc: Value = yaml_serde::from_str(yaml).unwrap();
    assert_eq!(
        report(&doc, MultiSession::default()).await.outputs["result"].value(),
        &FlowValueKind::Bool(true)
    );
}

#[test]
fn malformed_paths_have_safe_precise_diagnostics_and_fail_schema_validation() {
    let schema = validator();
    for (path, tail) in [
        (json!("sensitive-canary"), "get.path"),
        (json!(null), "get.path"),
        (json!(["items", -1]), "get.path[1]"),
        (json!([false]), "get.path[0]"),
        (json!([1.5]), "get.path[0]"),
        (json!([1e20]), "get.path[0]"),
        (json!([null]), "get.path[0]"),
        (json!([{"input":"sensitive-canary"}]), "get.path[0]"),
        (json!([[]]), "get.path[0]"),
    ] {
        for expr in [
            get(json!({"literal":{}}), path.clone()),
            json!({"object":{"nested":{"get":{"value":{"literal":{}},"path":path}}}}),
        ] {
            let source = document(expr);
            assert!(!schema.is_valid(&source));
            let problem = multi::parse_document(&source.to_string()).err().unwrap();
            let diagnostics = problem.diagnostics();
            let d = &diagnostics[0];
            assert_eq!(d.code, "InvalidGetPath", "{problem}");
            assert!(
                d.location.field.starts_with("flow.outputs[0].value."),
                "{problem}"
            );
            assert!(d.location.field.ends_with(tail), "{problem}");
            assert!(!problem.to_string().contains("sensitive-canary"));
        }
    }
    for body in [
        json!({"value":{"literal":{} }}),
        json!({"path":[]}),
        json!({"value":{"literal":{}},"path":[],"extra":"sensitive-canary"}),
        json!({"value":{"literal":{}},"path":[],"default":null}),
        json!({"value":{"literal":{}},"path":[],"default":{"unknown":"sensitive-canary"}}),
    ] {
        let source = document(json!({"get":body}));
        assert!(!schema.is_valid(&source));
        let error = multi::parse_document(&source.to_string()).err().unwrap();
        assert!(!error.to_string().contains("sensitive-canary"));
    }
}

#[test]
fn unused_defaults_and_empty_loop_bodies_are_compiled_in_their_scope() {
    for (default, code) in [
        (json!({"input":"undeclared"}), "UnknownInput"),
        (
            json!({"step":"later","output":"failure_count"}),
            "UnavailableOutput",
        ),
        (json!({"coalesce":[]}), "InvalidExpression"),
    ] {
        let condition = json!({"eq":[{"get":{"value":{"literal":true},"path":[],"default":default}},{"literal":true}]});
        let read = json!({"id":"read","kind":"iteration_outcome","when":condition});
        for steps in [
            json!([read]),
            json!([{"id":"each","kind":"for_each","as":"item","items":{"literal":[]},"max_iterations":1,"steps":[read]}]),
        ] {
            let mut source = document(json!({"literal":true}));
            source["flow"]["steps"] = steps;
            source["flow"]["steps"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"later","kind":"iteration_outcome"}));
            let error = compile(&source).err().unwrap();
            assert!(
                error
                    .diagnostics()
                    .iter()
                    .any(|d| d.code == code && d.location.step_id.as_deref() == Some("read")),
                "{error}"
            );
        }
    }
}

#[tokio::test]
async fn get_coalesce_and_null_remain_first_available() {
    let expr = json!({"coalesce":[{"get":{"value":{"literal":{"x":null}},"path":["x"],"default":{"literal":123}}},{"literal":456}]});
    let result = report(&document(expr), MultiSession::default()).await;
    assert_eq!(result.outputs["result"].value(), &FlowValueKind::Null);
    let mut expr = get(json!({"literal":[]}), json!([u64::MAX]));
    expr["get"]["default"] = json!({"literal":false});
    assert!(validator().is_valid(&document(expr.clone())));
    assert_eq!(
        report(&document(expr), MultiSession::default())
            .await
            .outputs["result"]
            .value(),
        &FlowValueKind::Bool(false)
    );
}

#[tokio::test]
async fn schema_integer_indices_accept_integral_json_numbers_without_coercing_string_keys() {
    let schema = validator();
    for ix in [json!(0.0), json!(1e0)] {
        let source = document(get(json!({"literal":[true,true]}), json!([ix])));
        assert!(schema.is_valid(&source));
        let actual = report(&source, MultiSession::default()).await;
        assert_eq!(actual.outcome, RunOutcome::Succeeded);
        assert_eq!(actual.outputs["result"].value(), &FlowValueKind::Bool(true));
    }
}

#[cfg(feature = "http")]
#[tokio::test]
async fn get_from_http_output_and_api_bindings_encodes_the_expected_request() {
    let source = include_str!("../examples/multi_domain/json_get.flow.yaml");
    let document: Value = yaml_serde::from_str(source).unwrap();
    assert!(validator().is_valid(&document));
    let transport = Transport::default();
    let events = multi::execute_document(
        compile(&document).unwrap(),
        transport.clone(),
        MultiSession::default(),
    )
    .unwrap()
    .collect::<Vec<_>>()
    .await;
    let report = terminal(events);
    assert_eq!(
        report.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        report.failures
    );
    assert_eq!(report.outputs["sku_id"].value(), &FlowValueKind::Int(42));
    let requests = transport.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body: Value = serde_json::from_str(requests[1].body.as_text().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"skuId":42,"quantity":2,"addressId":7,"remark":null,"note":""})
    );
}

#[cfg(feature = "http")]
#[tokio::test]
async fn failed_get_body_never_sends_a_request_and_api_scope_is_checked() {
    for expr in [
        get(json!({"literal":{}}), json!(["missing"])),
        json!({"get":{"value":{"literal":null},"path":["id"],"default":{"literal":{}}}}),
        json!({"get":{"value":{"literal":{}},"path":["missing"],"default":{"calc":"1 / 0"}}}),
    ] {
        let mut source = document(json!({"literal":null}));
        source["flow"]["steps"] = json!([{"id":"send","kind":"http","method":"POST","url":"http://fixture.test/","body":{"kind":"json","value":expr}}]);
        let transport = Transport::default();
        let events = multi::execute_document(
            compile(&source).unwrap(),
            transport.clone(),
            MultiSession::default(),
        )
        .unwrap()
        .collect::<Vec<_>>()
        .await;
        let report = terminal(events);
        assert_eq!(report.outcome, RunOutcome::Failed);
        assert!(
            report.failures[0].message.contains("reads.body: get."),
            "{:?}",
            report.failures
        );
        assert_eq!(report.failures[0].failed_step, "send");
        assert!(transport.0.lock().unwrap().is_empty());
    }
    let mut source: Value =
        yaml_serde::from_str(include_str!("../examples/multi_domain/json_get.flow.yaml")).unwrap();
    source["apis"]["place_order"]["request"]["body"]["value"] =
        json!({"get":{"value":{"input":"cart"},"path":[],"default":{"input":"order_defaults"}}});
    // A caller input is not visible inside an API unless declared as a parameter.
    assert!(compile(&source).is_err());
}

#[cfg(feature = "http")]
#[test]
fn v1_keeps_its_existing_expression_language() {
    let source = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{"id":"send","request":{"kind":"http","method":"GET","url":{"literal":"http://fixture.test/"}}}],"outputs":[{"name":"value","value":{"get":{"value":{"literal":{}},"path":[]}}}]}});
    let schema: Value = serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap();
    assert!(!jsonschema::validator_for(&schema)
        .unwrap()
        .is_valid(&source));
    assert!(multi::parse_document(&source.to_string()).is_err());
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn sql_get_parameters_preserve_binding_types_and_fail_before_acquiring_a_connection() {
    use postman_flow::sql;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("get.sqlite");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE entries (n INTEGER, flag INTEGER, note TEXT, amount TEXT)")
        .unwrap();
    let policy = sql::WritePolicy::insert_only(["entries"]);
    let profile = sql::DatasourceProfile::sqlite(&path, policy);
    let runtime = sql::SqlRuntime::new([("db".into(), profile.clone())].into());
    let mut doc = document(json!({"literal":true}));
    doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["entries"]}}});
    doc["flow"]["steps"] = json!([{"id":"insert","kind":"sql","datasource":"db","dialect":"sqlite","mode":"write","sql":"INSERT INTO entries (n,flag,note,amount) VALUES (:n,:flag,:note,:amount)","params":{
        "n":get(json!({"input":"row"}), json!(["n"])),
        "flag":get(json!({"input":"row"}), json!(["flag"])),
        "note":get(json!({"input":"row"}), json!(["note"])),
        "amount":get(json!({"input":"row"}), json!(["amount"]))
    }}]);
    doc["flow"]["inputs"] = json!([{"name":"row"}]);
    let amount: bigdecimal::BigDecimal = "123.0000000000000000001".parse().unwrap();
    let row = FlowValue::new(FlowValueKind::Object(
        [
            ("n".into(), FlowValue::from(i64::MAX)),
            ("flag".into(), FlowValue::from(true)),
            ("note".into(), FlowValue::null()),
            ("amount".into(), FlowValue::from(amount.clone())),
        ]
        .into(),
    ));
    let session = MultiSession {
        sql: Some(runtime.clone()),
        inputs: [("row".into(), row)].into(),
        ..Default::default()
    };
    assert_eq!(report(&doc, session).await.outcome, RunOutcome::Succeeded);
    let saved = connection
        .query_row("SELECT n,flag,note,amount FROM entries", [], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .unwrap();
    assert_eq!(saved, (i64::MAX, true, None, amount.to_string()));
    let acquired = profile.pool_snapshot().acquired;
    let session = MultiSession {
        sql: Some(runtime),
        inputs: [("row".into(), FlowValue::from_json(json!({})))].into(),
        ..Default::default()
    };
    let failed = report(&doc, session).await;
    assert_eq!(failed.outcome, RunOutcome::Failed);
    assert_eq!(failed.failures[0].failed_step, "insert");
    assert!(failed.failures[0].message.contains("get.path[0]"));
    assert_eq!(profile.pool_snapshot().acquired, acquired);
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
