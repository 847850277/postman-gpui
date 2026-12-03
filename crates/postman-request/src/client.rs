use std::sync::Arc;

use postman_http::{
    request::{HttpMethod, Request, RequestBody},
    HttpError,
};
use reqwest::{Client, Response};

use crate::{cookie_store::ApplicationCookieJar, multipart::build_multipart};

/// Maximum decoded response body buffered in memory by the default client (32 MiB).
pub const DEFAULT_MAX_RESPONSE_BODY_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone)]
pub struct RequestClient {
    client: Client,
    range_client: Client,
    cookie_jar: Arc<ApplicationCookieJar>,
    max_response_body_bytes: u64,
}

impl RequestClient {
    /// Builds the shared HTTP session using the embedding product's identity.
    ///
    /// The caller owns the User-Agent because this transport can be embedded by the GPUI app,
    /// a CLI, or an agent-facing host. Individual requests may still override it with an explicit
    /// `User-Agent` header.
    pub fn try_new(user_agent: &str) -> Result<Self, HttpError> {
        Self::build(user_agent, true)
    }

    /// Direct, stateless exchanges for a host that checks each redirect itself.
    /// A shared cookie jar could otherwise reattach credentials across origins.
    pub fn try_new_stateless(user_agent: &str) -> Result<Self, HttpError> {
        Self::build(user_agent, false)
    }

    fn build(user_agent: &str, session_cookies: bool) -> Result<Self, HttpError> {
        let cookie_jar = Arc::new(ApplicationCookieJar::default());
        let builder = || {
            let base = Client::builder().user_agent(user_agent);
            if session_cookies {
                base.cookie_provider(cookie_jar.clone())
            } else {
                base.no_proxy()
            }
        };
        let client = builder()
            // Keep response negotiation explicit. Reqwest adds one Accept-Encoding value only
            // when the user did not supply one, then transparently decodes the response and
            // removes the stale wire encoding/length headers.
            .gzip(true)
            .deflate(true)
            .brotli(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                HttpError::invalid_request(format!(
                    "failed to initialize the default HTTP client: {error}"
                ))
            })?;
        // Reqwest 0.12 currently adds Accept-Encoding even when Range is present. Keep a second
        // connection pool with the same cookie provider for that one negotiation-suppressed path.
        let range_client = builder()
            .no_gzip()
            .no_deflate()
            .no_brotli()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                HttpError::invalid_request(format!(
                    "failed to initialize the Range HTTP client: {error}"
                ))
            })?;

        Ok(RequestClient {
            client,
            range_client,
            cookie_jar,
            max_response_body_bytes: DEFAULT_MAX_RESPONSE_BODY_BYTES,
        })
    }

    /// Overrides the maximum decoded response body retained in memory for one client session.
    /// A zero limit permits only empty response bodies.
    pub fn with_max_response_body_bytes(mut self, max_response_body_bytes: u64) -> Self {
        self.max_response_body_bytes = max_response_body_bytes;
        self
    }

    pub fn cookie_snapshot(&self) -> Vec<(String, String)> {
        self.cookie_jar.snapshot()
    }

    pub fn clear_cookies(&self) -> usize {
        self.cookie_jar.clear()
    }

    pub(crate) fn max_response_body_bytes(&self) -> u64 {
        self.max_response_body_bytes
    }

    /// Sends exactly one HTTP exchange.
    ///
    /// Redirect orchestration, request deadlines, cookie capture, and response conversion belong
    /// to the `HttpTransport` implementation. This method only translates the typed request into
    /// reqwest and returns its raw response.
    pub(crate) async fn send_once(&self, request: &Request) -> Result<Response, HttpError> {
        let client = self.select_client(request);

        let mut builder = match request.method {
            HttpMethod::GET => client.get(&request.url),
            HttpMethod::POST => client.post(&request.url),
            HttpMethod::PUT => client.put(&request.url),
            HttpMethod::DELETE => client.delete(&request.url),
            HttpMethod::PATCH => client.patch(&request.url),
            HttpMethod::HEAD => client.head(&request.url),
            HttpMethod::OPTIONS => client.request(reqwest::Method::OPTIONS, &request.url),
        };

        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }

        builder = match &request.body {
            RequestBody::None => builder,

            RequestBody::Json(body) | RequestBody::Raw(body) | RequestBody::UrlEncoded(body) => {
                builder.body(body.clone())
            }

            RequestBody::File(path) => {
                let file = tokio::fs::File::open(path).await.map_err(|err| {
                    postman_http::HttpError::invalid_request(format!(
                        "cannot open body file {}: {err}",
                        path.display()
                    ))
                })?;
                // Hyper needs explicit framing for streamed GET/HEAD bodies on HTTP/1.1.
                if matches!(request.method, HttpMethod::GET | HttpMethod::HEAD)
                    && !request.headers.iter().any(|(name, _)| {
                        name.eq_ignore_ascii_case("content-length")
                            || name.eq_ignore_ascii_case("transfer-encoding")
                    })
                {
                    builder = match file.metadata().await {
                        Ok(metadata) if metadata.is_file() => {
                            builder.header(reqwest::header::CONTENT_LENGTH, metadata.len())
                        }
                        _ => builder.header(reqwest::header::TRANSFER_ENCODING, "chunked"),
                    };
                }
                builder.body(reqwest::Body::wrap_stream(
                    tokio_util::io::ReaderStream::new(file),
                ))
            }

            RequestBody::Multipart(parts) => builder.multipart(build_multipart(parts).await?),
        };

        builder.send().await.map_err(map_reqwest_error)
    }

    fn select_client(&self, request: &Request) -> &Client {
        let has_range = request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("range"));

        let has_accept_encoding = request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("accept-encoding"));

        if has_range && !has_accept_encoding {
            &self.range_client
        } else {
            &self.client
        }
    }
}

