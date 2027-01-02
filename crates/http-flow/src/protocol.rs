//! Shared signing and response checks. Expectations are resolved by the caller.
use crate::{ExpectedError, JsonTemplate, TextTemplate};
use postman_http::{
    request::{Request, RequestBody},
    HttpError, HttpResponse,
};
use serde_json::Value;

pub use crate::inspection::HttpInspector;
pub use crate::json_path::JsonPath;
pub use crate::model::validate_signature_param;
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledCheck<J = JsonTemplate, T = TextTemplate> {
    Status(u16),
    JsonValue { path: JsonPath, expected: J },
    HeaderExists { name: String },
    HeaderContains { name: String, expected: T },
    BodyContains { expected: T },
    Redirects(usize),
    Error(ExpectedError),
}

pub fn sign_request(request: &mut Request, secret: &str, param: &str) -> Result<(), String> {
    crate::model::validate_signature_param(param)?;
    let mut url =
        url::Url::parse(&request.url).map_err(|error| format!("invalid signing URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("signing requires an absolute HTTP(S) URL".into());
    }
    // The transport uses the same URL serialization. Do not decode/re-encode query pairs,
    // reorder parameters or include a fragment, which is never sent over HTTP.
    url.set_fragment(None);
    let body = match &request.body {
        RequestBody::None => "",
        RequestBody::UrlEncoded(body) => body.as_str(),
        _ => return Err("hmac_sha256 requires an empty or url_encoded body".into()),
    };
    if url.query_pairs().any(|(name, _)| name == param)
        || url::form_urlencoded::parse(body.as_bytes()).any(|(name, _)| name == param)
    {
        return Err("request already contains the configured signature parameter".into());
    }
    // Binance-style totalParams is query + form body, with no added separator.
    let payload = format!("{}{body}", url.query().unwrap_or(""));
    let signature = compute_hmac_sha256(secret, &payload);
    if let RequestBody::UrlEncoded(body) = &mut request.body {
        if !body.is_empty() {
            body.push('&');
        }
        body.push_str(&format!("{param}={signature}"));
        if !request
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            request.add_header("Content-Type", "application/x-www-form-urlencoded");
        }
    } else {
        let query = match url.query() {
            Some(query) if !query.is_empty() => format!("{query}&{param}={signature}"),
            _ => format!("{param}={signature}"),
        };
        url.set_query(Some(&query));
    }
    request.url = url.to_string();
    Ok(())
}

pub struct CheckResult {
    pub description: String,
    pub success: bool,
    pub message: Option<String>,
}

pub fn inspect_check<J, T>(check: &CompiledCheck<J, T>, response: Option<&HttpResponse>) -> String {
    match check {
        CompiledCheck::Status(expected) => response.map_or_else(
            || format!("HTTP status · Expected {expected} · Response unavailable"),
            |r| format!("HTTP status · Expected {expected} · Actual {}", r.status),
        ),
        CompiledCheck::Redirects(expected) => response.map_or_else(
            || format!("Redirect count · Expected {expected} · Response unavailable"),
            |r| {
                format!(
                    "Redirect count · Expected {expected} · Actual {}",
                    r.redirect_chain
                        .iter()
                        .filter(|h| (300..400).contains(&h.status) && h.location.is_some())
                        .count()
                )
            },
        ),
        CompiledCheck::HeaderExists { .. } => "Header exists".into(),
        CompiledCheck::HeaderContains { .. } => "Header contains expected value".into(),
        CompiledCheck::BodyContains { .. } => "Body contains expected value".into(),
        CompiledCheck::JsonValue { .. } => "JSON value equals expected value".into(),
        CompiledCheck::Error(expected) => format!(
            "Transport error · Expected {}{}",
            expected_error_name(*expected),
            if response.is_some() {
                " · Received HTTP response"
            } else {
                ""
            }
        ),
    }
}

