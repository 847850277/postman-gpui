//! Deterministic HTTPBingo responses for offline example tests.
use postman_http::{
    request::{HttpMethod, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct HttpBingoFixture {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    next_uuid: u64,
    fail_request: Option<usize>,
    requests: Vec<Request>,
}

impl HttpBingoFixture {
    pub fn fail_on_request(&self, index: usize) {
        self.state.lock().unwrap().fail_request = Some(index);
    }

    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl HttpTransport for HttpBingoFixture {
    async fn execute(
        &self,
        request: Request,
        _options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let mut state = self.state.lock().unwrap();
        let index = state.requests.len();
        state.requests.push(request.clone());
        if state.fail_request == Some(index) {
            return Ok(response(503, json!({"error": "fixture failure"})));
        }
        let path = request
            .url
            .strip_prefix("https://httpbingo.org")
            .ok_or_else(|| HttpError::invalid_request("unexpected fixture host"))?;
        match request.method {
            HttpMethod::GET if path == "/uuid" => {
                state.next_uuid += 1;
                Ok(response(
                    200,
                    json!({"uuid": format!("00000000-0000-4000-8000-{:012}", state.next_uuid)}),
                ))
            }
            HttpMethod::GET if path.starts_with("/anything/") => {
                Ok(response(200, json!({"url": request.url})))
            }
            HttpMethod::GET if path == "/json" => Ok(response(
                200,
                json!({"slideshow": {"title": "Sample Slide Show"}}),
            )),
            HttpMethod::POST if path.starts_with("/anything/") => {
                let RequestBody::Json(body) = &request.body else {
                    return Err(HttpError::invalid_request("expected JSON body"));
                };
                let body: Value = serde_json::from_str(body)
                    .map_err(|error| HttpError::invalid_request(error.to_string()))?;
                Ok(response(200, json!({"json": body, "method": "POST"})))
            }
            _ => Err(HttpError::invalid_request("unexpected fixture request")),
        }
    }
}

fn response(status: u16, value: Value) -> HttpResponse {
    HttpResponse::new(
        status,
        vec![("content-type".into(), "application/json".into())],
        value.to_string(),
    )
}

pub fn body(request: &Request) -> Value {
    let RequestBody::Json(body) = &request.body else {
        panic!("expected a JSON request");
    };
    serde_json::from_str(body).unwrap()
}
