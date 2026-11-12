use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;

use crate::error::Error;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Config {
    pub(crate) base: Url,
    pub(crate) bearer: Option<String>,
    pub(crate) namespace: Option<String>,
    pub(crate) timeout: Duration,
}

/// A handle to one BFM server.
///
/// A client is cheap to clone and shares one connection pool between its clones.
/// Each call makes one HTTP request. There are no retries, redirects or background
/// tasks.
#[derive(Clone)]
pub struct Client {
    pub(crate) http: reqwest::Client,
    pub(crate) cfg: Arc<Config>,
}

impl Client {
    /// Start building a client for the server at `base_url`, such as `http://127.0.0.1:8787`.
    pub fn builder(base_url: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            base_url: base_url.into(),
            bearer: None,
            namespace: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// A client for the same server that sends calls to another namespace.
    ///
    /// It shares the connection pool with this client.
    #[must_use]
    pub fn with_namespace(&self, namespace: impl Into<String>) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            namespace: Some(namespace.into()),
            timeout: self.cfg.timeout,
        };
        Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        }
    }

    /// A client for the same server with another timeout for each call.
    ///
    /// It shares the connection pool with this client.
    #[must_use]
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            namespace: self.cfg.namespace.clone(),
            timeout,
        };
        Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        }
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.cfg.base.as_str())
            .field("namespace", &self.cfg.namespace)
            .field("timeout", &self.cfg.timeout)
            .field("bearer", &self.cfg.bearer.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Settings for a [`Client`].
#[derive(Clone)]
pub struct ClientBuilder {
    base_url: String,
    bearer: Option<String>,
    namespace: Option<String>,
    timeout: Duration,
}

impl ClientBuilder {
    /// Send this bearer token with every call. A local server on loopback needs none.
    #[must_use]
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }

    /// Send calls to this namespace unless a call overrides it.
    #[must_use]
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Give each call this long to finish. The default is 30 seconds.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Check the settings and create the client. Nothing is sent.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Config`](crate::ErrorKind::Config) when the base URL is
    /// not an `http` or `https` URL without credentials, the namespace or token is
    /// empty, or the timeout is zero.
    pub fn build(self) -> Result<Client, Error> {
        let mut base = Url::parse(&self.base_url)
            .map_err(|_| Error::config("the base url is not a valid url"))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(Error::config("the base url must be an http or https url"));
        }
        if !base.username().is_empty() || base.password().is_some() {
            return Err(Error::config(
                "the base url must not carry credentials; use bearer",
            ));
        }
        base.set_query(None);
        base.set_fragment(None);
        if self.namespace.as_deref().is_some_and(str::is_empty) {
            return Err(Error::config("the namespace is empty"));
        }
        if self.bearer.as_deref().is_some_and(str::is_empty) {
            return Err(Error::config("the bearer token is empty"));
        }
        if self.timeout.is_zero() {
            return Err(Error::config("the timeout is zero"));
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("bfm-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(Error::transport)?;
        Ok(Client {
            http,
            cfg: Arc::new(Config {
                base,
                bearer: self.bearer,
                namespace: self.namespace,
                timeout: self.timeout,
            }),
        })
    }
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("namespace", &self.namespace)
            .field("timeout", &self.timeout)
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}
