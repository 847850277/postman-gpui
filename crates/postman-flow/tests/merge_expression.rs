use futures::StreamExt;
use postman_flow::{
    kernel::{self, FlowValue, FlowValueKind, RunOutcome},
    multi::{self, CompileOptions, CompiledFlow, DomainSet, MultiEvent, MultiSession},
};
use serde_json::{json, Value};

fn document(expr: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"merge objects",
        "steps":[{"id":"state","kind":"iteration_outcome"}],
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
        self.0.lock().unwrap().push(request);
        Ok(postman_http::HttpResponse::new(
            200,
            vec![],
            json!({"id":"address-demo"}).to_string(),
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
async fn merge_round_trips_schema_and_exact_native_values() {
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
    ] {
        let doc = document(json!({"merge":[
            {"literal":{"value":"old","delivery":{"city":"成都","zip":"610000"},"items":[1,2],"keep":true}},
            {"object":{"value":{"typed":expected.to_typed_json()},"delivery":{"literal":{"city":"重庆"}},"items":{"literal":[]}}}
        ]}));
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
        let FlowValueKind::Object(fields) = result.outputs["result"].value() else {
            panic!("not an object")
        };
        assert_eq!(fields["value"].to_typed_json(), expected.to_typed_json());
        assert_eq!(fields["delivery"].to_json(), json!({"city":"重庆"}));
        assert_eq!(fields["items"].to_json(), json!([]));
        assert_eq!(fields["keep"].to_json(), true);
    }
    for expr in [json!({"merge":[]}), json!({"merge":[{"literal":{}}]})] {
        let doc = document(expr);
        assert!(schema.is_valid(&doc));
        assert_eq!(
            report(&doc, MultiSession::default()).await.outputs["result"].to_json(),
            json!({})
        );
    }
}

#[test]
fn malformed_merge_structure_and_unexecuted_references_are_rejected_safely() {
    let schema = validator();
    for body in [
        json!(null),
        json!(false),
        json!("merge-secret-canary"),
        json!({}),
        json!([null]),
        json!([{"unknown":"merge-secret-canary"}]),
    ] {
        let doc = document(json!({"merge":body}));
        assert!(!schema.is_valid(&doc));
        let error = multi::parse_document(&doc.to_string()).err().unwrap();
        assert!(!error.to_string().contains("merge-secret-canary"));
        assert!(error.diagnostics()[0]
            .location
            .field
            .starts_with("flow.outputs[0].value"));
    }
    for (invalid, code) in [
        (json!({"input":"missing"}), "UnknownInput"),
        (
            json!({"step":"later","output":"failure_count"}),
            "UnavailableOutput",
        ),
        (json!({"coalesce":[]}), "InvalidExpression"),
    ] {
        let expr = json!({"merge":[{"object":{"field":invalid}},{"literal":{"field":true}}]});
        let condition = json!({"eq":[{"get":{"value":{"literal":{}},"path":[],"default":expr}},{"literal":{}}]});
        let child = json!({"id":"read","kind":"iteration_outcome","when":condition});
        for steps in [
            json!([child]),
            json!([{"id":"each","kind":"for_each","items":{"literal":[]},"as":"item","max_iterations":1,"steps":[child]}]),
        ] {
            let mut doc = document(json!({"merge":[]}));
            doc["flow"]["steps"] = steps;
            doc["flow"]["steps"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"later","kind":"iteration_outcome"}));
            let error = compile(&doc).err().unwrap();
            assert!(
                error
                    .diagnostics()
                    .iter()
                    .any(|d| d.code == code && d.location.step_id.as_deref() == Some("read")),
                "{error}"
            );
        }
    }
    let mut doc = document(json!({"merge":[{"get":{"value":{"literal":[{}]},"path":["INDEX"]}}]}));
    let source = doc.to_string().replace("\"INDEX\"", "0.99999999999999999");
    assert_eq!(
        multi::parse_document(&source).err().unwrap().diagnostics()[0].code,
        "InvalidGetPath"
    );
    doc["flow"]["outputs"][0]["value"] = json!({"merge":[{"literal":{}},{"literal":null}]});
    assert!(schema.is_valid(&doc)); // Operand types are checked after evaluation.
    assert!(compile(&doc).is_ok());
}

#[tokio::test]
async fn merge_outputs_and_loop_errors_preserve_sensitivity_and_location() {
    let mut doc = document(json!({"merge":[{"input":"base"},{"literal":{"value":null}}]}));
    doc["flow"]["inputs"] =
        json!([{"name":"base","sensitive":true,"default":{"value":"merge-secret-canary"}}]);
    let result = report(&doc, MultiSession::default()).await;
    assert_eq!(result.outcome, RunOutcome::Succeeded);
    assert!(result.outputs["result"].is_sensitive());
    assert_eq!(result.outputs["result"].to_json(), json!({"value":null}));
    assert!(!format!("{result:?}").contains("merge-secret-canary"));
    let expr = json!({"merge":[{"literal":{}},{"input":"item"}]});
    doc = document(json!({"merge":[]}));
    doc["flow"]["steps"] = json!([{"id":"each","kind":"for_each","items":{"literal":[{},null]},"as":"item","max_iterations":2,"on_error":"continue","steps":[{"id":"check","kind":"iteration_outcome","when":{"eq":[expr,{"literal":{}}]}}]}]);
    let result = report(&doc, MultiSession::default()).await;
    assert_eq!(result.outcome, RunOutcome::CompletedWithErrors);
    assert_eq!(result.failures[0].failed_step, "check");
    assert_eq!(result.failures[0].iteration[0].index, 1);
    assert!(result.failures[0]
        .message
        .contains("merge[1]: expected Object, got Null"));
}

