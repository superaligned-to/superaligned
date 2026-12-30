use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use aclp_hooks::cloud::{Bearer, SESSION_ENDED, is_cloud_target, learning_settings_url};
use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::config::{InferenceProvider, WorkerConfig};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_KEY_LEN: usize = 200;
const MAX_AGENT_LEN: usize = 80;
const MAX_CONTEXT_LEN: usize = 8_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub code: &'static str,
    pub message: String,
    pub retry_after: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    Held(Hold),
    Failed(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Held(hold) => &hold.message,
            Self::Failed(msg) => msg,
        })
    }
}

impl From<String> for SessionError {
    fn from(msg: String) -> Self {
        Self::Failed(msg)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    pub idx: usize,
    pub session: &'a str,
    pub agent: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub space: Option<&'a str>,
    pub source: &'a str,
    pub instructions: Option<&'a str>,
    pub text: &'a str,
}

#[derive(Serialize)]
struct LearnBody<'a> {
    id: String,
    session: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<&'a str>,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
    text: String,
}

fn clip(s: &str, max: usize) -> &str {
    let mut len = 0;
    let end = s
        .char_indices()
        .find(|(_, c)| {
            len += c.len_utf16();
            len > max
        })
        .map_or(s.len(), |(idx, _)| idx);
    &s[..end]
}

pub(crate) fn sha256_hex(text: &str) -> String {
    Sha256::digest(text)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn part_id(graph: &str, session: &str, idx: usize, text: &str) -> String {
    sha256_hex(&json!([graph, session, idx, text]).to_string())
}

#[derive(Clone, Debug)]
pub struct Cloud {
    http: reqwest::Client,
    server_url: String,
    token: Bearer,
    home: Option<PathBuf>,
}

impl Cloud {
    pub fn from_config(cfg: &WorkerConfig) -> Result<Option<Self>, String> {
        let InferenceProvider::Cloud { home } = &cfg.provider else {
            return Ok(None);
        };
        Self::new(&cfg.server_url, cfg.token.clone(), home.clone()).map(Some)
    }

    pub fn new(server_url: &str, token: Bearer, home: Option<PathBuf>) -> Result<Self, String> {
        Ok(Self {
            http: aclp_hooks::http::client_without_redirects()?,
            server_url: server_url.trim_end_matches('/').to_owned(),
            token,
            home,
        })
    }

    #[must_use]
    pub fn is_off(&self) -> bool {
        !is_cloud_target(self.home.as_deref(), &self.server_url, &self.token)
    }

    #[must_use]
    pub fn settings_url(&self) -> String {
        learning_settings_url(&self.server_url)
    }

    pub async fn learn(&self, graph: &str, part: &Part<'_>) -> Result<bool, SessionError> {
        let text = crate::scrub::scrub_text(part.text);
        let body = LearnBody {
            id: part_id(graph, part.session, part.idx, &text),
            session: clip(part.session, MAX_KEY_LEN),
            agent: part.agent.map(|a| clip(a, MAX_AGENT_LEN)),
            workspace: part.workspace.map(|w| clip(w, MAX_KEY_LEN)),
            space: part.space,
            source: clip(&crate::scrub::scrub_text(part.source), MAX_CONTEXT_LEN).to_owned(),
            instructions: part
                .instructions
                .map(|i| clip(&crate::scrub::scrub_text(i), MAX_CONTEXT_LEN).to_owned()),
            text,
        };
        let req = self
            .http
            .post(format!("{}/v1/graphs/{graph}/learn", self.server_url))
            .timeout(TIMEOUT)
            .json(&body);
        let res = self
            .token
            .send_signed_in(req)
            .await
            .map_err(|e| SessionError::Held(self.unsent(&e)))?
            .ok_or_else(|| SessionError::Held(self.signed_out()))?;
        let status = res.status();
        if matches!(status, StatusCode::OK | StatusCode::ACCEPTED) {
            let raw = crate::read_bounded_error_body(res).await;
            let doc = serde_json::from_str::<Value>(&raw).unwrap_or_default();
            return Ok(doc["status"] != "failed");
        }
        let retry_after = res
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(crate::agent::parse_secs);
        let raw = crate::read_bounded_error_body(res).await;
        Err(self.refusal(status, retry_after, &raw))
    }

    fn unsent(&self, err: &str) -> Hold {
        if err == SESSION_ENDED {
            return self.signed_out();
        }
        let detail = crate::safe_detail(err, self.token.stored().as_deref());
        Hold {
            code: "unreachable",
            message: format!("{} could not be reached: {detail}", self.server_url),
            retry_after: None,
        }
    }

    fn signed_out(&self) -> Hold {
        Hold {
            code: "signed_out",
            message: format!(
                "{} does not accept the sign-in on this computer; run `superaligned login`",
                self.server_url
            ),
            retry_after: None,
        }
    }

    fn refusal(
        &self,
        status: StatusCode,
        retry_after: Option<Duration>,
        raw: &str,
    ) -> SessionError {
        let doc = serde_json::from_str::<Value>(raw).unwrap_or_default();
        let settings = self.settings_url();
        let detail = || crate::safe_detail(raw, self.token.stored().as_deref());
        let (code, message) = match (status.as_u16(), doc["code"].as_str().unwrap_or_default()) {
            (401, _) => return SessionError::Held(self.signed_out()),
            (400 | 413, _) | (402, "graph_read_only") | (404, "graph_not_found") => {
                return SessionError::Failed(format!(
                    "Superaligned Cloud did not take this session (HTTP {}): {}",
                    status.as_u16(),
                    detail()
                ));
            }
            (_, "no_ai_provider") => (
                "no_ai_provider",
                format!("no AI provider is connected for learning; connect one at {settings}"),
            ),
            (_, "learning_paused") => (
                "learning_paused",
                format!("learning is paused; turn it on again at {settings}"),
            ),
            (_, "learning_limit") => ("learning_limit", detail()),
            (_, "learning_problem") => ("learning_problem", detail()),
            (429, _) => (
                "backlog",
                "Superaligned Cloud has many sessions waiting".to_owned(),
            ),
            (404, _) => (
                "unsupported",
                format!(
                    "{} does not offer cloud learning; choose another provider with `superaligned config learning`",
                    self.server_url
                ),
            ),
            (n, _) => (
                "unavailable",
                format!("Superaligned Cloud cannot take sessions right now (HTTP {n})"),
            ),
        };
        SessionError::Held(Hold {
            code,
            message,
            retry_after,
        })
    }
}
