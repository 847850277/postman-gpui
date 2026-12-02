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
    let mut actual = snapshots();
    // GPUI enables serde_json/preserve_order for the whole workspace. V1's
    // canonical YAML and inspection text are byte-sensitive to that feature.
    let probe = json!({"z": 0, "a": 0});
    if !probe.as_object().unwrap().keys().is_sorted() {
        use sha2::{Digest, Sha256};
        let mut expected: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("fixtures/v1-ordered-sha256.json")).unwrap();
        actual.sort_all_objects();
        let cases = actual.as_array().unwrap();
        assert_eq!(cases.len(), expected.len());
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let digest = hex::encode(Sha256::digest(serde_json::to_vec(case).unwrap()));
            assert_eq!(
                digest,
                expected
                    .remove(name)
                    .expect("case missing from ordered v1 baseline"),
                "ordered v1 snapshot changed for {name}: {case:#}"
            );
        }
    } else {
        let expected: Value =
            serde_json::from_str(include_str!("fixtures/v1-golden.json")).unwrap();
        let cases = actual.as_array().unwrap();
        let baseline = expected.as_array().unwrap();
        assert_eq!(cases.len(), baseline.len());
        for (case, expected) in cases.iter().zip(baseline) {
            assert_eq!(case, expected, "v1 snapshot changed for {}", case["name"]);
        }
    }
}
