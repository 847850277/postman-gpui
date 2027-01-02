//! Exercise HTTP signing, deadlines and stream cancellation.
use futures::{
    future::{select, Either},
    FutureExt, StreamExt,
};
use postman_flow::*;
use postman_flow::{
    kernel::{FlowEvent, LoopFinishReason, RunOutcome},
    multi::{self, MultiEvent},
};
use postman_http::{
    request::{HttpMethod, Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

#[tokio::test]
async fn signatures_match_the_bytes_sent_by_the_real_http_transport() {
    use postman_request::RequestClient;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Instant,
    };

    for form in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "no request reached the local server"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("local accept failed: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut received = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0, "incomplete HTTP request");
                received.extend_from_slice(&buffer[..count]);
                if let Some(end) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&received[..end]);
                    let length = headers
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                        .unwrap_or(0);
                    if received.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
            String::from_utf8(received).unwrap()
        });
        let url =
            format!("http://{address}/order?note=hello world&tag=中&x=%2f&x=%2F&plus=a+b#ignored");
        let request = signed_request(&url, form.then_some("quantity=7"), "test-secret");
        let step = encode_http_step(&HttpStepDefinition::new("step", "step", request)).unwrap();
        let doc = serde_json::json!({"schema_version":2,"flow":{"name":"signed","steps":[step]}});
        let events = multi::execute_document(
            compile(&doc.to_string()),
            RequestClient::try_new("flow-regression").unwrap(),
            Default::default(),
        )
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .await;
        assert!(matches!(
            events.last(),
            Some(MultiEvent::Kernel(FlowEvent::FlowFinished {report})) if report.outcome == RunOutcome::Succeeded
        ));
        let wire = server.join().unwrap();
        let (headers, body) = wire.split_once("\r\n\r\n").unwrap();
        let target = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap();
        let query = target.split_once('?').unwrap().1;
        assert!(!target.contains('#'));
        let (query, body, signature) = if form {
            let (body, signature) = body.rsplit_once("&signature=").unwrap();
            (query, body, signature)
        } else {
            let (query, signature) = query.rsplit_once("&signature=").unwrap();
            (query, body, signature)
        };
        assert_eq!(
            query,
            "note=hello%20world&tag=%E4%B8%AD&x=%2f&x=%2F&plus=a+b"
        );
        assert_eq!(body, if form { "quantity=7" } else { "" });
        use hmac::{Hmac, Mac};
        let mut verifier = Hmac::<sha2::Sha256>::new_from_slice(b"test-secret").unwrap();
        verifier.update(format!("{query}{body}").as_bytes());
        verifier
            .verify_slice(&hex::decode(signature).unwrap())
            .unwrap();
    }
}

fn signed_request(url: &str, body: Option<&str>, secret: &str) -> HttpRequestTemplate {
    let mut request = HttpRequestTemplate::new(HttpMethod::POST, TextTemplate::literal(url));
    request.auth = Some(AuthTemplate::HmacSha256 {
        secret: TextTemplate::literal(secret),
        param: "signature".into(),
    });
    if let Some(body) = body {
        request.body = BodyTemplate::UrlEncoded(TextTemplate::literal(body));
    }
    request
}

#[tokio::test]
async fn unlimited_request_to_a_stalled_server_still_obeys_the_loop_deadline() {
    use std::{io::Read, net::TcpListener, sync::mpsc, time::Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (shutdown, stopped) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no request reached the server");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let received = socket.read(&mut [0; 4096]).unwrap();
        assert!(received > 0);
        // Keep the connection open without sending a response until the test finishes.
        let _ = stopped.recv_timeout(Duration::from_secs(3));
    });
    let source = POLL_FLOW
        .replace("timeout_ms: 1000", "timeout_ms: 100")
        .replace("https://example.test", &format!("http://{address}"))
        .replace(
            "kind: http",
            "kind: http\n          options: { timeout_ms: 0 }",
        );
    let stream = multi::execute_document(
        compile(&source),
        postman_request::RequestClient::try_new("loop-timeout-test").unwrap(),
        Default::default(),
    )
    .unwrap();
    let result = select(
        stream.collect::<Vec<_>>().boxed(),
        futures_timer::Delay::new(Duration::from_secs(1)).boxed(),
    )
    .await;
    drop(shutdown);
    server.join().unwrap();
    let Either::Left((events, _)) = result else {
        panic!("unlimited request bypassed the 100 ms loop deadline");
    };
    assert!(
        events.iter().any(|event| matches!(
            event,
            Ok(MultiEvent::Kernel(FlowEvent::LoopFinished {
                reason: LoopFinishReason::Timeout,
                ..
            }))
        )),
        "{events:?}"
    );
    assert!(matches!(
        events.last(),
        Some(Ok(MultiEvent::Kernel(FlowEvent::FlowFinished {report}))) if report.outcome != RunOutcome::Succeeded
    ));
}

