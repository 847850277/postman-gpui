use crate::policy::HostSecurityPolicy;
use futures::future::{select, Either};
use futures_timer::Delay;
use postman_http::{
    request::{
        HttpMethod, MultipartValue, RedirectPolicy, Request, RequestBody, RequestOptions,
        MAX_REDIRECT_HOPS,
    },
    response::RedirectHop,
    HttpError, HttpResponse, HttpTransport,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

// Preserve the reason at the policy boundary before conversion to the public
// transport error. Never infer a denial by inspecting a driver's message.
const TARGET_DENIED: ExchangeError = ExchangeError::Denied("HTTP target denied by host policy");

enum ExchangeError {
    Denied(&'static str),
    Transport(HttpError),
}

impl From<HttpError> for ExchangeError {
    fn from(error: HttpError) -> Self {
        Self::Transport(error)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ExchangeFailure {
    Policy,
    Timeout,
    Transport,
}

/// Validate the rendered URL before every exchange, including redirects.
pub struct PolicyHttpTransport<T> {
    inner: T,
    policy: Arc<HostSecurityPolicy>,
    pub(crate) failure: Arc<Mutex<Option<ExchangeFailure>>>,
}
impl<T: HttpTransport> PolicyHttpTransport<T> {
    pub fn new(inner: T, policy: Arc<HostSecurityPolicy>) -> Self {
        Self {
            inner,
            policy,
            failure: Default::default(),
        }
    }
    fn allowed(&self, url: &Url) -> Result<bool, ExchangeError> {
        if !self.policy.domains.http || !url.username().is_empty() || url.password().is_some() {
            return Err(TARGET_DENIED);
        }
        self.policy
            .http_allowlist
            .iter()
            .find(|rule| rule.matches(url))
            .map(|rule| rule.allow_redirects)
            .ok_or(TARGET_DENIED)
    }
}
fn validate_spelling(raw: &str) -> Result<(), ExchangeError> {
    // URL normalization can discard empty userinfo and reinterpret backslashes.
    let scheme_end = raw.find([':', '/', '?', '#']);
    let authority = match scheme_end {
        Some(i) if raw.as_bytes()[i] == b':' => raw[i + 1..].strip_prefix("//"),
        _ => raw.strip_prefix("//"),
    };
    if raw
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
        || authority.is_some_and(|s| s.split(['/', '?', '#']).next().unwrap_or("").contains('@'))
    {
        return Err(TARGET_DENIED);
    }
    Ok(())
}

impl<T: HttpTransport> HttpTransport for PolicyHttpTransport<T> {
    async fn execute(
        &self,
        request: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let result = self.exchange(request, options).await;
        *self.failure.lock().expect("exchange classification") =
            result.as_ref().err().map(|e| match e {
                ExchangeError::Denied(_) => ExchangeFailure::Policy,
                ExchangeError::Transport(HttpError::Timeout { .. }) => ExchangeFailure::Timeout,
                ExchangeError::Transport(_) => ExchangeFailure::Transport,
            });
        result.map_err(|e| match e {
            ExchangeError::Denied(message) => HttpError::invalid_request(message),
            ExchangeError::Transport(error) => error,
        })
    }
}

impl<T: HttpTransport> PolicyHttpTransport<T> {
    async fn exchange(
        &self,
        mut request: Request,
        mut options: RequestOptions,
    ) -> Result<HttpResponse, ExchangeError> {
        let reads_file = match &request.body {
            RequestBody::File(_) => true,
            RequestBody::Multipart(parts) => parts
                .iter()
                .any(|p| matches!(p.value, MultipartValue::File { .. })),
            _ => false,
        };
        if reads_file {
            return Err(ExchangeError::Denied(
                "file request bodies are denied by host policy",
            ));
        }
        if request
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("host"))
        {
            return Err(TARGET_DENIED);
        }
        validate_spelling(&request.url)?;
        let mut url = Url::parse(&request.url).map_err(|_| TARGET_DENIED)?;
        let follow = options.redirect_policy == RedirectPolicy::Follow;
        let hops = options.max_redirect_hops.min(MAX_REDIRECT_HOPS);
        let cap = self.policy.budgets.max_request_timeout_ms;
        let timeout = options
            .timeout_ms
            .filter(|n| *n > 0)
            .unwrap_or(cap)
            .min(cap);
        options.timeout_ms = Some(timeout);
        options.redirect_policy = RedirectPolicy::DoNotFollow;
        // The cap covers the complete exchange even if the inner transport ignores its timeout.
        let exchange = async move {
            let mut chain = Vec::new();
            loop {
                let redirects = self.allowed(&url)?;
                request.url = url.to_string();
                let mut response = self.inner.execute(request.clone(), options).await?;
                let status = response.status;
                let location = response
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .map(|(_, v)| v);
                let Some(location) =
                    location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
                else {
                    if !chain.is_empty() {
                        chain.push(RedirectHop::terminal(status, url.to_string()));
                        response.redirect_chain = chain;
                    }
                    return Ok(response);
                };
                chain.push(RedirectHop::new(status, url.to_string(), Some(location)));
                if !follow || !redirects {
                    return Ok(response.with_redirect_chain(chain));
                }
                if chain.len() > hops as usize {
                    return Err(HttpError::RedirectLimitExceeded {
                        max_hops: hops,
                        chain: vec![],
                    }
                    .into());
                }
                validate_spelling(location)?;
                let next = url.join(location).map_err(|_| TARGET_DENIED)?;
                if next.origin() != url.origin() {
                    // Custom headers can carry credentials under arbitrary names.
                    request.headers.retain(|(name, _)| {
                        matches!(
                            name.to_ascii_lowercase().as_str(),
                            "accept" | "accept-language" | "content-type" | "user-agent"
                        )
                    });
                }
                if matches!(status, 301 | 302) && request.method == HttpMethod::POST
                    || status == 303 && request.method != HttpMethod::HEAD
                {
                    request.method = HttpMethod::GET;
                    request.body = RequestBody::None;
                    request.headers.retain(|(name, _)| {
                        !matches!(
                            name.to_ascii_lowercase().as_str(),
                            "content-type"
                                | "content-length"
                                | "content-encoding"
                                | "transfer-encoding"
                        )
                    });
                }
                url = next;
            }
        };
        match select(
            Delay::new(Duration::from_millis(timeout)),
            Box::pin(exchange),
        )
        .await
        {
            Either::Left(_) => Err(HttpError::Timeout {
                timeout_ms: timeout,
            }
            .into()),
            Either::Right((result, _)) => result,
        }
    }
}