pub fn evaluate_check<J, T>(
    check: &CompiledCheck<J, T>,
    response: &HttpResponse,
    expected: impl Fn() -> Result<Value, String>,
) -> CheckResult {
    match check {
        CompiledCheck::Status(expected) => {
            let success = response.status == *expected;
            CheckResult {
                description: format!("status == {expected}"),
                success,
                message: (!success).then(|| {
                    format!(
                        "response status was {}, expected {expected}",
                        response.status
                    )
                }),
            }
        }
        CompiledCheck::Redirects(expected) => {
            let count = response
                .redirect_chain
                .iter()
                .filter(|hop| (300..400).contains(&hop.status) && hop.location.is_some())
                .count();
            let success = count == *expected;
            CheckResult {
                description: format!("redirects == {expected}"),
                success,
                message: (!success)
                    .then(|| format!("response redirect count was {count}, expected {expected}")),
            }
        }
        CompiledCheck::HeaderExists { name } => {
            let success = response
                .headers
                .iter()
                .any(|(actual_name, _)| actual_name.eq_ignore_ascii_case(name));
            CheckResult {
                description: format!("header \"{name}\" exists"),
                success,
                message: (!success).then(|| format!("response header \"{name}\" was not present")),
            }
        }
        CompiledCheck::HeaderContains { name, .. } => {
            let description = format!("header \"{name}\" contains expected value");
            let outcome = (|| {
                let expected = value_as_text(&expected()?);
                let matches = response.headers.iter().any(|(actual_name, value)| {
                    actual_name.eq_ignore_ascii_case(name) && value.contains(&expected)
                });
                if matches {
                    Ok(())
                } else {
                    Err("response header did not contain the expected value".to_owned())
                }
            })();
            CheckResult {
                description,
                success: outcome.is_ok(),
                message: outcome.err(),
            }
        }
        CompiledCheck::BodyContains { .. } => {
            let description = "body contains expected value".to_owned();
            let outcome = (|| {
                let expected = value_as_text(&expected()?);
                if response.body.contains(&expected) {
                    Ok(())
                } else {
                    Err("response body did not contain the expected value".to_owned())
                }
            })();
            CheckResult {
                description,
                success: outcome.is_ok(),
                message: outcome.err(),
            }
        }
        CompiledCheck::Error(expected) => CheckResult {
            description: format!("error == {}", expected_error_name(*expected)),
            success: false,
            message: Some("request completed without the expected transport error".to_owned()),
        },
        CompiledCheck::JsonValue { path, .. } => evaluate_json_check(path, response, || {
            let expected = expected()?;
            Ok(move |actual: &Value| actual == &expected)
        }),
    }
}

/// Resolve a JSONPath check using the host's value comparison semantics.
pub fn evaluate_json_check<C: FnOnce(&Value) -> bool>(
    path: &crate::json_path::JsonPath,
    response: &HttpResponse,
    comparison: impl FnOnce() -> Result<C, String>,
) -> CheckResult {
    let description = format!("jsonpath {:?} == expected value", path.source());
    let outcome = (|| {
        let compare = comparison()?;
        let body = serde_json::from_str::<Value>(&response.body)
            .map_err(|_| "response body is not valid JSON".to_owned())?;
        let actual = path.resolve(&body)?;
        if compare(actual) {
            Ok(())
        } else {
            Err("JSONPath value did not equal the expected value".to_owned())
        }
    })();
    CheckResult {
        description,
        success: outcome.is_ok(),
        message: outcome.err(),
    }
}

pub fn evaluate_error_check<J, T>(check: &CompiledCheck<J, T>, error: &HttpError) -> CheckResult {
    match check {
        CompiledCheck::Error(expected) => {
            let success = expected_error_matches(*expected, error);
            CheckResult {
                description: format!("error == {}", expected_error_name(*expected)),
                success,
                message: (!success).then(|| {
                    "transport error kind did not equal the expected error kind".to_owned()
                }),
            }
        }
        check => CheckResult {
            description: check_description(check),
            success: false,
            message: Some(
                "request failed before this response check could be evaluated".to_owned(),
            ),
        },
    }
}

fn expected_error_matches(expected: ExpectedError, actual: &HttpError) -> bool {
    matches!(
        (expected, actual),
        (ExpectedError::Timeout, HttpError::Timeout { .. })
            | (
                ExpectedError::RedirectLimit,
                HttpError::RedirectLimitExceeded { .. }
            )
            | (ExpectedError::Network, HttpError::Network(_))
            | (
                ExpectedError::InvalidRequest,
                HttpError::EmptyUrl | HttpError::InvalidRequest(_)
            )
            | (
                ExpectedError::InvalidResponse,
                HttpError::InvalidResponse(_)
            )
            | (
                ExpectedError::ResponseTooLarge,
                HttpError::ResponseTooLarge { .. }
            )
            | (ExpectedError::Cancelled, HttpError::Cancelled)
    )
}

fn expected_error_name(error: ExpectedError) -> &'static str {
    match error {
        ExpectedError::Timeout => "timeout",
        ExpectedError::RedirectLimit => "redirect-limit",
        ExpectedError::Network => "network",
        ExpectedError::InvalidRequest => "invalid-request",
        ExpectedError::InvalidResponse => "invalid-response",
        ExpectedError::ResponseTooLarge => "response-too-large",
        ExpectedError::Cancelled => "cancelled",
    }
}

fn check_description<J, T>(check: &CompiledCheck<J, T>) -> String {
    match check {
        CompiledCheck::Status(expected) => format!("status == {expected}"),
        CompiledCheck::Redirects(expected) => format!("redirects == {expected}"),
        CompiledCheck::HeaderExists { name } => format!("header \"{name}\" exists"),
        CompiledCheck::HeaderContains { name, .. } => {
            format!("header \"{name}\" contains expected value")
        }
        CompiledCheck::BodyContains { .. } => "body contains expected value".to_owned(),
        CompiledCheck::JsonValue { path, .. } => {
            format!("jsonpath {:?} == expected value", path.source())
        }
        CompiledCheck::Error(expected) => format!("error == {}", expected_error_name(*expected)),
    }
}

fn compute_hmac_sha256(secret: &str, data: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC can take key of any size");
    mac.update(data.as_bytes());
    let result = mac.finalize();
    hex::encode(result.into_bytes())
}

fn value_as_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}
