use std::net::IpAddr;

use bfm_core::scrub::scrub_text;
use bfm_service::config::Config;
use bfm_service::config::ingest::model_for;
use bfm_service::doctor::{is_throttle_message, sustained_rate_line};
use bfm_service::embeddings::{EmbedOpts, EmbeddingError, EmbeddingFailure, Embeddings};
use bfm_worker::agent::backend::chat::probe as probe_chat_tools;
use bfm_worker::llm::openai::OpenAiTransport;
use bfm_worker::llm::{CompleteRequest, Job, LlmClient, Tier, extract_json, user_message};
use serde_json::Value;
use url::Url;

use super::doctor::{DoctorOpts, probe_sustained_rate};

const SYNTHETIC: &str = "Extract the durable facts from this note. Reply with only JSON of the form {\"facts\":[{\"text\":\"...\"}]}.\n\nNote: The team standup moved to 10am on Tuesdays.";
const EMBED_TEXT: &str = "the team standup moved to 10am on Tuesdays";
const NO_DATA: &str = "synthetic input only; nothing from your memories or files is sent";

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
            Self::Config => {
                "check llm_base_url and the model name in bfm.toml, or run bfm init to choose them again"
            }
            Self::Credentials => "check the API key; setup does not change it",
            Self::Unavailable => "start or reach the service, then run bfm doctor --verify again",
            Self::Incompatible => {
                "pick a model that follows JSON instructions and supports tools, or set embedding_dimensions to the model's width"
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
    Failed {
        kind: Kind,
        detail: String,
        fix: String,
    },
    Skipped,
}

impl Outcome {
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Text {
        provider: &'static str,
        model: String,
    },
    Embed {
        model: String,
    },
}

pub struct Item {
    pub jobs: Vec<&'static str>,
    pub target: Target,
}

pub struct Deps<'a> {
    pub opts: &'a DoctorOpts,
    pub client: &'a (dyn Fn(&Config) -> Result<LlmClient, String> + Send + Sync),
    pub emb: Option<&'a dyn Embeddings>,
}

pub fn items(cfg: &Config) -> Vec<Item> {
    let base = bfm_service::config::effective(cfg);
    let mut out: Vec<Item> = Vec::new();
    for job in [Job::Extraction, Job::Judge] {
        let target = Target::Text {
            provider: cfg.llm_provider.as_str(),
            model: model_for(&base, job.as_str()),
        };
        match out.iter_mut().find(|i| i.target == target) {
            Some(i) => i.jobs.push(job.as_str()),
            None => out.push(Item {
                jobs: vec![job.as_str()],
                target,
            }),
        }
    }
    if cfg.embedding_driver.as_str() != "none" {
        out.push(Item {
            jobs: vec!["embeddings"],
            target: Target::Embed {
                model: cfg.embedding_model.clone(),
            },
        });
    }
    out
}

fn label(i: &Item) -> String {
    let jobs = i.jobs.join(" + ");
    match &i.target {
        Target::Text { provider, model } => {
            format!("{jobs} {provider}/{}", shown(model))
        }
        Target::Embed { model } => format!("{jobs} {model}"),
    }
}

fn shown(model: &str) -> &str {
    if model.is_empty() { "default" } else { model }
}

fn serves_extraction(i: &Item) -> bool {
    i.jobs.contains(&"extraction")
}

fn probes_tools(i: &Item) -> bool {
    serves_extraction(i)
        && matches!(
            i.target,
            Target::Text {
                provider: "openai",
                ..
            }
        )
}

