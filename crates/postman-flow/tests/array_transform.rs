use futures::StreamExt;
use postman_flow::{
    kernel::{self, FlowValue, FlowValueKind, RunOutcome},
    multi::{self, CompileOptions, CompiledFlow, DomainSet, MultiEvent, MultiSession},
};
use serde_json::{json, Value};

fn map(items: Value, value: Value) -> Value {
    json!({"map":{"items":items,"as":"item","index_as":"index","max_items":1000,"value":value}})
}
fn filter(items: Value, condition: Value) -> Value {
    json!({"filter":{"items":items,"as":"item","max_items":1000,"where":condition}})
}
fn document(expr: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"array transforms", "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[{"name":"result","value":expr}]}})
}
fn compile(doc: &Value) -> Result<CompiledFlow, multi::FlowProblem> {
    multi::parse_document(&doc.to_string())?.compile(&CompileOptions::default())
}
fn validator() -> jsonschema::Validator {
    jsonschema::validator_for(&multi::multi_flow_schema_json(DomainSet::ALL)).unwrap()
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
        let body = if request.url.ends_with("/cart") {
            json!({"items":[
                {"skuId":"SKU-001","quantity":2,"selected":true},
                {"skuId":"SKU-002","quantity":1,"selected":false},
                {"skuId":"SKU-001","quantity":2,"selected":true}
            ]})
        } else {
            json!({"id":"address-demo"})
        };
        self.0.lock().unwrap().push(request);
        Ok(postman_http::HttpResponse::new(
            200,
            vec![],
            body.to_string(),
        ))
    }
}
fn terminal(events: Vec<Result<MultiEvent, String>>) -> kernel::RunReport {
    for event in events.into_iter().rev() {
        if let MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) = event.unwrap() {
            return report;
        }
    }
    panic!("missing terminal report")
}
async fn report(doc: &Value, session: MultiSession) -> kernel::RunReport {
    let plan = compile(doc).unwrap();
    #[cfg(feature = "http")]
    let events = multi::execute_document(plan, Transport::default(), session).unwrap();
    #[cfg(not(feature = "http"))]
    let events = multi::execute_document(plan, session).unwrap();
    terminal(events.collect::<Vec<_>>().await)
}

#[tokio::test]
async fn transforms_round_trip_schema_and_preserve_native_values() {
    let schema = validator();
    for expected in [
        FlowValue::from(i128::MAX),
        FlowValue::from(
            "123.000000000000000001"
                .parse::<bigdecimal::BigDecimal>()
                .unwrap(),
        ),
        FlowValue::from(true),
        FlowValue::null(),
        FlowValue::from_json(json!({"a":[1,null]})),
    ] {
        let selected = filter(
            json!({"array":[{"typed":expected.to_typed_json()}]}),
            json!({"eq":[{"input":"item"},{"input":"item"}]}),
        );
        let doc = document(map(
            selected,
            json!({"object":{"value":{"input":"item"},"index":{"input":"index"}}}),
        ));
        assert!(schema.is_valid(&doc));
        let parsed = multi::parse_document(&doc.to_string()).unwrap();
        let yaml = multi::write_document_yaml(&parsed).unwrap();
        let wire: Value = yaml_serde::from_str(&yaml).unwrap();
        assert!(schema.is_valid(&wire));
        assert_eq!(
            multi::write_document_yaml(&multi::parse_document(&yaml).unwrap()).unwrap(),
            yaml
        );
        let result = report(&wire, MultiSession::default()).await;
        assert_eq!(result.outcome, RunOutcome::Succeeded);
        let FlowValueKind::Array(items) = result.outputs["result"].value() else {
            panic!("expected array")
        };
        let FlowValueKind::Object(fields) = items[0].value() else {
            panic!("expected object")
        };
        assert_eq!(fields["value"].to_typed_json(), expected.to_typed_json());
        assert_eq!(fields["index"].to_json(), 0);
    }
}

