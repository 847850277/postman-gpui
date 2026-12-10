use crate::RequestClient;
use postman_http::{
    request::{Request, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use std::sync::{Arc, OnceLock};

/// Hosts can execute pure flows without constructing a TLS client or cookie store.
#[derive(Clone)]
pub struct LazyRequestClient {
    client: Arc<OnceLock<Result<RequestClient, HttpError>>>,
    user_agent: String,
    stateless: bool,
}
impl LazyRequestClient {
    pub fn new(user_agent: &str) -> Self {
        Self {
            client: Arc::default(),
            user_agent: user_agent.into(),
            stateless: false,
        }
    }
    pub fn stateless(user_agent: &str) -> Self {
        Self {
            stateless: true,
            ..Self::new(user_agent)
        }
    }
    pub fn is_initialized(&self) -> bool {
        self.client.get().is_some()
    }
}
impl HttpTransport for LazyRequestClient {
    async fn execute(
        &self,
        request: Request,
        options: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let client = self.client.get_or_init(|| {
            if self.stateless {
                RequestClient::try_new_stateless(&self.user_agent)
            } else {
                RequestClient::try_new(&self.user_agent)
            }
        });
        match client {
            Ok(client) => client.execute(request, options).await,
            Err(error) => Err(error.clone()),
        }
    }
}
