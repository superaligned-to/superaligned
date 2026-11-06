//! The replay/diff runner: send a journal's requests to a target engine and
//! compare the answers.
//!
//! Two flows share one client and one comparator:
//!
//! - [`Runner::replay_golden`]: the fixture flow: every entry must carry a recorded
//!   response; the live answer is compared against it under the entry's
//!   normalization.
//! - [`Runner::differential`]: the shadow flow: the same requests go to two engines
//!   (Node and Rust) and their answers are compared against each other; no
//!   recording is involved.
//!
//! Discipline the runner keeps and the caller must keep:
//!
//! - **One writer at a time.** The runner only targets a base URL, so the
//!   single-writer rule is the caller's: the Rust engine must be pointed at a
//!   *snapshot copy* of the store, never the live one (the fixture server in
//!   the lane boots on a throwaway temp directory).
//! - **No redirects.** `reqwest`'s redirect follower is disabled: a 3xx is
//!   part of the response contract, so it is compared, not followed. The Node
//!   recorder uses `redirect: "manual"` for the same reason.
//! - **Credentials come from the caller**, substituted into `<secret:NAME>`
//!   references at send time; a missing value aborts the run rather than
//!   sending a placeholder.

use std::collections::BTreeMap;
use std::time::Duration;

use memory_core::js_json::JsonValue;
use reqwest::Client;
use reqwest::redirect::Policy;

use crate::diff::{Diff, compare_response};
use crate::journal::{Body, Journal, Request, Response, substitute_secrets};

/// The headers a replay compares when the golden side does not record its own
/// set (the A/B flow): the wire contract's named set. Deliberately small —
/// framework noise (`date`, `connection`, `keep-alive`, `transfer-encoding`)
/// is never asserted.
pub const NAMED_HEADERS: [&str; 7] = [
    "content-type",
    "cache-control",
    "location",
    "x-next-cursor",
    "x-total-count",
    "x-page-limit",
    "access-control-expose-headers",
];

/// One engine to send to.
#[derive(Clone, Debug)]
pub struct Target {
    pub name: String,
    pub base_url: String,
    pub secrets: BTreeMap<String, String>,
}