#[test]
fn schema_and_compiler_reject_invalid_structure_and_unexecuted_references() {
    let schema = validator();
    let base = map(json!({"literal":[]}), json!({"input":"item"}));
    let mut invalid = vec![json!({"map":null}), json!({"filter":[]})];
    for key in ["items", "as", "max_items", "value"] {
        let mut expr = base.clone();
        expr["map"].as_object_mut().unwrap().remove(key);
        invalid.push(expr);
    }
    for (key, value) in [
        ("max_items", json!(0)),
        ("max_items", json!(-1)),
        ("max_items", json!(1.5)),
        ("max_items", json!("100")),
        ("index_as", json!(null)),
        ("where", json!({})),
        ("as", json!(" ")),
    ] {
        let mut expr = base.clone();
        expr["map"][key] = value;
        invalid.push(expr);
    }
    for expr in invalid {
        let doc = document(expr);
        assert!(!schema.is_valid(&doc), "{doc}");
        assert!(compile(&doc).is_err(), "{doc}");
    }
    for bad in [
        json!({"input":"absent"}),
        json!({"step":"later","output":"failure_count"}),
    ] {
        for expr in [
            map(json!({"literal":[]}), bad.clone()),
            filter(
                json!({"literal":[]}),
                json!({"and":[{"eq":[{"literal":0},{"literal":1}]},{"eq":[bad.clone(),{"literal":true}]}]}),
            ),
            map(
                json!({"literal":[]}),
                json!({"get":{"value":{"literal":{}},"path":[],"default":bad}}),
            ),
        ] {
            let mut doc = document(json!({"literal":true}));
            doc["flow"]["steps"] = json!([
                {"id":"check","kind":"iteration_outcome","when":{"eq":[expr,{"literal":[]}]}},
                {"id":"later","kind":"iteration_outcome"}
            ]);
            let diagnostics = compile(&doc).err().unwrap().diagnostics();
            assert!(diagnostics
                .iter()
                .any(|d| d.location.step_id.as_deref() == Some("check")
                    && matches!(d.code.as_str(), "UnknownInput" | "UnavailableOutput")));
        }
    }
    let expr = map(
        json!({"literal":[]}),
        json!({"get":{"value":{"literal":[]},"path":["INDEX"]}}),
    );
    let source = document(expr)
        .to_string()
        .replace("\"INDEX\"", "0.99999999999999999");
    let error = multi::parse_document(&source).err().unwrap();
    assert_eq!(error.diagnostics()[0].code, "InvalidGetPath");
    assert!(error.diagnostics()[0]
        .location
        .field
        .contains("map.value.get.path[0]"));
}

#[tokio::test]
async fn output_and_nested_errors_keep_sensitivity_and_element_locations() {
    let mut doc = document(map(json!({"input":"rows"}), json!({"literal":null})));
    doc["flow"]["inputs"] =
        json!([{"name":"rows","sensitive":true,"default":["SYNTHETIC_SECRET_291"]}]);
    let result = report(&doc, MultiSession::default()).await;
    assert_eq!(result.outputs["result"].to_json(), json!([null]));
    assert!(result.outputs["result"].is_sensitive());
    assert!(!format!("{result:?}").contains("SYNTHETIC_SECRET_291"));
    let inner = map(
        json!({"input":"item"}),
        json!({"get":{"value":{"input":"item"},"path":["quantity"]}}),
    );
    doc = document(map(json!({"literal":[[{"quantity":1}],[{}]]}), inner));
    let result = report(&doc, MultiSession::default()).await;
    assert_eq!(result.outcome, RunOutcome::Failed);
    assert!(result.failures[0]
        .message
        .contains("map.value[1]: map.value[0]: get.path[0]"));
}

// jsonschema 0.33 evaluates numeric constraints through f64. For precision
// boundaries, evaluate the emitted integer/minimum/maximum contract in decimal
// arithmetic as well, without first rounding the original JSON number.
fn exact_limit_schema_accepts(schema: &Value, spelling: &str) -> bool {
    assert_eq!(schema["type"], "integer");
    let Ok(value) = spelling.parse::<bigdecimal::BigDecimal>() else {
        return false;
    };
    let min: bigdecimal::BigDecimal = schema["minimum"].to_string().parse().unwrap();
    let max: bigdecimal::BigDecimal = schema["maximum"].to_string().parse().unwrap();
    value.is_integer() && value >= min && value <= max
}

