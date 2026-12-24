use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::client::{Auth, Client};
use crate::error::Error;
use crate::ops::{Op, Verb};

pub(crate) const MAX_BODY_BYTES: usize = 1_000_000;
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct Call {
    op: Op,
    params: Vec<String>,
    query: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
    accept: &'static [u16],
}

impl Call {
    pub(crate) fn new(op: Op) -> Self {
        Self {
            op,
            params: Vec::new(),
            query: Vec::new(),
            body: None,
            accept: &[200],
        }
    }

    pub(crate) fn param(mut self, value: &str) -> Self {
        self.params.push(value.to_owned());
        self
    }

    pub(crate) fn query(mut self, query: Vec<(&'static str, String)>) -> Self {
        self.query.extend(query);
        self
    }

    pub(crate) fn accepting(mut self, statuses: &'static [u16]) -> Self {
        self.accept = statuses;
        self
    }

    pub(crate) fn json<B: Serialize + ?Sized>(mut self, body: &B) -> Result<Self, Error> {
        let bytes = serde_json::to_vec(body)
            .map_err(|_| Error::config("the request could not be encoded as json"))?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(Error::too_large(
                "the request body is over the 1000000 byte limit",
            ));
        }
        self.body = Some(bytes);
        Ok(self)
    }
}

fn with_bearer(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(token) => req.bearer_auth(token),
        None => req,
    }
}

impl Client {
    fn url(&self, call: &Call) -> Result<reqwest::Url, Error> {
        let mut url = self.cfg.base.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|()| Error::config("the base url cannot carry a path"))?;
            segments.pop_if_empty();
            let mut params = call.params.iter();
            for segment in call.op.path.split('/').filter(|s| !s.is_empty()) {
                if segment.starts_with('{') {
                    let value = params
                        .next()
                        .ok_or_else(|| Error::config("a path parameter is missing"))?;
                    segments.push(value);
                } else {
                    segments.push(segment);
                }
            }
        }
        if !call.query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(call.query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        Ok(url)
    }

    async fn token(&self, rejected: Option<&str>) -> Result<Option<String>, Error> {
        match &self.cfg.auth {
            None => Ok(None),
            Some(Auth::Fixed(token)) => Ok(Some(token.clone())),
            Some(Auth::Source(source)) => {
                source.token(rejected).await.map_err(Error::unauthenticated)
            }
        }
    }

    async fn send_raw(&self, call: Call, accept_header: &str) -> Result<(u16, Vec<u8>), Error> {
        let url = self.url(&call)?;
        let mut req = self
            .http
            .request(call.op.verb.method(), url)
            .timeout(self.cfg.timeout)
            .header(ACCEPT, accept_header);
        if let Some(origin) = &self.cfg.on_behalf_of {
            req = req.header("Superaligned-On-Behalf-Of", origin);
        }
        if let Some(traceparent) = &self.cfg.traceparent {
            req = req.header("traceparent", traceparent);
        }
        req = match call.body {
            Some(bytes) => req.header(CONTENT_TYPE, "application/json").body(bytes),
            None if call.op.verb != Verb::Get => req.header(CONTENT_TYPE, "application/json"),
            None => req,
        };
        let token = self.token(None).await?;
        let retry = req.try_clone();
        let mut res = with_bearer(req, token.as_deref())
            .send()
            .await
            .map_err(Error::transport)?;
        if res.status().as_u16() == 401
            && token.is_some()
            && let Some(req) = retry
        {
            let next = self.token(token.as_deref()).await?;
            if next.is_some() && next != token {
                res = with_bearer(req, next.as_deref())
                    .send()
                    .await
                    .map_err(Error::transport)?;
            }
        }
        let status = res.status().as_u16();
        let retry_after = res
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let mut buf = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(Error::transport)? {
            if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(Error::oversized_response());
            }
            buf.extend_from_slice(&chunk);
        }
        if call.accept.contains(&status) {
            return Ok((status, buf));
        }
        if (200..400).contains(&status) {
            return Err(Error::unexpected_status(status));
        }
        Err(Error::from_response(status, retry_after, &buf))
    }

    pub(crate) async fn send<T: DeserializeOwned>(&self, call: Call) -> Result<T, Error> {
        let (status, buf) = self.send_raw(call, "application/json").await?;
        serde_json::from_slice(&buf).map_err(|e| Error::decode(status, &e))
    }
}
