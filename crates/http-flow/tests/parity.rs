//! Golden snapshots recorded from e692ea7's v1 engine using this same case runner.
//! Compare complete event order/fields, inspections (including originals), raw
//! outputs, request bytes, plans, canonical YAML, and diagnostic text.
use futures::StreamExt;
use http_flow::*;
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
#[derive(Clone)]
struct Scripted {
    responses: Arc<Mutex<VecDeque<Value>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}
impl HttpTransport for Scripted {
    async fn execute(
        &self,
        request: Request,
        _: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        self.requests.lock().unwrap().push(json!({"method":request.method.to_string(),"url":request.url,"headers":request.headers,"body":format!("{:?}",request.body)}));
        let v = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        match v["error"].as_str() {
            Some("cancelled") => Err(HttpError::Cancelled),
            Some(_) => Err(HttpError::network(v["message"].as_str().unwrap())),
            None => Ok(HttpResponse::new(
                v["status"].as_u64().unwrap() as u16,
                serde_json::from_value(v["headers"].clone()).unwrap(),
                v["body"].to_string(),
            )),
        }
    }
}
// Public so the one-time baseline recorder can use this exact runner unchanged.
pub fn snapshots() -> Value {
    let cases: Vec<Value> = serde_json::from_str(include_str!("fixtures/v1-cases.json")).unwrap();
    Value::Array(cases.into_iter().map(|case| {
        let source = match case["fixture"].as_str() {
            Some("echo-chain") => include_str!("../../../tests/fixtures/flows/echo-chain.http.yml").to_owned(),
            Some("poll-status") => include_str!("../../../tests/fixtures/flows/poll-status.http.yml").to_owned(),
            _ => case["document"].to_string(),
        };
        let document = parse_flow_yaml(&source).unwrap();
        let yaml = write_flow_yaml(&document).unwrap();
        assert_eq!(parse_flow_yaml(&yaml).unwrap(),document);
        let plan = match compile_flow(&document.flow,&document.apis,&CompileEnvironment::default()) {
            Ok(p) => p,
            Err(errors) => {assert!(case["name"].as_str().unwrap().starts_with("diagnostic-"), "unexpected diagnostics for {}: {errors:?}", case["name"]); return json!({"name":case["name"],"diagnostics":format!("{errors:?}"),"display":errors.iter().map(ToString::to_string).collect::<Vec<_>>()});},
        };
        let plan_debug = format!("{plan:?}");
        let transport = Scripted {responses:Arc::new(Mutex::new(serde_json::from_value(case["responses"].clone()).unwrap())),requests:Default::default()};
        let events = futures::executor::block_on(execute_flow(plan,transport.clone(),FlowSessionEnvironment::default()).unwrap().collect::<Vec<_>>());
        let events = events.into_iter().map(|e| {
            let mut v = json!({"event":format!("{e:?}")});
            match e {
                Ok(FlowEvent::FlowFinished {outputs,..}) => {v["raw"] = json!(outputs.iter().map(|(k,v)| (k.clone(),json!({"value":v.value(),"sensitive":v.is_sensitive()}))).collect::<std::collections::BTreeMap<_,_>>());},
                Ok(FlowEvent::RequestPrepared {inspection,..} | FlowEvent::ResponseReceived {inspection,..}) => {v["original"]=json!(inspection.original_json());v["json"]=json!(inspection.json());},
                _ => {},
            }
            v
        }).collect::<Vec<_>>();
        let requests = transport.requests.lock().unwrap().clone();
        json!({"name":case["name"],"plan":plan_debug,"yaml":yaml,"events":events,"requests":requests})
    }).collect())
}
#[test]
fn exact_v1_snapshots_match_the_base_engine() {
    let expected: Value = serde_json::from_str(include_str!("fixtures/v1-golden.json")).unwrap();
    let actual = snapshots();
    let differences = expected.as_array().unwrap().iter().zip(actual.as_array().unwrap()).filter(|(e,a)| e!=a).map(|(e,a)| json!({"name":a["name"],"events_expected":e["events"],"events_actual":a["events"],"fields":e.as_object().unwrap().keys().filter(|k| e[*k]!=a[*k]).collect::<Vec<_>>()})).collect::<Vec<_>>();
    assert!(
        differences.is_empty(),
        "{}",
        serde_json::to_string_pretty(&differences).unwrap()
    );
    assert_eq!(
        expected.as_array().unwrap().len(),
        actual.as_array().unwrap().len()
    );
}