#[test]
fn numeric_input_limits_match_public_deserialization_and_schema_without_rounding() {
    let schema = multi::multi_flow_schema_json(DomainSet::ALL);
    let validator = validator();
    let maximum = usize::MAX.to_string();
    let maximum_float = format!("{maximum}.0");
    let overflow = (usize::MAX as u128 + 1).to_string();
    let overflow_float = format!("{overflow}.0");
    let mut cases = vec![
        ("1", true),
        ("1.0", true),
        ("100.0", true),
        ("1e2", true),
        ("10e-1", true),
        (&maximum, true),
        (&maximum_float, true),
        ("0", false),
        ("0.0", false),
        ("-0.0", false),
        ("-1", false),
        ("-1.0", false),
        ("1.5", false),
        ("1.0000001", false),
        ("0.99999999999999999", false),
        ("1.00000000000000001", false),
        ("-1e-400", false),
        (&overflow, false),
        (&overflow_float, false),
        ("18446744073709551614.9", false),
        ("\"1\"", false),
        ("true", false),
        ("false", false),
        ("null", false),
        ("[]", false),
        ("{}", false),
        ("{\"limit\":1}", false),
    ];
    if usize::BITS == 64 {
        // These exact integers are valid even though f64 cannot represent them.
        cases.extend([("9007199254740993", true), ("9007199254740993.0", true)]);
    }
    for mut expr in [
        map(json!({"literal":[]}), json!({"input":"item"})),
        filter(json!({"literal":[]}), json!({"and":[]})),
    ] {
        let kind = if expr.get("map").is_some() {
            "map"
        } else {
            "filter"
        };
        let limit_schema = schema["$defs"]["expr"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|branch| branch.pointer(&format!("/properties/{kind}/properties/max_items")))
            .unwrap();
        expr[kind]["max_items"] = json!("LIMIT");
        let template = document(expr).to_string();
        for &(number, accepted) in &cases {
            let source = template.replace("\"LIMIT\"", number);
            assert_eq!(
                exact_limit_schema_accepts(limit_schema, number),
                accepted,
                "schema {kind}: {number}"
            );
            let raw_wire: Value = serde_json::from_str(&source).unwrap();
            let limit = &raw_wire["flow"]["outputs"][0]["value"][kind]["max_items"];
            // Also exercise the complete schema on raw input whenever the test
            // validator's JSON representation retained the original value.
            if !limit.is_number()
                || number.parse::<bigdecimal::BigDecimal>().unwrap()
                    == limit.to_string().parse::<bigdecimal::BigDecimal>().unwrap()
            {
                assert_eq!(
                    validator.is_valid(&raw_wire),
                    accepted,
                    "raw schema: {number}"
                );
            }
            let parsed = multi::parse_document(&source);
            let direct = serde_json::from_str::<multi::MultiDocument>(&source);
            assert_eq!(parsed.is_ok(), accepted, "parse_document {kind}: {number}");
            assert_eq!(
                direct.is_ok(),
                accepted,
                "Deserialize {kind}: {number}: {:?}",
                direct.as_ref().err().map(|e| e.to_string())
            );
            if accepted {
                let parsed = parsed.unwrap();
                let direct = direct.unwrap();
                let wire = serde_json::to_value(&direct).unwrap();
                let expected: bigdecimal::BigDecimal = number.parse().unwrap();
                let actual: bigdecimal::BigDecimal = wire["flow"]["outputs"][0]["value"][kind]
                    ["max_items"]
                    .to_string()
                    .parse()
                    .unwrap();
                assert_eq!(actual, expected, "limit changed: {number}");
                assert!(validator.is_valid(&wire), "canonical schema: {number}");
                assert_eq!(
                    multi::write_document_yaml(&parsed).unwrap(),
                    multi::write_document_yaml(&multi::Document::V2(direct)).unwrap()
                );
                parsed.compile(&CompileOptions::default()).unwrap();
            }
        }
        // Retain the non-JSON Serde and materialized-Value entry points, too.
        let source = template.replace("\"LIMIT\"", "100.0");
        let value: Value = serde_json::from_str(&source).unwrap();
        assert!(serde_json::from_value::<multi::MultiDocument>(value).is_ok());
        assert!(serde_json::from_slice::<multi::MultiDocument>(source.as_bytes()).is_ok());
        assert!(serde_json::from_reader::<_, multi::MultiDocument>(source.as_bytes()).is_ok());
        let integer_source = template.replace("\"LIMIT\"", "100");
        assert!(yaml_serde::from_str::<multi::MultiDocument>(&integer_source).is_ok());
        // Generic YAML Serde has no raw-number protocol. Keep its strict integer
        // requirement rather than accepting values already rounded through f64;
        // parse_document is the lossless YAML text entry point.
        for number in ["100.0", "1.00000000000000001"] {
            assert!(yaml_serde::from_str::<multi::MultiDocument>(
                &template.replace("\"LIMIT\"", number)
            )
            .is_err());
        }
    }
}

