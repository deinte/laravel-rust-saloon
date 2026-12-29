use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use laravel::http::client::PendingRequest as HttpRequest;
use laravel::http::client::reqwest::ClientBuilder;

type ConfigureTransport = Arc<dyn Fn(ClientBuilder) -> ClientBuilder + Send + Sync>;

/// Options for sending a request, which a connector or request returns from `default_config`.
///
/// ```
/// use std::time::Duration;
/// use saloon::Config;
///
/// let config = Config::new().timeout(Duration::from_secs(5));
/// ```
#[derive(Clone, Default)]
#[must_use]
pub struct Config {
    timeout: Option<Duration>,
    redact_url: bool,
    configure_transport: Vec<ConfigureTransport>,
}

impl Config {
    /// The options of the Laravel client that sends the request.
    pub fn new() -> Self {
        Self::default()
    }

    /// Wait this long for the whole response.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Keep the URL's path and query string out of logs and connection errors, for URLs that hold a secret.
    pub fn redact_url(mut self) -> Self {
        self.redact_url = true;
        self
    }

    /// Configure the reqwest transport, such as its proxy, certificates, or redirect policy.
    ///
    /// Laravel builds a new connection pool for each request configured this way. When every request of a connector
    /// needs the same transport, return a configured client from [`Connector::sender`](crate::Connector::sender)
    /// instead, so its requests share connections.
    pub fn configure_transport(
        mut self,
        configure: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    ) -> Self {
        self.configure_transport.push(Arc::new(configure));
        self
    }

    /// Take the other config's options where it sets them.
    pub fn merge(&mut self, other: Self) {
        self.timeout = other.timeout.or(self.timeout);
        self.redact_url |= other.redact_url;
        self.configure_transport.extend(other.configure_transport);
    }

    pub(crate) fn apply(&self, mut http: HttpRequest) -> HttpRequest {
        if let Some(timeout) = self.timeout {
            http = http.timeout(timeout);
        }
        if self.redact_url {
            http = http.redact_url();
        }

        self.configure_transport.iter().fold(http, |http, configure| {
            let configure = Arc::clone(configure);
            http.configure_transport(move |transport| configure(transport))
        })
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("timeout", &self.timeout)
            .field("redact_url", &self.redact_url)
            .finish_non_exhaustive()
    }
}
