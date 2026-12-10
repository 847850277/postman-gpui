#![cfg(feature = "http")]

use futures::StreamExt;
use postman_flow::{kernel as k, multi as m, FlowEvent};
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

struct Reply {
    body: String,
    echo: String,
    requests: Arc<Mutex<Vec<Request>>>,
}
impl HttpTransport for Reply {
    async fn execute(
        &self,
        request: Request,
        _: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        self.requests.lock().unwrap().push(request);
        Ok(HttpResponse::new(
            200,
            vec![("X-Echo".into(), self.echo.clone())],
            self.body.clone(),
        ))
    }
}
async fn run(
    step: Value,
    body: Value,
    secret: &str,
    retain: bool,
) -> (k::RunReport, Vec<Request>, Vec<(bool, String)>) {
    let source = json!({"schema_version":2,"flow":{"name":"Inspection privacy","steps":[step]}});
    let plan = m::parse_document(&source.to_string())
        .unwrap()
        .compile(&Default::default())
        .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut stream = m::execute_document(
        plan,
        Reply {
            body: body.to_string(),
            echo: secret.into(),
            requests: requests.clone(),
        },
        m::MultiSession {
            retain_local_http_originals: retain,
            ..Default::default()
        },
    )
    .unwrap();
    let mut report = None;
    let mut previews = Vec::new();
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            m::MultiEvent::Http(FlowEvent::RequestPrepared { inspection, .. }) => {
                previews.push((false, inspection.json().unwrap_or_default()))
            }
            m::MultiEvent::Http(FlowEvent::ResponseReceived { inspection, .. }) => {
                previews.push((true, inspection.json().unwrap_or_default()))
            }
            m::MultiEvent::Kernel(k::FlowEvent::FlowFinished { report: r }) => report = Some(r),
            _ => (),
        }
    }
    let calls = std::mem::take(&mut *requests.lock().unwrap());
    (report.unwrap(), calls, previews)
}

#[tokio::test]
async fn sensitive_literals_and_expressions_stay_private_before_and_after_form_encoding() {
    let secret = "sample value+%&=/é";
    let literal = json!({"typed":{"sensitive":true,"value":{"type":"string","value":secret}}});
    for value in [literal.clone(), json!({"concat":["",literal]})] {
        for retain in [false, true] {
            let step = json!({"id":"send","kind":"http","method":"POST","url":"https://example.test/",
                "query":[{"name":"q","value":value}],
                "body":{"kind":"url_encoded","fields":[{"name":"v","value":value}]},
                "exports":[{"name":"echo","path":"$.echo"}]});
            let (report, calls, previews) = run(step, json!({"echo":secret}), secret, retain).await;
            assert_eq!(report.outcome, k::RunOutcome::Succeeded);
            assert!(calls[0].url.contains("sample%20value%2B%25%26%3D%2F%C3%A9"));
            assert_eq!(
                calls[0].body.as_text(),
                Some("v=sample+value%2B%25%26%3D%2F%C3%A9")
            );
            assert_eq!(previews.len(), 2);
            for (_, preview) in previews {
                for spelling in [
                    secret,
                    "sample%20value%2B%25%26%3D%2F%C3%A9",
                    "sample+value%2B%25%26%3D%2F%C3%A9",
                ] {
                    assert!(!preview.contains(spelling), "{preview}");
                }
                assert!(preview.contains("REDACTED"));
            }
        }
    }
}

#[tokio::test]
async fn failed_sensitive_export_selection_suppresses_response_and_echo_headers() {
    let secret = "sample-unclassified-value";
    for (body, path) in [
        (json!({"values":vec![secret;10_001]}), "$.values[*]"),
        (json!({"actual":secret}), "$.missing"),
        (json!({"values":[secret]}), "$.values[1]"),
    ] {
        for retain in [false, true] {
            for export in ["result", "access_token"] {
                let step = json!({"id":"read","kind":"http","method":"GET","url":"https://example.test/",
                    "exports":[{"name":export,"path":path,"sensitive":export=="result"}]});
                let (report, _, previews) = run(step, body.clone(), secret, retain).await;
                assert_eq!(report.outcome, k::RunOutcome::Failed);
                assert_eq!(report.failures[0].code, "HttpExport");
                let response = &previews.iter().find(|(response, _)| *response).unwrap().1;
                assert!(!response.contains(secret));
                assert!(response.contains("REDACTED"));
            }
        }
    }
}

#[tokio::test]
async fn transformed_sensitive_literals_protect_original_operand_echoes() {
    let secret = "sample credential+%&=/é";
    let literal = json!({"typed":{"sensitive":true,"value":{"type":"string","value":secret}}});
    for value in [
        json!({"concat":["prefix-",literal,"-suffix"]}),
        json!({"url_encode":{"value":literal}}),
    ] {
        let step = json!({"id":"send","kind":"http","method":"POST","url":"https://example.test/",
            "query":[{"name":"q","value":value}],
            "body":{"kind":"url_encoded","fields":[{"name":"v","value":value}]}});
        let (report, calls, previews) = run(step, json!({"echo":secret}), secret, false).await;
        assert_eq!(report.outcome, k::RunOutcome::Succeeded);
        assert_eq!(calls.len(), 1);
        assert_eq!(previews.len(), 2);
        for (_, preview) in previews {
            assert!(!preview.contains(secret), "{preview}");
        }
    }
}