#[test]
fn yaml_aliases_preserve_exact_transform_limit_spellings() {
    for (number, accepted) in [
        ("1.0", true),
        ("1e2", true),
        ("1.00000000000000001", false),
        ("-1e-400", false),
    ] {
        for (kind, body) in [
            ("map", "value: {input: item}"),
            ("filter", "where: {and: []}"),
        ] {
            let source = format!("schema_version: 2\nflow:\n  name: limits\n  inputs: [{{name: unused, default: &limit {number}}}]\n  steps: [{{id: state, kind: iteration_outcome}}]\n  outputs:\n    - name: result\n      value:\n        {kind}:\n          items: {{literal: []}}\n          as: item\n          max_items: *limit\n          {body}\n");
            assert_eq!(
                multi::parse_document(&source).is_ok(),
                accepted,
                "{kind}: {number}"
            );
        }
    }
}

#[cfg(feature = "http")]
#[tokio::test]
async fn shopping_cart_example_sends_one_order_and_failures_send_none() {
    let doc: Value = yaml_serde::from_str(include_str!(
        "../examples/multi_domain/json_transform.flow.yaml"
    ))
    .unwrap();
    assert!(validator().is_valid(&doc));
    let transport = Transport::default();
    let result = terminal(
        multi::execute_document(
            compile(&doc).unwrap(),
            transport.clone(),
            MultiSession::default(),
        )
        .unwrap()
        .collect::<Vec<_>>()
        .await,
    );
    assert_eq!(
        result.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        result.failures
    );
    assert_eq!(
        result.outputs["original_defaults"].to_json(),
        doc["flow"]["inputs"][0]["default"]
    );
    {
        let requests = transport.0.lock().unwrap();
        assert_eq!(requests.len(), 3); // two source reads and exactly one order
        let body: Value = serde_json::from_str(requests[2].body.as_text().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"addressId":"address-demo","remark":"示例订单","items":[{"skuId":"SKU-001","quantity":2},{"skuId":"SKU-001","quantity":2}]})
        );
    }
    for predicate in [true, false] {
        let mut bad = doc.clone();
        let mapping = &mut bad["apis"]["place_order"]["request"]["body"]["value"]["merge"][1]
            ["object"]["items"]["map"];
        if predicate {
            mapping["items"]["filter"]["where"]["eq"][0]["get"]["path"] = json!(["missing"]);
        } else {
            mapping["value"]["object"]["quantity"]["get"]["path"] = json!(["missing"]);
        }
        let transport = Transport::default();
        let result = terminal(
            multi::execute_document(
                compile(&bad).unwrap(),
                transport.clone(),
                MultiSession::default(),
            )
            .unwrap()
            .collect::<Vec<_>>()
            .await,
        );
        assert_eq!(result.outcome, RunOutcome::Failed);
        assert_eq!(result.failures[0].failed_step, "order");
        assert!(result.failures[0].message.contains(if predicate {
            "filter.where[0]"
        } else {
            "map.value[0]"
        }));
        assert_eq!(transport.0.lock().unwrap().len(), 2);
    }
    let mut invalid = doc.clone();
    invalid["apis"]["place_order"]["request"]["body"]["value"] =
        map(json!({"literal":[]}), json!({"input":"order_defaults"}));
    assert!(compile(&invalid).is_err()); // globals are not visible inside an API
}