pub(crate) fn map_reqwest_error(error: reqwest::Error) -> HttpError {
    let is_builder = error.is_builder();
    let is_decode = error.is_decode();
    // Reqwest's Display includes the complete request URL by default. Query values and embedded
    // credentials must not cross the transport-neutral error boundary or reach headless reports.
    let message = error.without_url().to_string();

    if is_builder {
        HttpError::invalid_request(message)
    } else if is_decode {
        HttpError::invalid_response(message)
    } else {
        HttpError::network(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_builds_both_clients() {
        let client = RequestClient::try_new("postman-request-test/0.1.0")
            .expect("the built-in client configuration should be valid");

        assert_eq!(
            client.max_response_body_bytes(),
            DEFAULT_MAX_RESPONSE_BODY_BYTES
        );
    }

    #[test]
    fn invalid_caller_user_agent_returns_a_typed_error() {
        let error = match RequestClient::try_new("invalid\nuser-agent") {
            Ok(_) => panic!("invalid header characters must be rejected"),
            Err(error) => error,
        };

        assert!(matches!(error, HttpError::InvalidRequest(_)));
    }

    #[test]
    fn network_errors_do_not_expose_the_request_url() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("the operating system should reserve a local test port");
        let port = listener
            .local_addr()
            .expect("the local test listener should have an address")
            .port();
        drop(listener);
        let unreachable_url = format!("http://127.0.0.1:{port}/private-path?api_key=must-not-leak");
        let client = RequestClient::try_new("postman-request-test/0.1.0")
            .expect("the test client configuration should be valid");
        let error = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime should be available")
            .block_on(client.send_once(&Request::new(HttpMethod::GET, &unreachable_url)))
            .expect_err("a server dropped before the request should reject the connection");
        let message = error.to_string();

        assert!(!message.contains("private-path"));
        assert!(!message.contains("must-not-leak"));
        assert!(!message.contains(&unreachable_url));
    }
}