fn calls(i: &Item) -> usize {
    if probes_tools(i) { 2 } else { 1 }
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

pub fn disclose(cfg: &Config, items: &[Item], rate: bool, opts: &DoctorOpts) -> Vec<String> {
    let mut out = Vec::new();
    for i in items {
        let n = calls(i);
        let (model, dest, bill) = match &i.target {
            Target::Text {
                provider: "openai",
                model,
            } => {
                let (dest, local) = http_dest(&cfg.llm_base_url);
                (
                    model.clone(),
                    dest,
                    key_billing(local, cfg.llm_api_key.is_some()).to_owned(),
                )
            }
            Target::Text { provider, model } => (
                format!("the {} model", shown(model)),
                format!("the {provider} CLI"),
                format!("your {provider} login"),
            ),
            Target::Embed { model } => {
                let (dest, local) = http_dest(&cfg.embedding_base_url);
                (
                    model.clone(),
                    dest,
                    key_billing(local, cfg.embedding_api_key.is_some()).to_owned(),
                )
            }
        };
        let what = match n {
            1 => "1 call".to_owned(),
            n => format!("{n} calls"),
        };
        out.push(format!(
            "{}: {what} to {model}, {dest}, billing: {bill}",
            label(i)
        ));
    }
    if rate {
        out.push(format!(
            "rate sample: {} extra calls to {}",
            opts.rate_probe_calls,
            shown(&cfg.model_fast)
        ));
    }
    out.push(NO_DATA.to_owned());
    out
}

fn clip(s: &str) -> String {
    let t: String = scrub_text(s).chars().take(240).collect();
    t.trim().to_owned()
}

fn fail(kind: Kind, detail: &str) -> Outcome {
    Outcome::Failed {
        kind,
        detail: clip(detail),
        fix: kind.fix().to_owned(),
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
        "not logged in",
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

fn answers_facts(content: &str) -> bool {
    let Ok(v) = extract_json(content) else {
        return false;
    };
    v.get("facts").and_then(Value::as_array).is_some_and(|f| {
        !f.is_empty()
            && f.iter()
                .all(|x| x.get("text").and_then(Value::as_str).is_some())
    })
}

async fn text_route(cfg: &Config, i: &Item, model: &str, deps: &Deps<'_>) -> Outcome {
    let mut c = cfg.clone();
    c.model_fast = model.to_owned();
    c.model_deep = model.to_owned();
    let client = match (deps.client)(&c) {
        Ok(c) => c,
        Err(e) => return fail(Kind::Config, &e),
    };
    let req = CompleteRequest::new(Tier::Fast, vec![user_message(SYNTHETIC)]);
    let res = match client.complete(&req).await {
        Ok(r) => r,
        Err(e) => return fail(classify(&e.message), &e.message),
    };
    if !answers_facts(&res.content) {
        return fail(
            Kind::Incompatible,
            "the answer to the structured task was not JSON with facts[{text}]",
        );
    }
    let mut said = "answered the structured task".to_owned();
    if probes_tools(i) {
        bfm_service::tls::install_crypto_provider();
        let t = match OpenAiTransport::connect(&c.llm_base_url, c.llm_api_key.clone()) {
            Ok(t) => t,
            Err(e) => return fail(Kind::Config, &e.message),
        };
        if let Err(e) = probe_chat_tools(&t, model, u64::from(c.llm_timeout_ms)).await {
            return fail(
                classify(&e.message),
                &format!("tool calling: {}", e.message),
            );
        }
        said.push_str(" and accepted a tools request");
    }
    Outcome::Verified(said)
}

async fn embed_route(cfg: &Config, deps: &Deps<'_>) -> Outcome {
    let Some(emb) = deps.emb else {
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
    let mut said = format!("{width} dimensions");
    if deps.opts.ollama_keep_alive
        && let Some(w) = super::doctor::ollama::keep_alive_warning(
            &cfg.embedding_base_url,
            &cfg.embedding_model,
            (deps.opts.now)(),
        )
        .await
    {
        said.push_str(&format!("; warning: {w}"));
    }
    Outcome::Verified(said)
}

pub struct Run {
    pub items: Vec<Item>,
    pub res: Vec<Outcome>,
    pub out: Vec<String>,
    pub err: Vec<String>,
}

impl Run {
    pub fn pending(cfg: &Config) -> Self {
        let items = items(cfg);
        let res = items.iter().map(|_| Outcome::Skipped).collect();
        Self {
            items,
            res,
            out: Vec::new(),
            err: Vec::new(),
        }
    }

    pub fn failed(&self) -> bool {
        !self.err.is_empty() || self.res.iter().any(Outcome::is_failed)
    }
}

pub async fn run(cfg: &Config, items: Vec<Item>, rate: bool, deps: &Deps<'_>) -> Run {
    let mut res = Vec::new();
    for i in &items {
        res.push(match &i.target {
            Target::Embed { .. } => embed_route(cfg, deps).await,
            Target::Text { model, .. } => text_route(cfg, i, model, deps).await,
        });
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    if rate && !res.iter().any(Outcome::is_failed) {
        match (deps.client)(cfg) {
            Err(e) => err.push(format!("sustained rate: {}", clip(&e))),
            Ok(c) => {
                match probe_sustained_rate(&c, deps.opts.rate_probe_calls, &*deps.opts.now).await {
                    Ok(s) => {
                        out.push(sustained_rate_line(s));
                        if s.throttled > 0 {
                            err.push(format!(
                            "the provider throttled {} of {} calls at the projected extraction cadence",
                            s.throttled, s.attempted
                        ));
                        }
                    }
                    Err(m) => err.push(format!("sustained rate: {}", clip(&m))),
                }
            }
        }
    }
    Run {
        items,
        res,
        out,
        err,
    }
}

pub fn kinds(res: &[Outcome]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for r in res {
        if let Outcome::Failed { kind, .. } = r
            && !out.contains(&kind.as_str())
        {
            out.push(kind.as_str());
        }
    }
    out
}

pub fn line(i: &Item, r: &Outcome) -> String {
    match r {
        Outcome::Verified(d) => format!("{}: verified ({d})", label(i)),
        Outcome::Failed { kind, detail, fix } => format!(
            "{}: failed ({}): {detail}. Fix: {fix}",
            label(i),
            kind.as_str()
        ),
        Outcome::Skipped => format!(
            "{}: configured, not verified (run bfm doctor --verify)",
            label(i)
        ),
    }
}

impl Run {
    pub fn report(&self, out: &mut Vec<String>, err: &mut Vec<String>) {
        for (i, r) in self.items.iter().zip(&self.res) {
            if r.is_failed() {
                err.push(line(i, r));
            } else {
                out.push(line(i, r));
            }
        }
        out.extend(self.out.iter().cloned());
        err.extend(self.err.iter().cloned());
    }
}

#[cfg(test)]
mod tests;