fn compile(source: &str) -> multi::CompiledFlow {
    multi::compile_flow(source, &Default::default()).unwrap()
}

const POLL_FLOW: &str = r#"
schema_version: 2
flow:
  name: wait for receipt
  inputs:
    - name: transaction_id
      default: "0xabc"
  steps:
    - id: wait-for-receipt
      kind: repeat_until
      max_iterations: 4
      interval_ms: 1
      timeout_ms: 1000
      until:
        eq:
          - { output: { step: query-receipt, name: status } }
          - { literal: success }
      fail_when:
        eq:
          - { output: { step: query-receipt, name: status } }
          - { literal: failed }
      steps:
        - id: query-receipt
          kind: http
          method: GET
          url:
              concat:
                - { literal: "https://example.test/transactions/" }
                - { input: transaction_id }
          checks:
            - kind: status
              equals: 200
          exports:
            - name: status
              path: $.status
"#;

#[derive(Clone, Default)]
struct Pending {
    polled: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

impl HttpTransport for Pending {
    async fn execute(
        &self,
        _: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        assert!(options.timeout_ms.is_some_and(|ms| (1..=100).contains(&ms)));
        let _guard = DropFlag(self.dropped.clone());
        self.polled.store(true, Ordering::SeqCst);
        futures::future::pending().await
    }
}

fn pending_run(transport: &Pending) -> multi::MultiRun<'static> {
    let source = POLL_FLOW
        .replace("timeout_ms: 1000", "timeout_ms: 100")
        .replace(
            "kind: http",
            "kind: http\n          options: { timeout_ms: 0 }",
        );
    multi::execute_document(compile(&source), transport.clone(), Default::default()).unwrap()
}

#[tokio::test]
async fn kernel_deadline_drops_a_transport_that_ignores_timeout_options() {
    let transport = Pending::default();
    let result = select(
        pending_run(&transport).collect::<Vec<_>>().boxed(),
        futures_timer::Delay::new(Duration::from_secs(1)).boxed(),
    )
    .await;
    let Either::Left((events, _)) = result else {
        panic!("kernel failed to enforce deadline")
    };
    assert!(transport.polled.load(Ordering::SeqCst));
    assert!(transport.dropped.load(Ordering::SeqCst));
    assert!(events.iter().any(|event| matches!(
        event,
        Ok(MultiEvent::Kernel(FlowEvent::LoopFinished {
            reason: LoopFinishReason::Timeout,
            ..
        }))
    )));
    assert!(matches!(
        events.last(),
        Some(Ok(MultiEvent::Kernel(FlowEvent::FlowFinished {report}))) if report.outcome != RunOutcome::Succeeded
    ));
}

#[tokio::test]
async fn dropping_an_inflight_stream_synchronously_drops_the_transport_future() {
    let transport = Pending::default();
    let mut run = pending_run(&transport);
    loop {
        if matches!(
            run.next().await.expect("request prepared").unwrap(),
            MultiEvent::Http(HttpEvent::RequestPrepared { .. })
        ) {
            break;
        }
    }
    assert!(!transport.polled.load(Ordering::SeqCst));
    assert!(futures::poll!(run.next()).is_pending());
    assert!(transport.polled.load(Ordering::SeqCst));
    drop(run);
    assert!(transport.dropped.load(Ordering::SeqCst));
}