impl Target {
    #[must_use]
    pub fn new(name: &str, base_url: &str) -> Self {
        Target {
            name: name.to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            secrets: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_secret(mut self, name: &str, value: &str) -> Self {
        self.secrets.insert(name.to_owned(), value.to_owned());
        self
    }
}

/// A run failure that is not a divergence: unreachable target, unreadable
/// fixture, unresolved secret.
#[derive(Debug)]
pub struct ReplayError {
    message: String,
}

impl ReplayError {
    fn new(message: impl Into<String>) -> Self {
        ReplayError {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ReplayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ReplayError {}

/// What one entry did: matched, diverged, or failed to run.
#[derive(Clone, Debug)]
pub struct EntryOutcome {
    pub name: String,
    pub diffs: Vec<Diff>,
    /// Set when the request could not be run at all (timeout, reset).
    pub error: Option<String>,
}

impl EntryOutcome {
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.error.is_none() && self.diffs.is_empty()
    }
}

/// Installs the workspace's `ring` crypto provider as the process default.
/// `reqwest` is built with `rustls-no-provider` (the root Cargo.toml's choice:
/// aws-lc-rs stays out of the graph), and its client build panics without a
/// process default, so every entry point that builds a client calls this
/// first. Idempotent: a second install is a no-op error that is ignored.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The runner: one pooled client, one timeout.
pub struct Runner {
    client: Client,
    timeout: Duration,
}

impl Runner {
    pub fn new(timeout: Duration) -> Result<Self, ReplayError> {
        install_crypto_provider();
        let client = Client::builder()
            .timeout(timeout)
            .redirect(Policy::none())
            .build()
            .map_err(|error| {
                ReplayError::new(format!("could not build the HTTP client: {error}"))
            })?;
        Ok(Runner { client, timeout })
    }

    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Sends one request, substituting the target's secrets, and reads the
    /// answer back as a [`Response`]. The JSON body is parsed when it parses;
    /// otherwise the bytes stay text, so a shape change (JSON → HTML) shows up
    /// as a kind mismatch rather than a parse crash.
    pub async fn send(
        &self,
        target: &Target,
        request: &Request,
        header_set: &[String],
    ) -> Result<Response, ReplayError> {
        let mut resolve = |name: &str| -> Result<String, String> {
            target
                .secrets
                .get(name)
                .cloned()
                .ok_or_else(|| format!("target {} has no value for it", target.name))
        };
        let path = substitute_secrets(&request.path, &mut resolve).map_err(|error| {
            ReplayError::new(format!("{} {}: {error}", request.method, request.path))
        })?;
        let url = format!("{}{}", target.base_url, path);

        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| ReplayError::new(format!("bad method {}: {error}", request.method)))?;
        let mut builder = self.client.request(method, &url);
        for (name, value) in &request.headers {
            let value = substitute_secrets(value, &mut resolve)
                .map_err(|error| ReplayError::new(format!("header {name} for {url}: {error}")))?;
            builder = builder.header(name, value);
        }
        if let Some(body) = &request.body {
            let text = substitute_json_secrets(body, &mut resolve)
                .map_err(|error| ReplayError::new(format!("body for {url}: {error}")))?;
            builder = builder
                .header("content-type", "application/json")
                .body(text.to_json_string());
        }
        let answer = builder.send().await.map_err(|error| {
            let kind = if error.is_connect() || error.is_timeout() {
                "unreachable"
            } else {
                "request failed"
            };
            ReplayError::new(format!("{kind}: {} {url}: {error}", request.method))
        })?;
        let status = answer.status().as_u16();
        let headers = answer.headers().clone();
        let bytes = answer
            .bytes()
            .await
            .map_err(|error| ReplayError::new(format!("reading {url}: {error}")))?;

        let mut recorded = Vec::new();
        for name in header_set {
            if let Some(value) = headers.get(name.as_str()) {
                recorded.push((
                    name.clone(),
                    value.to_str().unwrap_or_default().trim().to_owned(),
                ));
            }
        }
        let body = if bytes.is_empty() {
            Body::Empty
        } else {
            match std::str::from_utf8(&bytes) {
                Ok(text) => match JsonValue::from_json_str(text) {
                    Ok(value) => Body::Json(value),
                    Err(_) => Body::Text(text.to_owned()),
                },
                Err(_) => Body::Text(String::from_utf8_lossy(&bytes).into_owned()),
            }
        };
        Ok(Response {
            status,
            headers: recorded,
            body,
        })
    }

    /// The fixture flow. Every entry in `journal` must carry a recorded
    /// response; a journey entry here is a usage error, not a skip.
    pub async fn replay_golden(
        &self,
        journal: &Journal,
        target: &Target,
    ) -> Result<Vec<EntryOutcome>, ReplayError> {
        let mut outcomes = Vec::new();
        for entry in &journal.entries {
            let Some(golden) = &entry.response else {
                return Err(ReplayError::new(format!(
                    "{} has no recorded response; use `diff` for a journey",
                    entry.name
                )));
            };
            let header_set: Vec<String> = golden
                .headers
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            let actual = self.send(target, &entry.request, &header_set).await?;
            outcomes.push(EntryOutcome {
                name: entry.name.clone(),
                diffs: compare_response(golden, &actual, &entry.normalize),
                error: None,
            });
        }
        Ok(outcomes)
    }

    /// The shadow flow: the same requests to two engines, their answers
    /// compared against each other (the left side names the header set, like a
    /// recording would).
    pub async fn differential(
        &self,
        journal: &Journal,
        left: &Target,
        right: &Target,
    ) -> Result<Vec<EntryOutcome>, ReplayError> {
        let header_set: Vec<String> = NAMED_HEADERS
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let mut outcomes = Vec::new();
        for entry in &journal.entries {
            let left_answer = self.send(left, &entry.request, &header_set).await?;
            let right_answer = self.send(right, &entry.request, &header_set).await?;
            outcomes.push(EntryOutcome {
                name: entry.name.clone(),
                diffs: compare_response(&left_answer, &right_answer, &entry.normalize),
                error: None,
            });
        }
        Ok(outcomes)
    }
}

/// Substitutes secret references in every string of a JSON body.
fn substitute_json_secrets(
    value: &JsonValue,
    resolve: &mut impl FnMut(&str) -> Result<String, String>,
) -> Result<JsonValue, String> {
    Ok(match value {
        JsonValue::String(text) => JsonValue::String(substitute_secrets(text, resolve)?),
        JsonValue::Array(items) => JsonValue::Array(
            items
                .iter()
                .map(|item| substitute_json_secrets(item, resolve))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .iter()
                .map(|(key, item)| {
                    Ok((
                        substitute_secrets(key, resolve)?,
                        substitute_json_secrets(item, resolve)?,
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?,
        ),
        scalar => scalar.clone(),
    })
}

/// The patch report for one run.
#[must_use]
pub fn render_outcomes(
    journal: &str,
    source: &str,
    target: &str,
    outcomes: &[EntryOutcome],
) -> String {
    let mut out = crate::diff::render_header(journal, source, target);
    for outcome in outcomes {
        match &outcome.error {
            Some(error) => {
                out.push_str(&format!("  FAILED     {}  {error}\n", outcome.name));
            }
            None => out.push_str(&crate::diff::render_patches(&outcome.name, &outcome.diffs)),
        }
    }
    let failed = outcomes.iter().filter(|outcome| !outcome.is_ok()).count();
    let divergences: usize = outcomes
        .iter()
        .map(|outcome| outcome.diffs.len() + usize::from(outcome.error.is_some()))
        .sum();
    out.push_str(&crate::diff::render_verdict(
        outcomes.len(),
        failed,
        divergences,
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Entry, Normalize, Oracle, Request};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A one-response HTTP/1.1 server. Hand-written so a test can assert the
    /// client's parsing of status, headers, content-length and chunked bodies
    /// without depending on an HTTP server crate.
    async fn one_shot_server(response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let address = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("{error}"));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let response = response.to_owned();
                tokio::spawn(async move {
                    let mut buffer = [0_u8; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });
        format!("http://{address}")
    }

    fn journal_with(path: &str) -> Journal {
        Journal {
            version: crate::journal::JOURNAL_VERSION,
            generated_by: "test".to_owned(),
            scenario: "test".to_owned(),
            oracle: Oracle::default(),
            corpus: crate::journal::Corpus::default(),
            entries: vec![Entry {
                name: "GET /x".to_owned(),
                request: Request {
                    method: "GET".to_owned(),
                    path: path.to_owned(),
                    headers: Vec::new(),
                    body: None,
                },
                response: Some(Response {
                    status: 200,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: Body::Json(
                        JsonValue::from_json_str(r#"{"ok":true}"#)
                            .unwrap_or_else(|error| panic!("{error}")),
                    ),
                }),
                normalize: Normalize::default(),
            }],
        }
    }

    #[tokio::test]
    async fn a_golden_replays_and_matches() {
        let base = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let journal = journal_with("/x");
        let outcomes = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
    }

    #[tokio::test]
    async fn a_changed_field_diverges_with_its_path() {
        let base = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\n\r\n{\"ok\":false}",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let journal = journal_with("/x");
        let outcomes = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(outcomes[0].diffs.len(), 1);
        assert_eq!(outcomes[0].diffs[0].path, "body.ok");
        let report = render_outcomes("j.json", "source", "target", &outcomes);
        assert!(report.contains("body.ok"), "{report}");
        assert!(report.contains("failed - 1 divergence"), "{report}");
    }

    #[tokio::test]
    async fn a_chunked_body_is_read_whole() {
        let base = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\nb\r\n{\"ok\":true}\r\n0\r\n\r\n",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let journal = journal_with("/x");
        let outcomes = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
    }

    #[tokio::test]
    async fn a_redirect_is_compared_not_followed() {
        let base = one_shot_server(
            "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\n\r\n",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let journal = journal_with("/x");
        let outcomes = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            outcomes[0].diffs[0].reason,
            crate::diff::Reason::StatusMismatch
        );
    }

    #[tokio::test]
    async fn an_unreachable_target_fails_with_its_reason() {
        let runner =
            Runner::new(Duration::from_millis(500)).unwrap_or_else(|error| panic!("{error}"));
        let journal = journal_with("/x");
        // Port 1 on loopback: nothing listens, the connect is refused fast.
        let error = runner
            .replay_golden(&journal, &Target::new("node", "http://127.0.0.1:1"))
            .await
            .err()
            .unwrap_or_else(|| panic!("an unreachable target must fail the run"));
        assert!(error.to_string().contains("unreachable"), "{error}");
    }

    #[tokio::test]
    async fn a_journey_cannot_be_replayed_as_a_golden() {
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let mut journal = journal_with("/x");
        journal.entries[0].response = None;
        let error = runner
            .replay_golden(&journal, &Target::new("node", "http://127.0.0.1:1"))
            .await
            .err()
            .unwrap_or_else(|| panic!("a journey must be refused"));
        assert!(
            error.to_string().contains("no recorded response"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn secrets_are_substituted_and_a_missing_one_refuses() {
        let base = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let mut journal = journal_with("/x?token=<secret:token>");
        journal.entries[0]
            .response
            .as_mut()
            .unwrap_or_else(|| panic!("golden"))
            .headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        // The substitute happens before the URL is built; an unresolved name
        // aborts the run rather than sending the placeholder.
        let error = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .err()
            .unwrap_or_else(|| panic!("an unresolved secret must fail"));
        assert!(error.to_string().contains("token"), "{error}");

        let target = Target::new("node", &base).with_secret("token", "abc");
        let outcomes = runner
            .replay_golden(&journal, &target)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
    }

    #[tokio::test]
    async fn two_engines_are_compared_against_each_other() {
        let agreeing = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\n\r\n{\"ok\":true}",
        )
        .await;
        let disagreeing = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 12\r\n\r\n{\"ok\":false}",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let mut journal = journal_with("/x");
        journal.entries[0].response = None;

        let outcomes = runner
            .differential(
                &journal,
                &Target::new("node", &agreeing),
                &Target::new("rust", &agreeing),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);

        let outcomes = runner
            .differential(
                &journal,
                &Target::new("node", &agreeing),
                &Target::new("rust", &disagreeing),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(outcomes[0].diffs[0].path, "body.ok");
    }

    #[tokio::test]
    async fn the_named_header_set_is_the_golden_s_and_unrecorded_headers_are_not_asserted() {
        let base = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-next-cursor: \r\nx-unrecorded: noise\r\ncontent-length: 11\r\n\r\n{\"ok\":true}",
        )
        .await;
        let runner = Runner::new(Duration::from_secs(5)).unwrap_or_else(|error| panic!("{error}"));
        let mut journal = journal_with("/x");
        // The golden names its set: content-type and an empty cursor (`?? ""`),
        // never the framework's own headers.
        journal.entries[0]
            .response
            .as_mut()
            .unwrap_or_else(|| panic!("golden"))
            .headers = vec![
            ("content-type".to_owned(), "application/json".to_owned()),
            ("x-next-cursor".to_owned(), String::new()),
        ];
        let outcomes = runner
            .replay_golden(&journal, &Target::new("node", &base))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            outcomes[0].is_ok(),
            "an empty recorded cursor must match and `x-unrecorded` is not asserted: {:?}",
            outcomes[0]
        );
    }
}