#[cfg(feature = "http")]
#[tokio::test]
async fn item_limits_and_nested_shared_budgets_fail_before_http() {
    let rows = json!({"literal":vec![1;400]});
    let mut over_limit = filter(rows.clone(), json!({"eq":[{"literal":0},{"literal":1}]}));
    over_limit["filter"]["max_items"] = json!(399);
    for (expr, message) in [
        (over_limit, "max_items"),
        (
            map(rows.clone(), map(rows, json!({"input":"item"}))),
            "operation budget",
        ),
    ] {
        let mut doc = document(json!({"literal":true}));
        doc["flow"]["steps"] = json!([{"id":"send","kind":"http","method":"POST","url":"http://fixture.test/orders","body":{"kind":"json","value":expr}}]);
        let transport = Transport::default();
        let result = terminal(
            multi::execute_document(
                compile(&doc).unwrap(),
                transport.clone(),
                MultiSession::default(),
            )
            .unwrap()
            .collect::<Vec<_>>()
            .await,
        );
        assert_eq!(result.outcome, RunOutcome::Failed);
        assert!(
            result.failures[0].message.contains(message),
            "{:?}",
            result.failures
        );
        assert!(transport.0.lock().unwrap().is_empty());
    }
}

#[cfg(feature = "http")]
#[test]
fn v1_does_not_accept_array_transforms() {
    let schema: Value = serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for expr in [
        map(json!({"literal":[]}), json!({"input":"item"})),
        filter(json!({"literal":[]}), json!({"and":[]})),
    ] {
        let doc = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{"id":"send","request":{"kind":"http","method":"GET","url":{"literal":"http://fixture.test"}}}],"outputs":[{"name":"result","value":expr}]}});
        assert!(!validator.is_valid(&doc));
        assert!(multi::parse_document(&doc.to_string()).is_err());
    }
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn transformed_sql_values_preserve_types_and_errors_prevent_acquisition() {
    use postman_flow::sql;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transform.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE entries (n INTEGER, flag INTEGER, note TEXT, amount TEXT)")
        .unwrap();
    let profile = sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["entries"]));
    let runtime = sql::SqlRuntime::new([("db".into(), profile.clone())].into());
    let mut doc = document(json!({"literal":true}));
    doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["entries"]}}});
    doc["flow"]["inputs"] = json!([{"name":"rows"}]);
    let transformed = map(
        filter(json!({"input":"rows"}), json!({"and":[]})),
        json!({"input":"item"}),
    );
    let params: serde_json::Map<_, _> = ["n", "flag", "note", "amount"]
        .into_iter()
        .map(|name| {
            (
                name.into(),
                json!({"get":{"value":transformed,"path":[0,name]}}),
            )
        })
        .collect();
    doc["flow"]["steps"] = json!([{"id":"insert","kind":"sql","datasource":"db","dialect":"sqlite","mode":"write","sql":"INSERT INTO entries (n,flag,note,amount) VALUES (:n,:flag,:note,:amount)","params":params}]);
    let amount: bigdecimal::BigDecimal = "123.00000000000000001".parse().unwrap();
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
        inputs: [(
            "rows".into(),
            FlowValue::new(FlowValueKind::Array(vec![row.clone()])),
        )]
        .into(),
        ..Default::default()
    };
    assert_eq!(report(&doc, session).await.outcome, RunOutcome::Succeeded);
    let saved = db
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
    for rows in [json!(null), json!([{}])] {
        let session = MultiSession {
            sql: Some(runtime.clone()),
            inputs: [("rows".into(), FlowValue::from_json(rows))].into(),
            ..Default::default()
        };
        let result = report(&doc, session).await;
        assert_eq!(result.outcome, RunOutcome::Failed);
        assert_eq!(result.failures[0].failed_step, "insert");
        assert_eq!(profile.pool_snapshot().acquired, acquired);
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    // A failing object transform in a SQL parameter must not reach the database.
    let mut object_doc = doc.clone();
    let mut object_map = map(
        json!({"literal":{"a":{"n":1},"b":{"n":2}}}),
        json!({"input":"item"}),
    );
    object_map["map"]["max_items"] = json!(1);
    object_doc["flow"]["steps"][0]["params"]["n"] =
        json!({"get":{"value":object_map,"path":[0,"value","n"]}});
    let session = MultiSession {
        sql: Some(runtime.clone()),
        inputs: [(
            "rows".into(),
            FlowValue::new(FlowValueKind::Array(vec![row.clone()])),
        )]
        .into(),
        ..Default::default()
    };
    let result = report(&object_doc, session).await;
    assert_eq!(result.outcome, RunOutcome::Failed);
    assert_eq!(result.failures[0].failed_step, "insert");
    assert!(
        result.failures[0]
            .message
            .contains("input length 2 exceeds max_items 1"),
        "{:?}",
        result.failures
    );
    assert_eq!(profile.pool_snapshot().acquired, acquired);
    assert_eq!(
        db.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn object_example_maps_keys_and_selects_a_group_by_key() {
    let doc: Value = yaml_serde::from_str(include_str!(
        "../examples/multi_domain/object_transform.flow.yaml"
    ))
    .unwrap();
    assert!(validator().is_valid(&doc));
    let result = report(&doc, MultiSession::default()).await;
    assert_eq!(
        result.outcome,
        RunOutcome::Succeeded,
        "{:?}",
        result.failures
    );
    assert_eq!(
        result.outputs["keys"].to_json(),
        json!(["sel-101", "sel-202"])
    );
    assert_eq!(result.outputs["selected"].to_json(), json!(["r3"]));
    assert!(result.outputs["private"].is_sensitive());

    let mut missing = doc.clone();
    missing["flow"]["inputs"][1]["default"] = json!("sel-404");
    let result = report(&missing, MultiSession::default()).await;
    assert_eq!(result.outcome, RunOutcome::Succeeded);
    assert_eq!(result.outputs["selected"].to_json(), json!([]));

    let mut scalar = doc.clone();
    scalar["flow"]["outputs"][0]["value"]["map"]["items"] = json!({"literal": 3});
    let result = report(&scalar, MultiSession::default()).await;
    assert_eq!(result.outcome, RunOutcome::Failed);
    assert!(result.failures[0]
        .message
        .contains("map.items: expected Array or Object, got Int"));
}

#[cfg(feature = "http")]
#[tokio::test]
async fn object_body_errors_and_limits_send_no_http_request() {
    let entries = json!({"map":{"items":{"literal":{"a":{"n":1},"secret-object-key":{}}},"as":"item","max_items":10,
        "value":{"get":{"value":{"get":{"value":{"input":"item"},"path":["value"]}},"path":["n"]}}}});
    let mut over = map(json!({"literal":{"a":1,"b":2}}), json!({"input":"item"}));
    over["map"]["max_items"] = json!(1);
    for (expr, message) in [
        (entries, "map.value[1]"),
        (over, "input length 2 exceeds max_items 1"),
    ] {
        let mut doc = document(json!({"literal":true}));
        doc["flow"]["steps"] = json!([{"id":"send","kind":"http","method":"POST","url":"http://fixture.test/orders","body":{"kind":"json","value":expr}}]);
        let transport = Transport::default();
        let result = terminal(
            multi::execute_document(
                compile(&doc).unwrap(),
                transport.clone(),
                MultiSession::default(),
            )
            .unwrap()
            .collect::<Vec<_>>()
            .await,
        );
        assert_eq!(result.outcome, RunOutcome::Failed);
        assert!(
            result.failures[0].message.contains(message),
            "{:?}",
            result.failures
        );
        assert!(!result.failures[0].message.contains("secret-object-key"));
        assert!(transport.0.lock().unwrap().is_empty());
    }
}