#[cfg(feature = "http")]
#[tokio::test]
async fn shared_order_example_encodes_exact_overrides_without_extra_requests() {
    let doc: Value = yaml_serde::from_str(include_str!(
        "../examples/multi_domain/json_merge.flow.yaml"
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
    assert_eq!(
        result.outputs["address"].to_json(),
        json!({"id":"address-demo","selected":true})
    );
    let requests = transport.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let body: Value = serde_json::from_str(requests[1].body.as_text().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"addressId":"address-demo","couponId":null,"remark":"示例订单","items":[{"skuId":"SKU-001","quantity":2}],"delivery":{"city":"重庆","zip":"610000"}})
    );
}

#[cfg(feature = "http")]
#[tokio::test]
async fn merge_body_errors_and_budget_exhaustion_prevent_http_and_api_scope_is_checked() {
    for expr in [
        json!({"merge":[{"literal":{}},{"literal":null}]}),
        json!({"merge":[{"object":{"field":{"calc":"1 / 0"}}},{"literal":{"field":true}}]}),
    ] {
        let mut doc = document(json!({"merge":[]}));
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
        assert!(result.failures[0].message.contains("reads.body: merge["));
        assert!(transport.0.lock().unwrap().is_empty());
    }
    let mut doc = document(json!({"merge":[]}));
    doc["flow"]["inputs"] = json!([{"name":"big"}]);
    doc["flow"]["steps"] = json!([{"id":"send","kind":"http","method":"POST","url":"http://fixture.test/orders","body":{"kind":"json","value":{"merge":[{"input":"big"}]}}}]);
    let transport = Transport::default();
    let session = MultiSession {
        inputs: [(
            "big".into(),
            FlowValue::from_json(json!({"field":"x".repeat(8*1024*1024)})),
        )]
        .into(),
        ..Default::default()
    };
    let result = terminal(
        multi::execute_document(compile(&doc).unwrap(), transport.clone(), session)
            .unwrap()
            .collect::<Vec<_>>()
            .await,
    );
    assert_eq!(result.outcome, RunOutcome::Failed);
    assert!(result.failures[0]
        .message
        .contains("result byte budget exceeded"));
    assert!(transport.0.lock().unwrap().is_empty());
    let mut doc: Value = yaml_serde::from_str(include_str!(
        "../examples/multi_domain/json_merge.flow.yaml"
    ))
    .unwrap();
    doc["apis"]["place_order"]["request"]["body"]["value"] =
        json!({"merge":[{"input":"defaults"},{"input":"order_defaults"}]});
    assert!(compile(&doc).is_err());
}

#[cfg(feature = "http")]
#[test]
fn v1_does_not_accept_merge() {
    let doc = json!({"schema_version":1,"flow":{"name":"legacy","steps":[{"id":"send","request":{"kind":"http","method":"GET","url":{"literal":"http://fixture.test/"}}}],"outputs":[{"name":"result","value":{"merge":[]}}]}});
    let schema: Value = serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap();
    assert!(!jsonschema::validator_for(&schema).unwrap().is_valid(&doc));
    assert!(multi::parse_document(&doc.to_string()).is_err());
}

#[cfg(feature = "sql")]
#[tokio::test]
async fn merge_sql_parameters_keep_types_and_fail_before_acquiring_connections() {
    use postman_flow::sql;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("merge.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE entries (n INTEGER, flag INTEGER, note TEXT, amount TEXT)")
        .unwrap();
    let profile = sql::DatasourceProfile::sqlite(&path, sql::WritePolicy::insert_only(["entries"]));
    let runtime = sql::SqlRuntime::new([("db".into(), profile.clone())].into());
    let mut doc = document(json!({"merge":[]}));
    doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"insert":true,"table_allowlist":["entries"]}}});
    doc["flow"]["inputs"] = json!([{"name":"row"}]);
    let mut params = serde_json::Map::new();
    for name in ["n", "flag", "note", "amount"] {
        params.insert(name.into(),json!({"get":{"value":{"merge":[{"input":"row"},{"literal":{"note":null}}]},"path":[name]}}));
    }
    doc["flow"]["steps"] = json!([{"id":"insert","kind":"sql","datasource":"db","dialect":"sqlite","mode":"write","sql":"INSERT INTO entries (n,flag,note,amount) VALUES (:n,:flag,:note,:amount)","params":params}]);
    let amount: bigdecimal::BigDecimal = "123.00000000000000001".parse().unwrap();
    let row = FlowValue::new(FlowValueKind::Object(
        [
            ("n".into(), FlowValue::from(i64::MAX)),
            ("flag".into(), FlowValue::from(true)),
            ("note".into(), FlowValue::from("old")),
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
    let session = MultiSession {
        sql: Some(runtime),
        inputs: [("row".into(), FlowValue::null())].into(),
        ..Default::default()
    };
    let failed = report(&doc, session).await;
    assert_eq!(failed.outcome, RunOutcome::Failed);
    assert!(failed.failures[0]
        .message
        .contains("get.value: merge[0]: expected Object, got Null"));
    assert_eq!(profile.pool_snapshot().acquired, acquired);
    assert_eq!(
        db.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
