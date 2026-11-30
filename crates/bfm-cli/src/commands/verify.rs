use std::net::IpAddr;

use bfm_engine::core::scrub::scrub_text;
use bfm_engine::service::config::Config;
use bfm_engine::service::embeddings::{EmbedOpts, EmbeddingError, EmbeddingFailure, Embeddings};
use url::Url;

const EMBED_TEXT: &str = "the team standup moved to 10am on Tuesdays";
pub const NO_DATA: &str = "synthetic input only; nothing from your memories or files is sent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Config,
    Credentials,
    Unavailable,
    Incompatible,
    Throttled,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Credentials => "credentials",
            Self::Unavailable => "unavailable",
            Self::Incompatible => "incompatible",
            Self::Throttled => "throttled",
        }
    }

    fn fix(self) -> &'static str {
        match self {
            Self::Config => "check embedding_base_url and embedding_model in bfm.toml",
            Self::Credentials => "check embedding_api_key; setup does not change it",
            Self::Unavailable => "start or reach the service, then run bfm doctor --verify again",
            Self::Incompatible => {
                "pick an embedding model, or set embedding_dimensions to the model's width"
            }
            Self::Throttled => {
                "the provider is rate limiting; wait, then run bfm doctor --verify again"
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Verified(String),
    Failed { kind: Kind, detail: String },
    Skipped,
}

impl Outcome {
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

fn host_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw.trim()).ok()?;
    Some(u.host_str()?.trim_matches(['[', ']']).to_lowercase())
}

fn is_local(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Ok(IpAddr::V6(a)) => a.is_loopback(),
        Err(_) => false,
    }
}

fn http_dest(raw: &str) -> (String, bool) {
    match host_of(raw) {
        Some(h) if is_local(&h) => (format!("local ({h})"), true),
        Some(h) => (format!("remote ({h})"), false),
        None => ("an unreadable URL".to_owned(), false),
    }
}

fn key_billing(local: bool, key: bool) -> &'static str {
    if local {
        "none"
    } else if key {
        "API key"
    } else {
        "unknown"
    }
}

fn label(cfg: &Config) -> String {
    format!("embeddings {}", cfg.embedding_model)
}

pub fn disclose(cfg: &Config) -> String {
    let (dest, local) = http_dest(&cfg.embedding_base_url);
    format!(
        "{}: 1 call to {dest}, billing: {}",
        label(cfg),
        key_billing(local, cfg.embedding_api_key.is_some())
    )
}

fn fail(kind: Kind, detail: &str) -> Outcome {
    let clipped: String = scrub_text(detail).chars().take(240).collect();
    Outcome::Failed {
        kind,
        detail: clipped.trim().to_owned(),
    }
}

fn kind_of_status(s: u16) -> Option<Kind> {
    match s {
        401 | 403 => Some(Kind::Credentials),
        404 => Some(Kind::Config),
        429 => Some(Kind::Throttled),
        400 | 422 => Some(Kind::Incompatible),
        500 | 502 | 503 | 504 => Some(Kind::Unavailable),
        _ => None,
    }
}

fn classify(msg: &str) -> Kind {
    let m = msg.to_lowercase();
    let has = |ks: &[&str]| ks.iter().any(|k| m.contains(k));
    if is_throttle_message(msg) {
        Kind::Throttled
    } else if has(&[
        "401",
        "403",
        "unauthorized",
        "unauthenticated",
        "not authenticated",
        "invalid api key",
        "invalid_api_key",
        "incorrect api key",
    ]) {
        Kind::Credentials
    } else if has(&[
        "404",
        "not found",
        "does not exist",
        "invalid url",
        "relative url",
    ]) {
        Kind::Config
    } else if has(&["400", "422", "not supported", "unsupported"]) {
        Kind::Incompatible
    } else {
        Kind::Unavailable
    }
}

fn embed_kind(e: &EmbeddingError) -> Kind {
    if let Some(k) = e.status.and_then(kind_of_status) {
        return k;
    }
    match e.kind {
        EmbeddingFailure::Malformed | EmbeddingFailure::DimensionMismatch => Kind::Incompatible,
        EmbeddingFailure::Rejected => classify(&e.message),
        EmbeddingFailure::Unreachable | EmbeddingFailure::Cancelled => Kind::Unavailable,
    }
}

pub async fn run(cfg: &Config, emb: Option<&dyn Embeddings>) -> Outcome {
    let Some(emb) = emb else {
        return fail(Kind::Config, "no embedding client for this configuration");
    };
    let texts = vec![EMBED_TEXT.to_owned()];
    let v = match emb.embed(&texts, EmbedOpts::default()).await {
        Ok(v) => v,
        Err(e) => return fail(embed_kind(&e), &e.message),
    };
    let width = v.first().map_or(0, Vec::len);
    if width == 0 {
        return fail(Kind::Incompatible, "the model returned no vector");
    }
    if v.iter().flatten().any(|x| !x.is_finite()) {
        return fail(Kind::Incompatible, "the model returned non-finite values");
    }
    if let Some(d) = cfg.embedding_dimensions
        && d as usize != width
    {
        return fail(
            Kind::Incompatible,
            &format!("the model returns {width} dimensions but embedding_dimensions is {d}"),
        );
    }
    Outcome::Verified(format!("{width} dimensions"))
}

pub fn line(cfg: &Config, r: &Outcome) -> String {
    let label = label(cfg);
    match r {
        Outcome::Verified(d) => format!("{label}: verified ({d})"),
        Outcome::Failed { kind, detail } => format!(
            "{label}: failed ({}): {detail}. Fix: {}",
            kind.as_str(),
            kind.fix()
        ),
        Outcome::Skipped => format!("{label}: configured, not verified (run bfm doctor --verify)"),
    }
}

fn is_throttle_message(message: &str) -> bool {
    let lowered = message.to_lowercase();
    if lowered.contains("429") || lowered.contains("too many requests") || lowered.contains("quota")
    {
        return true;
    }
    if let Some(position) = lowered.find("rate") {
        let after = &lowered[position + 4..];
        if let Some(limit) = after.find("limit") {
            return limit <= 1;
        }
    }
    false
}

#[cfg(test)]
mod tests;
