use super::*;
use postman_flow::{
    multi::{CompiledFlow, Document, MultiSession},
    parse_flow_yaml, FlowDocument,
};
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
pub(super) fn document(url: &str) -> FlowDocument {
    parse_flow_yaml(&format!(
        r#"
schema_version: 1
flow:
  name: Native execution
  steps:
    - id: first
      request:
        kind: http
        method: GET
        url: {{ literal: "{url}" }}
      checks:
        - kind: status
          equals: 200
    - id: second
      request:
        kind: http
        method: GET
        url: {{ literal: "{url}" }}
"#
    ))
    .unwrap()
}
pub(super) fn polling(interval: u64) -> FlowDocument {
    parse_flow_yaml(&format!(
        r#"
schema_version: 1
flow:
  name: polling
  steps:
    - id: poll
      kind: repeat_until
      max_iterations: 2
      interval_ms: {interval}
      timeout_ms: 60000
      until: {{ eq: [{{ literal: false }}, {{ literal: true }}] }}
      steps:
        - id: fetch
          request:
            kind: http
            method: GET
            url: {{ literal: "http://localhost/poll" }}
"#
    ))
    .unwrap()
}

pub(super) fn plan(document: &FlowDocument) -> CompiledFlow {
    Document::V1(document.clone())
        .compile(&Default::default())
        .unwrap()
}
pub(super) async fn drive<T: HttpTransport>(
    plan: CompiledFlow,
    transport: T,
    session: MultiSession,
    cancel: oneshot::Receiver<()>,
    sender: mpsc::Sender<Message>,
) {
    super::super::multi::drive(plan, transport, session, Default::default(), cancel, sender).await;
}

pub(super) struct Controlled {
    pub(super) requests: Arc<AtomicUsize>,
    response: Result<HttpResponse, HttpError>,
    delay: bool,
    pub(super) dropped: Arc<AtomicUsize>,
}
struct DropCount(Arc<AtomicUsize>);
impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl HttpTransport for Controlled {
    async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let _guard = DropCount(self.dropped.clone());
        if self.delay {
            std::future::pending::<()>().await;
        }
        self.response.clone()
    }
}
pub(super) fn controlled(response: Result<HttpResponse, HttpError>, delay: bool) -> Controlled {
    Controlled {
        requests: Arc::default(),
        dropped: Arc::default(),
        response,
        delay,
    }
}
pub(super) async fn finish(receiver: &mut mpsc::Receiver<Message>, run: &mut Run) -> Vec<String> {
    let mut text = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        match message {
            Message::Event(event, observed) => {
                if let Some(event) = run.event(event, observed) {
                    text.push(event.message);
                }
            }
            Message::Classification { id, kind, value } => {
                text.push(run.classify(&id, kind, value).message);
            }
            Message::Tick => {}
            Message::Cancelling => run.cancelling(),
            Message::Outputs(values, count) => {
                run.output_count = count;
                run.results.outputs(values, count);
            }
            Message::Diagnostic { code, value, .. } => {
                run.results.diagnostic(&code, value);
                text.push(code);
            }
            Message::Finished(status) => {
                run.finish(status);
                break;
            }
        }
    }
    text
}
