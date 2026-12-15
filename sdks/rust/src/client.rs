use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;

use crate::error::Error;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn tls_config() -> rustls::ClientConfig {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    cfg
}

pub(crate) struct Config {
    pub(crate) base: Url,
    pub(crate) bearer: Option<String>,
    pub(crate) on_behalf_of: Option<String>,
    pub(crate) traceparent: Option<String>,
    pub(crate) graph: Option<String>,
    pub(crate) timeout: Duration,
}

fn validate_on_behalf_of(token_id: &str) -> Result<(), Error> {
    if token_id.is_empty() || token_id.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(Error::config(
            "on_behalf_of must be a non-empty token id of printable ASCII characters",
        ));
    }
    Ok(())
}

fn validate_traceparent(raw: &str) -> Result<(), Error> {
    if raw.is_empty() || raw.len() > 128 || raw.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(Error::config(
            "traceparent must be a non-empty ASCII header value",
        ));
    }
    Ok(())
}

#[derive(Clone)]
pub struct Client {
    pub(crate) http: reqwest::Client,
    pub(crate) cfg: Arc<Config>,
}

impl Client {
    pub fn new(base_url: impl Into<String>) -> Result<Self, Error> {
        Self::builder(base_url).build()
    }

    pub fn builder(base_url: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            base_url: base_url.into(),
            bearer: None,
            on_behalf_of: None,
            graph: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    #[must_use]
    pub fn default_graph(&self) -> &str {
        self.cfg.graph.as_deref().unwrap_or("default")
    }

    #[must_use]
    pub fn with_graph(&self, graph: impl Into<String>) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: self.cfg.on_behalf_of.clone(),
            traceparent: self.cfg.traceparent.clone(),
            graph: Some(graph.into()),
            timeout: self.cfg.timeout,
        };
        Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        }
    }

    #[must_use]
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: self.cfg.on_behalf_of.clone(),
            traceparent: self.cfg.traceparent.clone(),
            graph: self.cfg.graph.clone(),
            timeout,
        };
        Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        }
    }

    pub fn with_on_behalf_of(&self, token_id: impl Into<String>) -> Result<Self, Error> {
        let token_id = token_id.into();
        validate_on_behalf_of(&token_id)?;
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: Some(token_id),
            traceparent: self.cfg.traceparent.clone(),
            graph: self.cfg.graph.clone(),
            timeout: self.cfg.timeout,
        };
        Ok(Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        })
    }

    #[must_use]
    pub fn without_on_behalf_of(&self) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: None,
            traceparent: self.cfg.traceparent.clone(),
            graph: self.cfg.graph.clone(),
            timeout: self.cfg.timeout,
        };
        Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        }
    }

    pub fn with_traceparent(&self, traceparent: impl Into<String>) -> Result<Self, Error> {
        let traceparent = traceparent.into();
        validate_traceparent(&traceparent)?;
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: self.cfg.on_behalf_of.clone(),
            traceparent: Some(traceparent),
            graph: self.cfg.graph.clone(),
            timeout: self.cfg.timeout,
        };
        Ok(Self {
            http: self.http.clone(),
            cfg: Arc::new(cfg),
        })
    }

    #[must_use]
    pub fn without_traceparent(&self) -> Self {
        let cfg = Config {
            base: self.cfg.base.clone(),
            bearer: self.cfg.bearer.clone(),
            on_behalf_of: self.cfg.on_behalf_of.clone(),
            traceparent: None,
            graph: self.cfg.graph.clone(),
            timeout: self.cfg.timeout,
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
            .field("timeout", &self.cfg.timeout)
            .field("graph", &self.cfg.graph)
            .field("bearer", &self.cfg.bearer.as_ref().map(|_| "<redacted>"))
            .field("on_behalf_of", &self.cfg.on_behalf_of)
            .finish()
    }
}

#[derive(Clone)]
pub struct ClientBuilder {
    base_url: String,
    bearer: Option<String>,
    on_behalf_of: Option<String>,
    graph: Option<String>,
    timeout: Duration,
}

impl ClientBuilder {
    #[must_use]
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }

    #[must_use]
    pub fn on_behalf_of(mut self, token_id: impl Into<String>) -> Self {
        self.on_behalf_of = Some(token_id.into());
        self
    }

    #[must_use]
    pub fn graph(mut self, graph: impl Into<String>) -> Self {
        self.graph = Some(graph.into());
        self
    }

    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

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
        if self.bearer.as_deref().is_some_and(str::is_empty) {
            return Err(Error::config("the bearer token is empty"));
        }
        if let Some(token_id) = &self.on_behalf_of {
            validate_on_behalf_of(token_id)?;
        }
        if let Some(graph) = &self.graph
            && graph.trim().is_empty()
        {
            return Err(Error::config("the graph name is empty"));
        }
        if self.timeout.is_zero() {
            return Err(Error::config("the timeout is zero"));
        }
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config())
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("superaligned-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(Error::transport)?;
        Ok(Client {
            http,
            cfg: Arc::new(Config {
                base,
                bearer: self.bearer,
                on_behalf_of: self.on_behalf_of,
                traceparent: None,
                graph: self.graph,
                timeout: self.timeout,
            }),
        })
    }
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("timeout", &self.timeout)
            .field("graph", &self.graph)
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .field("on_behalf_of", &self.on_behalf_of)
            .finish_non_exhaustive()
    }
}
