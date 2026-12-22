use postman_http::request::{HttpMethod, Request, RequestBody};
use reqwest::{StatusCode, Url};

pub(crate) fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub(crate) fn apply_redirect_semantics(
    request: &mut Request,
    status: StatusCode,
    previous_url: &Url,
    next_url: Url,
) {
    let drop_payload = match status {
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND => request.method == HttpMethod::POST,
        StatusCode::SEE_OTHER => request.method != HttpMethod::HEAD,
        StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => false,
        _ => false,
    };

    if drop_payload {
        request.method = HttpMethod::GET;
        request.body = RequestBody::None;
        request.headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "content-type" | "content-length" | "content-encoding" | "transfer-encoding"
            )
        });
    }

    let cross_origin = previous_url.scheme() != next_url.scheme()
        || previous_url.host_str() != next_url.host_str()
        || previous_url.port_or_known_default() != next_url.port_or_known_default();
    if cross_origin {
        request.headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization" | "cookie" | "cookie2" | "proxy-authorization"
            )
        });
    }

    request.url = next_url.to_string();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentialed_request(url: &str) -> Request {
        let mut request = Request::new(HttpMethod::GET, url);
        request.headers = vec![
            ("Authorization".into(), "Bearer secret".into()),
            ("cOoKiE".into(), "sid=secret".into()),
            ("Cookie2".into(), "sid=secret".into()),
            ("Proxy-Authorization".into(), "Basic secret".into()),
            ("Accept".into(), "application/json".into()),
        ];
        request
    }

    #[test]
    fn cross_origin_redirects_strip_credentials_including_same_port_downgrades() {
        for (previous, next) in [
            ("https://example.com/", "http://example.com:443/"),
            ("https://example.com:8443/", "http://example.com:8443/"),
            ("http://example.com:8443/", "https://example.com:8443/"),
            ("https://example.com/", "https://other.example.com/"),
            ("https://example.com/", "https://example.com:8443/"),
        ] {
            let mut request = credentialed_request(previous);
            apply_redirect_semantics(
                &mut request,
                StatusCode::FOUND,
                &Url::parse(previous).unwrap(),
                Url::parse(next).unwrap(),
            );
            assert_eq!(
                request.headers,
                [("Accept".into(), "application/json".into())],
                "credentials leaked from {previous} to {next}"
            );
            assert_eq!(request.url, next);
        }
    }

    #[test]
    fn same_origin_redirects_preserve_credentials_with_explicit_default_ports() {
        for (previous, next) in [
            ("https://example.com/", "https://example.com:443/next"),
            ("http://example.com:80/", "http://example.com/next"),
        ] {
            let mut request = credentialed_request(previous);
            let headers = request.headers.clone();
            apply_redirect_semantics(
                &mut request,
                StatusCode::TEMPORARY_REDIRECT,
                &Url::parse(previous).unwrap(),
                Url::parse(next).unwrap(),
            );
            assert_eq!(request.headers, headers);
        }
    }

    const OLD: &str = "https://example.test/old";
    const NEW: &str = "https://example.test/new";

    /// A fresh request with a nonempty raw body, mixed-case payload headers, the given length or
    /// encoding header, and two unrelated `X-Tag` entries around them.
    fn payload_request(method: HttpMethod, framing: (&str, &str)) -> Request {
        let mut request = Request::new(method, OLD);
        request.add_header("X-Tag", "first");
        request.add_header("cOnTeNt-TyPe", "text/plain");
        request.add_header(framing.0, framing.1);
        request.add_header("Content-ENCODING", "identity");
        request.add_header("X-Tag", "second");
        request.set_body("payload");
        request
    }

    #[test]
    fn same_origin_redirects_drop_or_keep_the_payload_and_its_headers_together() {
        let framings = [("CONTENT-LENGTH", "7"), ("transfer-Encoding", "chunked")];
        let rows = [
            (
                StatusCode::MOVED_PERMANENTLY,
                HttpMethod::POST,
                HttpMethod::GET,
                false,
            ),
            (StatusCode::FOUND, HttpMethod::POST, HttpMethod::GET, false),
            (
                StatusCode::MOVED_PERMANENTLY,
                HttpMethod::PUT,
                HttpMethod::PUT,
                true,
            ),
            (
                StatusCode::FOUND,
                HttpMethod::PATCH,
                HttpMethod::PATCH,
                true,
            ),
            (
                StatusCode::SEE_OTHER,
                HttpMethod::GET,
                HttpMethod::GET,
                false,
            ),
            (
                StatusCode::SEE_OTHER,
                HttpMethod::HEAD,
                HttpMethod::HEAD,
                true,
            ),
            (
                StatusCode::TEMPORARY_REDIRECT,
                HttpMethod::POST,
                HttpMethod::POST,
                true,
            ),
            (
                StatusCode::PERMANENT_REDIRECT,
                HttpMethod::POST,
                HttpMethod::POST,
                true,
            ),
        ];

        for framing in framings {
            for (status, method, expected_method, keeps_payload) in rows {
                let case = format!("{method:?} after {status} with {}", framing.0);
                let original = payload_request(method, framing);
                let mut request = original.clone();

                apply_redirect_semantics(
                    &mut request,
                    status,
                    &Url::parse(OLD).unwrap(),
                    Url::parse(NEW).unwrap(),
                );

                assert_eq!(request.method, expected_method, "{case}");
                assert_eq!(request.url, NEW, "{case}");
                if keeps_payload {
                    assert_eq!(request.body, original.body, "{case}");
                    assert_eq!(request.headers, original.headers, "{case}");
                } else {
                    assert_eq!(request.body, RequestBody::None, "{case}");
                    assert_eq!(
                        request.headers,
                        [
                            ("X-Tag".to_owned(), "first".to_owned()),
                            ("X-Tag".to_owned(), "second".to_owned()),
                        ],
                        "{case}"
                    );
                }
            }
        }
    }

    #[test]
    fn chained_redirects_apply_to_the_request_left_by_the_previous_hop() {
        const MID: &str = "https://example.test/mid";
        const FINAL: &str = "https://example.test/final";
        let framings = [("CONTENT-LENGTH", "7"), ("transfer-Encoding", "chunked")];
        // (initial method, [(status, expected method, keeps payload) per hop])
        let chains = [
            (
                HttpMethod::DELETE,
                [
                    (StatusCode::SEE_OTHER, HttpMethod::GET, false),
                    (StatusCode::TEMPORARY_REDIRECT, HttpMethod::GET, false),
                ],
            ),
            (
                HttpMethod::OPTIONS,
                [
                    (StatusCode::FOUND, HttpMethod::OPTIONS, true),
                    (StatusCode::SEE_OTHER, HttpMethod::GET, false),
                ],
            ),
        ];

        for framing in framings {
            for (method, hops) in chains {
                let original = payload_request(method, framing);
                let mut request = original.clone();
                let mut previous = OLD;

                for (hop, (status, expected_method, keeps_payload)) in hops.iter().enumerate() {
                    let next = if hop == 0 { MID } else { FINAL };
                    let case = format!(
                        "{method:?} chain hop {} ({status}) with {}",
                        hop + 1,
                        framing.0
                    );
                    apply_redirect_semantics(
                        &mut request,
                        *status,
                        &Url::parse(previous).unwrap(),
                        Url::parse(next).unwrap(),
                    );

                    assert_eq!(request.method, *expected_method, "{case}");
                    assert_eq!(request.url, next, "{case}");
                    if *keeps_payload {
                        assert_eq!(request.body, original.body, "{case}");
                        assert_eq!(request.headers, original.headers, "{case}");
                    } else {
                        assert_eq!(request.body, RequestBody::None, "{case}");
                        assert_eq!(
                            request.headers,
                            [
                                ("X-Tag".to_owned(), "first".to_owned()),
                                ("X-Tag".to_owned(), "second".to_owned()),
                            ],
                            "{case}"
                        );
                    }
                    previous = next;
                }
            }
        }
    }
}
