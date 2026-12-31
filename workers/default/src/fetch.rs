use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aclp_hooks::cloud::{Bearer, validate_endpoint_url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::agent::{
    ANTHROPIC_VERSION, CHECK, anthropic_messages_url, anthropic_with_prompt, chat_with_prompt,
    closed_harness, is_paused, out_of_credit, parse_secs, redact_secrets, task,
};
use crate::check::describe;
use crate::concurrency::{is_throttle_error, is_usage_limit};
use crate::config::{HarnessKind, InferenceProvider, ParseOutcome, parse_args, usage};
use crate::mcp::Mcp;

const TOKEN_ENV: &str = "SUPERALIGNED_FETCH_TOKEN";
const URL_ENV: &str = "SUPERALIGNED_FETCH_URL";
const DEFAULT_URL: &str = "https://platform.superaligned.to";
const OPENAI_URL: &str = "https://api.openai.com/v1";
const OPENAI_MODEL: &str = "gpt-6-luna";
const ALIVE_FILE: &str = "fetch-alive";

const ASK_TIMEOUT: Duration = Duration::from_secs(60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const LAST_ASK: Duration = Duration::from_secs(4);
const LAST_WORD: Duration = Duration::from_secs(4);
const GRACE: Duration = Duration::from_secs(180);

#[cfg(not(test))]
const SECOND: Duration = Duration::from_secs(1);
#[cfg(test)]
const SECOND: Duration = Duration::from_millis(5);
const MODEL_TIMEOUT: Duration = SECOND.saturating_mul(600);
const CHECK_LIMIT: Duration = SECOND.saturating_mul(120);
const MIN_WAIT: Duration = SECOND.saturating_mul(5);
const FIRST_RETRY: Duration = SECOND.saturating_mul(15);
const BUSY_WAIT: Duration = SECOND.saturating_mul(60);
const MAX_RETRY: Duration = SECOND.saturating_mul(300);
const REFUSED_WAIT: Duration = SECOND.saturating_mul(600);
const MAX_WAIT: Duration = SECOND.saturating_mul(3600);
const QUIET_MINUTES: u32 = 13;

const UNREAD: &str = "the model answered without using the memory tools";
const UNSAVED: &str = "the model ended without an answer and saved nothing";
const QUIET: &str = "the model used no memory tool for 13 minutes";
const TIMED_OUT: &str = " timed out";
const LIMITED: &str = "the rate limit of the model did not end";

#[derive(Clone, Debug)]
pub struct FetchConfig {
    pub url: String,
    pub token: String,
    pub provider: InferenceProvider,
    pub state_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Stopped,
    Busy,
    Failed,
    KeyRefused,
    NoCredit,
    NoModel,
    NoAnswer,
}

impl Reason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Busy => "busy",
            Self::Failed => "failed",
            Self::KeyRefused => "key_refused",
            Self::NoCredit => "no_credit",
            Self::NoModel => "no_model",
            Self::NoAnswer => "no_answer",
        }
    }

    const fn text(self) -> &'static str {
        match self {
            Self::Stopped => "the worker stops",
            Self::Busy => "the model or the platform is busy",
            Self::Failed => "the model did not get through this session",
            Self::KeyRefused => "the model refused the key",
            Self::NoCredit => "the model has no credit left",
            Self::NoModel => "the model cannot be used",
            Self::NoAnswer => "the model does not answer",
        }
    }

    const fn is_problem(self) -> bool {
        matches!(
            self,
            Self::KeyRefused | Self::NoCredit | Self::NoModel | Self::NoAnswer
        )
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    state: String,
    wait_sec: Option<u64>,
    session: String,
    graph: String,
    system: String,
    task: String,
}

enum Trouble {
    Refused,
    Closed,
    Later(String, Option<Duration>),
}

struct Open {
    session: String,
    learned: bool,
}

struct Fetch<'a> {
    cfg: &'a FetchConfig,
    platform: reqwest::Client,
    model: reqwest::Client,
    asking: Option<JoinHandle<Result<Answer, Trouble>>>,
    open: Option<Open>,
    problem: Option<Reason>,
    hold: Option<Instant>,
    works: bool,
    started: bool,
    fails: u32,
    said: String,
}

#[must_use]
pub fn wanted(args: &[String]) -> Option<Vec<String>> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "fetch" {
            return Some([&args[..i], &args[i + 1..]].concat());
        }
        if !arg.starts_with("--") {
            return None;
        }
        i += 2;
    }
    None
}

fn set(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn model_env(args: &[String], env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = env.clone();
    for key in ["HOME", "USERPROFILE", "HOMEDRIVE", "HOMEPATH"] {
        out.remove(key);
    }
    let chosen = args
        .iter()
        .any(|a| a == "--provider" || a == "--llm-base-url")
        || set(env, "SUPERALIGNED_PROVIDER").is_some()
        || set(env, "SUPERALIGNED_LLM_BASE_URL").is_some();
    if chosen {
        return out;
    }
    if let Some(key) = set(env, "ANTHROPIC_API_KEY") {
        out.insert("SUPERALIGNED_PROVIDER".into(), "anthropic".into());
        out.insert("SUPERALIGNED_LLM_API_KEY".into(), key);
    } else if let Some(key) = set(env, "OPENAI_API_KEY") {
        out.insert("SUPERALIGNED_PROVIDER".into(), "openai".into());
        out.insert("SUPERALIGNED_LLM_BASE_URL".into(), OPENAI_URL.into());
        out.insert("SUPERALIGNED_LLM_API_KEY".into(), key);
        if set(env, "SUPERALIGNED_LLM_MODEL").is_none() {
            out.insert("SUPERALIGNED_LLM_MODEL".into(), OPENAI_MODEL.into());
        }
    }
    out
}

pub fn parse(
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Option<FetchConfig>, String> {
    let cfg = match parse_args(args, &model_env(args, env))? {
        ParseOutcome::Run(cfg) => cfg,
        ParseOutcome::Help => return Ok(None),
        _ => return Err("fetch takes only settings for the model".to_owned()),
    };
    match &cfg.provider {
        InferenceProvider::OpenAi { .. }
        | InferenceProvider::Anthropic { .. }
        | InferenceProvider::Harness {
            kind: HarnessKind::ClaudeCode | HarnessKind::Codex,
            ..
        } => {}
        _ => {
            return Err("fetch needs a model: set ANTHROPIC_API_KEY, OPENAI_API_KEY, or SUPERALIGNED_LLM_BASE_URL and SUPERALIGNED_LLM_MODEL, or pass --provider claude-code or --provider codex".to_owned());
        }
    }
    let token = set(env, TOKEN_ENV).ok_or_else(|| {
        format!(
            "fetch needs {TOKEN_ENV}. Create the command in Superaligned under Settings > AI > Your own worker"
        )
    })?;
    let url = set(env, URL_ENV).unwrap_or_else(|| DEFAULT_URL.to_owned());
    Ok(Some(FetchConfig {
        url: validate_endpoint_url(URL_ENV, &url)?,
        token,
        provider: cfg.provider.clone(),
        state_dir: args
            .iter()
            .skip_while(|a| *a != "--state-dir")
            .nth(1)
            .map(PathBuf::from),
    }))
}

fn http_status(err: &str) -> Option<u16> {
    let mark = if err.starts_with("mcp ") {
        ": HTTP "
    } else {
        "returned HTTP "
    };
    let (_, rest) = err.split_once(mark)?;
    rest.get(..3)?.parse().ok()
}

fn reason_for(err: &str) -> Reason {
    if err.starts_with("mcp ") {
        return match http_status(err) {
            Some(400 | 413 | 422) => Reason::Failed,
            _ => Reason::Busy,
        };
    }
    let lower = err.to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    let status = http_status(err);
    let used_up = status.is_none() && is_usage_limit(err) && !says(&["rate limit"]);
    if used_up || out_of_credit(err) {
        return Reason::NoCredit;
    }
    match status {
        Some(300..=399) => Reason::NoAnswer,
        Some(401) => Reason::KeyRefused,
        Some(402) => Reason::NoCredit,
        Some(408 | 429 | 500..=599) => Reason::Busy,
        Some(_) => Reason::Failed,
        None if says(&["llm request:", "anthropic request:"]) || lower.starts_with("spawn ") => {
            Reason::NoAnswer
        }
        None if says(&[
            "unauthorized",
            "invalid api key",
            "log in",
            "/login",
            "logged in",
        ]) =>
        {
            Reason::KeyRefused
        }
        None if !err.ends_with(TIMED_OUT) && is_throttle_error(err) => Reason::Busy,
        None => Reason::Failed,
    }
}

fn unlearned(session: &str, reason: Reason, err: &str) -> String {
    let own = [UNREAD, UNSAVED, QUIET, LIMITED]
        .iter()
        .find(|t| **t == err);
    let why = match (own, http_status(err)) {
        (Some(own), _) => format!(": {own}"),
        (None, Some(n)) => format!(": HTTP {n}"),
        (None, None) if err.ends_with(TIMED_OUT) => ": it took too long".to_owned(),
        (None, None) => String::new(),
    };
    format!("{session} was not learned, {}{why}", reason.text())
}

fn backoff(fails: u32, max: Duration) -> Duration {
    FIRST_RETRY
        .saturating_mul(1 << fails.saturating_sub(1).min(8))
        .min(max)
}

async fn quiet(mcp: &Mcp) {
    let mut seen = mcp.calls().done;
    let mut minutes = 0;
    while minutes < QUIET_MINUTES {
        tokio::time::sleep(SECOND * 60).await;
        let n = mcp.calls().done;
        minutes = if n == seen { minutes + 1 } else { 0 };
        seen = n;
    }
}

fn told(state: &str) -> &'static str {
    match state {
        "idle" => "no session is waiting",
        "busy" => "another session is still open",
        "paused" => "learning is paused",
        "off" => "another provider learns now",
        _ => "nothing to learn now",
    }
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_config())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|e| format!("build http client: {e}"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn alive_until(state_dir: &Path) -> Option<u64> {
    std::fs::read_to_string(state_dir.join(ALIVE_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub async fn probe(url: &str, state_dir: Option<&Path>) -> Result<(), String> {
    if state_dir.and_then(alive_until).is_some_and(|t| t >= now()) {
        return Ok(());
    }
    crate::probe_health(url).await
}

impl<'a> Fetch<'a> {
    fn new(cfg: &'a FetchConfig) -> Result<Self, String> {
        Ok(Self {
            cfg,
            platform: client(ASK_TIMEOUT)?,
            model: client(MODEL_TIMEOUT)?,
            asking: None,
            open: None,
            problem: None,
            hold: None,
            works: false,
            started: true,
            fails: 0,
            said: String::new(),
        })
    }

    fn say(&mut self, msg: &str) {
        if self.said != msg {
            eprintln!("superaligned-worker: {msg}");
            msg.clone_into(&mut self.said);
        }
    }

    fn alive(&self, wait: Duration) {
        if let Some(dir) = &self.cfg.state_dir {
            let until = now() + (wait + GRACE).as_secs();
            let _ = std::fs::write(dir.join(ALIVE_FILE), until.to_string());
        }
    }

    async fn beat(&self) -> Infallible {
        loop {
            self.alive(Duration::ZERO);
            tokio::time::sleep(GRACE / 3).await;
        }
    }

    fn post(
        &self,
        path: &str,
        body: &Value,
    ) -> impl Future<Output = Result<reqwest::Response, Trouble>> + Send + use<> {
        let token = self.cfg.token.clone();
        let req = self
            .platform
            .post(format!("{}/v1/worker/{path}", self.cfg.url))
            .bearer_auth(&token)
            .json(body);
        async move {
            let res = req
                .send()
                .await
                .map_err(|e| Trouble::Later(redact_secrets(&e.to_string(), Some(&token)), None))?;
            let status = res.status();
            if status.is_success() {
                return Ok(res);
            }
            let after = res
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_secs)
                .map(|d| d.clamp(MIN_WAIT, MAX_WAIT));
            Err(match status.as_u16() {
                401 | 403 => Trouble::Refused,
                409 => Trouble::Closed,
                _ => Trouble::Later(format!("HTTP {status}"), after),
            })
        }
    }

    async fn ask(&mut self, body: &Value) -> Result<Answer, Trouble> {
        let res = self.post("next", body);
        let asking = self.asking.insert(tokio::spawn(async move {
            res.await?
                .json::<Answer>()
                .await
                .map_err(|_| Trouble::Later("the answer is not readable".to_owned(), None))
        }));
        let answer = asking.await;
        self.asking = None;
        answer.unwrap_or_else(|e| Err(Trouble::Later(e.to_string(), None)))
    }

    fn model_name(&self) -> &str {
        match &self.cfg.provider {
            InferenceProvider::OpenAi { model, .. }
            | InferenceProvider::Anthropic { model, .. } => model,
            InferenceProvider::Harness { kind, model, .. } => {
                model.as_deref().unwrap_or(kind.as_str())
            }
            _ => "",
        }
    }

    async fn check_model(&self) -> Option<Reason> {
        let req = match &self.cfg.provider {
            InferenceProvider::OpenAi {
                base_url, api_key, ..
            } => {
                let base = base_url.trim_end_matches('/');
                let base = base.strip_suffix("/chat/completions").unwrap_or(base);
                let req = self.model.get(format!("{base}/models"));
                match api_key {
                    Some(k) => req.bearer_auth(k),
                    None => req,
                }
            }
            InferenceProvider::Anthropic {
                base_url, api_key, ..
            } => {
                let url = anthropic_messages_url(base_url);
                let req = self
                    .model
                    .get(url.replace("/v1/messages", "/v1/models"))
                    .header("anthropic-version", ANTHROPIC_VERSION);
                match api_key {
                    Some(k) => req.header("x-api-key", k),
                    None => req,
                }
            }
            _ => return None,
        };
        match req.timeout(CHECK_TIMEOUT).send().await {
            Err(_) => Some(Reason::NoAnswer),
            Ok(res) if res.status() == reqwest::StatusCode::UNAUTHORIZED => {
                Some(Reason::KeyRefused)
            }
            Ok(_) => None,
        }
    }

    fn limited(&self) -> bool {
        match &self.cfg.provider {
            InferenceProvider::OpenAi { base_url, .. }
            | InferenceProvider::Anthropic { base_url, .. } => is_paused(base_url),
            _ => false,
        }
    }

    fn tools_of(&self, session: &str) -> Mcp {
        Mcp {
            http: self.platform.clone(),
            url: format!("{}/v1/worker/mcp?session={session}", self.cfg.url),
            token: Bearer::Key(self.cfg.token.clone()),
            space: None,
            calls: Default::default(),
        }
    }

    async fn check(&self, a: &Answer) -> Result<(), String> {
        let ask = Answer {
            graph: a.graph.clone(),
            system: a.system.clone(),
            task: task(&a.graph, None, "This is a connectivity check.", CHECK),
            ..Answer::default()
        };
        self.alive(CHECK_LIMIT);
        let mcp = self.tools_of(&a.session);
        let res = tokio::time::timeout(CHECK_LIMIT, self.ask_model(&ask, &mcp)).await;
        if mcp.calls().done > 0 {
            return Ok(());
        }
        res.unwrap_or_else(|_| Err("llm request: the check took too long".to_owned()))
            .and_then(|_| Err(UNREAD.to_owned()))
    }

    async fn judge(&mut self, a: &Answer, err: &str, took: Duration) -> Reason {
        let reason = reason_for(err);
        if reason == Reason::NoAnswer && took >= MODEL_TIMEOUT {
            return Reason::Failed;
        }
        let late = err == QUIET || err.ends_with(TIMED_OUT);
        let known = self.works && http_status(err).is_none();
        if reason != Reason::Failed || late || known || err.starts_with("mcp ") {
            return reason;
        }
        match self.check(a).await.map_err(|e| reason_for(&e)) {
            Ok(()) => {
                self.works = true;
                Reason::Failed
            }
            Err(Reason::Failed) => Reason::NoModel,
            Err(other) => other,
        }
    }

    async fn ask_model(&self, a: &Answer, mcp: &Mcp) -> Result<String, String> {
        match &self.cfg.provider {
            InferenceProvider::OpenAi {
                base_url,
                model,
                api_key,
            } => {
                let key = api_key.as_deref();
                chat_with_prompt(
                    &self.model,
                    base_url,
                    model,
                    key,
                    mcp,
                    &a.graph,
                    &a.system,
                    &a.task,
                )
                .await
            }
            InferenceProvider::Anthropic {
                base_url,
                model,
                api_key,
            } => {
                let key = api_key.as_deref();
                anthropic_with_prompt(
                    &self.model,
                    base_url,
                    model,
                    key,
                    mcp,
                    &a.graph,
                    &a.system,
                    &a.task,
                )
                .await
            }
            InferenceProvider::Harness { kind, model, bin } => {
                let prompt = format!("{}\n\n{}", a.system, a.task);
                closed_harness(*kind, bin.as_deref(), model.as_deref(), mcp, &prompt).await
            }
            _ => Err("no model".to_owned()),
        }
    }

    async fn finish(&mut self, session: &str) {
        let body = json!({ "session": session });
        let mut tries = 0;
        loop {
            match self.post("finish", &body).await {
                Ok(_) => return self.say(&format!("learned {session}")),
                Err(Trouble::Later(err, after)) => {
                    tries += 1;
                    self.say(&format!("could not finish {session}: {err}"));
                    tokio::time::sleep(after.unwrap_or_else(|| backoff(tries, MAX_RETRY))).await;
                }
                Err(_) => return self.say(&format!("{session} was closed by the platform")),
            }
        }
    }

    async fn learn(&mut self, a: Answer) -> Duration {
        let session = a.session.clone();
        self.open = Some(Open {
            session: session.clone(),
            learned: false,
        });
        let mcp = self.tools_of(&session);
        let began = Instant::now();
        let res = tokio::select! {
            res = self.ask_model(&a, &mcp) => res,
            () = quiet(&mcp) => Err(if self.limited() { LIMITED } else { QUIET }.to_owned()),
            never = self.beat() => match never {},
        };
        let calls = mcp.calls();
        self.works |= calls.done > 0;
        let res = match (res, calls.lost()) {
            (Ok(_), Some(err)) => Err(err.to_owned()),
            (res, _) => res,
        };
        let res = match res {
            Ok(_) if calls.done == 0 => Err(UNREAD.to_owned()),
            Ok(_) if calls.mute && !calls.saved => Err(UNSAVED.to_owned()),
            res => res,
        };
        let wait = match res {
            Ok(_) => {
                self.open = Some(Open {
                    session: session.clone(),
                    learned: true,
                });
                self.finish(&session).await;
                self.problem = None;
                self.fails = 0;
                Duration::ZERO
            }
            Err(err) => {
                let reason = self.judge(&a, &err, began.elapsed()).await;
                self.say(&unlearned(&session, reason, &err));
                let body = json!({ "session": session, "reason": reason.as_str() });
                let _ = self.post("release", &body).await;
                self.fails += 1;
                let wait = backoff(self.fails, MAX_RETRY);
                if reason.is_problem() {
                    self.problem = Some(reason);
                }
                match reason {
                    Reason::NoModel => {
                        self.hold = Some(Instant::now() + backoff(self.fails, MAX_WAIT));
                        wait
                    }
                    Reason::Busy => wait.max(BUSY_WAIT),
                    _ => wait,
                }
            }
        };
        self.open = None;
        self.alive(wait);
        wait
    }

    async fn cycle(&mut self) -> Duration {
        if self.started || self.problem.is_some() {
            let held = self
                .problem
                .filter(|_| self.hold.is_some_and(|t| Instant::now() < t));
            self.problem = self.check_model().await.or(held);
        }
        let body = json!({
            "model": self.model_name(),
            "problem": self.problem.map(Reason::as_str),
            "started": self.started,
        });
        let answer = match self.ask(&body).await {
            Ok(a) => a,
            Err(Trouble::Refused) => {
                self.say("Superaligned refused the token. Create a new command under Settings > AI > Your own worker");
                return REFUSED_WAIT;
            }
            Err(Trouble::Closed) => return BUSY_WAIT,
            Err(Trouble::Later(err, after)) => {
                self.say(&format!("could not reach {}: {err}", self.cfg.url));
                self.fails += 1;
                return after.unwrap_or_else(|| backoff(self.fails, MAX_RETRY));
            }
        };
        self.started = false;
        if let Some(problem) = self.problem {
            self.say(problem.text());
            self.fails += 1;
            let held = self
                .hold
                .map(|t| t.saturating_duration_since(Instant::now()))
                .filter(|d| !d.is_zero())
                .unwrap_or(MAX_RETRY);
            let wait = backoff(self.fails, MAX_RETRY).min(held);
            self.alive(wait);
            return wait;
        }
        if answer.state == "open" {
            return self.learn(answer).await;
        }
        self.fails = 0;
        self.say(told(&answer.state));
        let wait = answer
            .wait_sec
            .map_or(BUSY_WAIT, |n| {
                SECOND.saturating_mul(u32::try_from(n).unwrap_or(u32::MAX))
            })
            .clamp(MIN_WAIT, MAX_WAIT);
        self.alive(wait);
        wait
    }

    async fn leave(&mut self) {
        if let Some(asking) = self.asking.take()
            && let Ok(Ok(Ok(a))) = tokio::time::timeout(LAST_ASK, asking).await
            && a.state == "open"
        {
            self.open = Some(Open {
                session: a.session,
                learned: false,
            });
        }
        let Some(Open { session, learned }) = self.open.take() else {
            return;
        };
        let (path, body) = if learned {
            ("finish", json!({ "session": session }))
        } else {
            let reason = Reason::Stopped.as_str();
            ("release", json!({ "session": session, "reason": reason }))
        };
        let _ = tokio::time::timeout(LAST_WORD, self.post(path, &body)).await;
    }
}

pub async fn run(cfg: &FetchConfig, stop: impl Future<Output = ()>) -> Result<(), String> {
    let mut fetch = Fetch::new(cfg)?;
    fetch.say(&format!(
        "asking {} for sessions, learning with {}",
        cfg.url,
        describe(&cfg.provider)
    ));
    tokio::pin!(stop);
    loop {
        let wait = tokio::select! {
            biased;
            () = &mut stop => break,
            wait = fetch.cycle() => wait,
        };
        tokio::select! {
            biased;
            () = &mut stop => break,
            () = tokio::time::sleep(wait) => {}
        }
    }
    fetch.leave().await;
    fetch.say("stopped");
    Ok(())
}

pub async fn start(
    args: &[String],
    env: &BTreeMap<String, String>,
    stop: impl Future<Output = ()>,
) -> i32 {
    let res = match parse(args, env) {
        Ok(Some(cfg)) => {
            crate::agent::remove_left_over_dirs(&std::env::temp_dir());
            run(&cfg, stop).await
        }
        Ok(None) => {
            println!("{}", usage());
            Ok(())
        }
        Err(e) => Err(e),
    };
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("superaligned-worker: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use axum::Json;
    use axum::Router;
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use tokio::net::TcpListener;

    use super::*;

    const TOKEN: &str = "sa_worker_test_token";
    const KEY: &str = "model-key";

    fn list(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn parsed(args: &[&str], pairs: &[(&str, &str)]) -> Result<FetchConfig, String> {
        let mut env = vars(pairs);
        env.insert(TOKEN_ENV.to_owned(), TOKEN.to_owned());
        parse(&list(args), &env)?.ok_or_else(|| "help".to_owned())
    }

    #[test]
    fn fetch_is_found_alone_and_behind_the_arguments_of_the_image() {
        let image = [
            "--listen",
            "0.0.0.0",
            "--state-dir",
            "/var/lib/superaligned",
        ];
        assert_eq!(wanted(&list(&["fetch"])), Some(vec![]));
        assert_eq!(
            wanted(&list(&["fetch", "--provider", "codex"])),
            Some(list(&["--provider", "codex"]))
        );
        assert_eq!(
            wanted(&[list(&image), list(&["fetch"])].concat()),
            Some(list(&image))
        );
        for other in [
            &["import", "fetch"][..],
            &["--default-graph", "fetch"],
            &["--help"],
            &image,
            &[],
        ] {
            assert_eq!(wanted(&list(other)), None, "{other:?}");
        }
    }

    #[test]
    fn the_model_comes_from_the_key_that_is_set() {
        let image = [
            "--listen",
            "0.0.0.0",
            "--port",
            "8788",
            "--state-dir",
            "/var/lib/superaligned",
        ];
        let cfg = parsed(&image, &[("ANTHROPIC_API_KEY", KEY)]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.url, DEFAULT_URL);
        assert_eq!(cfg.state_dir, Some(PathBuf::from("/var/lib/superaligned")));
        assert!(
            matches!(&cfg.provider, InferenceProvider::Anthropic { api_key: Some(k), .. } if k == KEY)
        );

        let both = [
            ("ANTHROPIC_API_KEY", KEY),
            ("SUPERALIGNED_LLM_API_KEY", "key-of-another-model"),
        ];
        let cfg = parsed(&[], &both).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            matches!(&cfg.provider, InferenceProvider::Anthropic { api_key: Some(k), .. } if k == KEY)
        );

        let cfg = parsed(&[], &[("OPENAI_API_KEY", KEY)]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.state_dir, None);
        assert_eq!(
            cfg.provider,
            InferenceProvider::OpenAi {
                base_url: OPENAI_URL.to_owned(),
                model: OPENAI_MODEL.to_owned(),
                api_key: Some(KEY.to_owned()),
            }
        );

        let local = [
            ("OPENAI_API_KEY", KEY),
            ("SUPERALIGNED_LLM_BASE_URL", "http://localhost:11434/v1"),
            ("SUPERALIGNED_LLM_MODEL", "qwen3:8b"),
            (URL_ENV, "http://127.0.0.1:9/"),
        ];
        let cfg = parsed(&[], &local).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.url, "http://127.0.0.1:9");
        assert_eq!(
            cfg.provider,
            InferenceProvider::OpenAi {
                base_url: "http://localhost:11434/v1".to_owned(),
                model: "qwen3:8b".to_owned(),
                api_key: None,
            }
        );

        let cfg = parsed(
            &["--provider", "claude-code"],
            &[("ANTHROPIC_API_KEY", KEY)],
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            cfg.provider,
            InferenceProvider::Harness {
                kind: HarnessKind::ClaudeCode,
                ..
            }
        ));
    }

    #[test]
    fn fetch_refuses_to_start_without_a_token_or_a_usable_model() {
        let err = parse(&[], &vars(&[("ANTHROPIC_API_KEY", KEY)]))
            .err()
            .unwrap_or_default();
        assert!(err.contains(TOKEN_ENV), "{err}");
        for (args, env) in [
            (&[][..], &[][..]),
            (&["--provider", "goose"], &[]),
            (&["--provider", "cloud"], &[]),
            (&[], &[(URL_ENV, "platform"), ("ANTHROPIC_API_KEY", KEY)]),
            (
                &[],
                &[
                    (URL_ENV, "http://platform.example"),
                    ("ANTHROPIC_API_KEY", KEY),
                ],
            ),
        ] {
            assert!(parsed(args, env).is_err(), "{args:?} {env:?}");
        }
    }

    #[test]
    fn a_failed_run_is_told_apart_by_what_the_person_must_do() {
        for (err, reason) in [
            (
                "llm returned HTTP 401 Unauthorized: bad",
                Reason::KeyRefused,
            ),
            ("anthropic returned HTTP 403 Forbidden: x", Reason::Failed),
            (
                "llm returned HTTP 402 Payment Required: x",
                Reason::NoCredit,
            ),
            (
                "anthropic returned HTTP 400 Bad Request: Your credit balance is too low",
                Reason::NoCredit,
            ),
            (
                "llm returned HTTP 404 Not Found: model \"x\" not found",
                Reason::Failed,
            ),
            ("llm returned HTTP 503 Service Unavailable: x", Reason::Busy),
            ("llm returned HTTP 400 Bad Request: x", Reason::Failed),
            ("llm request: error sending request", Reason::NoAnswer),
            ("spawn claude: No such file or directory", Reason::NoAnswer),
            (
                "claude-code failed: Invalid API key. Please run /login",
                Reason::KeyRefused,
            ),
            ("mcp tools/call: HTTP 409", Reason::Busy),
            (
                "mcp tools/call: HTTP 413 Payload Too Large: x",
                Reason::Failed,
            ),
            ("claude-code timed out", Reason::Failed),
            ("codex timed out", Reason::Failed),
            ("agent did not finish", Reason::Failed),
            (
                "llm returned HTTP 429 Too Many Requests: Rate limit reached for small",
                Reason::Busy,
            ),
            (
                "codex failed: Rate limit reached for small, try again in 20s",
                Reason::Busy,
            ),
            (
                "claude-code failed: Claude AI usage limit reached",
                Reason::NoCredit,
            ),
            (
                "llm returned HTTP 307 Temporary Redirect: ",
                Reason::NoAnswer,
            ),
            (LIMITED, Reason::Busy),
        ] {
            assert_eq!(reason_for(err), reason, "{err}");
        }
    }

    #[test]
    fn retries_slow_down_and_stay_under_five_minutes() {
        let units: Vec<u128> = [1, 2, 3, 5, 6, 40]
            .map(|n| backoff(n, MAX_RETRY).as_millis() / SECOND.as_millis())
            .to_vec();
        assert_eq!(units, [15, 30, 60, 240, 300, 300]);
    }

    #[test]
    fn only_the_state_off_says_that_another_provider_learns() {
        assert_eq!(told("off"), "another provider learns now");
        assert_eq!(told("something new"), "nothing to learn now");
    }

    #[test]
    fn the_log_names_the_reason_and_the_status_and_never_what_was_said() {
        for (err, end) in [
            (
                "llm returned HTTP 400 Bad Request: PRIVATETEXT",
                ": HTTP 400",
            ),
            (
                "mcp tools/call: HTTP 503 Service Unavailable: PRIVATETEXT",
                ": HTTP 503",
            ),
            ("claude-code exited with exit status: 1: PRIVATETEXT", ""),
            ("codex failed: PRIVATETEXT timed out", ": it took too long"),
            (UNREAD, UNREAD),
        ] {
            let line = unlearned("s1", Reason::Failed, err);
            assert!(!line.contains("PRIVATETEXT"), "{line}");
            assert!(line.starts_with("s1 was not learned, the model did not get through"));
            assert!(line.ends_with(end), "{line}");
        }
    }

    const ALWAYS: usize = usize::MAX;

    #[derive(Clone)]
    enum Reply {
        Normal,
        Hang,
        Slow,
        Json(Value),
        Status(u16, &'static str, String),
    }

    type Script = Vec<(&'static str, usize, Reply)>;

    #[derive(Default)]
    struct Fake {
        script: Mutex<Script>,
        waiting: Mutex<Vec<String>>,
        open: Mutex<Option<String>>,
        seen: Mutex<Vec<(Instant, String)>>,
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    impl Fake {
        fn saw(&self, line: String) {
            lock(&self.seen).push((Instant::now(), line));
        }

        fn lines(&self) -> Vec<String> {
            lock(&self.seen).iter().map(|(_, l)| l.clone()).collect()
        }

        fn gaps(&self, start: &str) -> Vec<Duration> {
            let at: Vec<Instant> = lock(&self.seen)
                .iter()
                .filter(|(_, l)| l.starts_with(start))
                .map(|(t, _)| *t)
                .collect();
            at.windows(2).map(|w| w[1] - w[0]).collect()
        }

        async fn until(&self, start: &str) {
            self.times(start, 1).await;
        }

        async fn times(&self, start: &str, n: usize) {
            while self.lines().iter().filter(|l| l.starts_with(start)).count() < n {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        async fn scripted(&self, path: &str) -> Option<Response> {
            let reply = {
                let mut script = lock(&self.script);
                let step = script.iter_mut().find(|(p, n, _)| *p == path && *n > 0)?;
                if step.1 != ALWAYS {
                    step.1 -= 1;
                }
                step.2.clone()
            };
            match reply {
                Reply::Normal => None,
                Reply::Hang => std::future::pending().await,
                Reply::Slow => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    None
                }
                Reply::Json(doc) => Some(Json(doc).into_response()),
                Reply::Status(code, header, text) => {
                    let code = StatusCode::from_u16(code).unwrap_or_else(|e| panic!("{e}"));
                    let headers = header.split_once('=').map(|(k, v)| [(k, v)]);
                    Some(match headers {
                        Some(h) => (code, h, text).into_response(),
                        None => (code, text).into_response(),
                    })
                }
            }
        }
    }

    fn status(code: u16) -> Reply {
        Reply::Status(code, "", "{}".to_owned())
    }

    fn said(text: &str, finish: &str) -> Reply {
        Reply::Json(
            json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": finish}]}),
        )
    }

    fn uses(tool: &str) -> Reply {
        Reply::Json(
            json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": tool, "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]}),
        )
    }

    fn broken(reply: &Reply) -> Script {
        ["chat", "check"]
            .map(|path| (path, ALWAYS, reply.clone()))
            .to_vec()
    }

    fn bearer(headers: &HeaderMap) -> &str {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }

    async fn next(
        State(f): State<Arc<Fake>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(bearer(&headers), format!("Bearer {TOKEN}"));
        f.saw(format!("next {} {}", body["started"], body["problem"]));
        if let Some(res) = f.scripted("next").await {
            return res;
        }
        if !body["problem"].is_null() {
            return Json(json!({"state": "problem", "wait_sec": 1})).into_response();
        }
        let mut waiting = lock(&f.waiting);
        if waiting.is_empty() {
            return Json(json!({"state": "idle", "wait_sec": 1})).into_response();
        }
        let session = waiting.remove(0);
        *lock(&f.open) = Some(session.clone());
        Json(json!({"state": "open", "session": session, "graph": "home", "system": "Rules", "task": "Text"}))
            .into_response()
    }

    async fn tools(
        State(f): State<Arc<Fake>>,
        Query(q): Query<BTreeMap<String, String>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(bearer(&headers), format!("Bearer {TOKEN}"));
        let session = q.get("session").cloned().unwrap_or_default();
        assert_eq!(lock(&f.open).as_ref(), Some(&session));
        if let Some(res) = f.scripted("mcp").await {
            f.saw(format!("mcp refused {session}"));
            return res;
        }
        if body["params"]["name"] == "batch"
            && let Some(res) = f.scripted("batch").await
        {
            f.saw(format!("batch lost {session}"));
            return res;
        }
        let result = if body["method"] == "tools/list" {
            let tools = ["batch", "schema_get"]
                .map(|name| json!({"name": name, "description": name, "inputSchema": {"type": "object"}}));
            json!({"tools": tools})
        } else if body["method"] == "initialize" {
            json!({})
        } else {
            f.saw(format!("tool {session} {}", body["params"]["name"]));
            json!({"content": [{"type": "text", "text": "saved"}], "isError": false})
        };
        Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
    }

    async fn close(f: Arc<Fake>, path: &'static str, body: Value) -> Response {
        f.saw(format!("{path} {} {}", body["session"], body["reason"]));
        if let Some(res) = f.scripted(path).await {
            return res;
        }
        let session = lock(&f.open).take();
        if session.is_none() || session.as_deref() != body["session"].as_str() {
            return StatusCode::CONFLICT.into_response();
        }
        if path == "release" {
            lock(&f.waiting).splice(0..0, session);
        }
        StatusCode::NO_CONTENT.into_response()
    }

    fn asked(body: &Value) -> &'static str {
        if body["messages"].to_string().contains(CHECK) {
            "check"
        } else {
            "chat"
        }
    }

    async fn chat(
        State(f): State<Arc<Fake>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(bearer(&headers), format!("Bearer {KEY}"));
        let path = asked(&body);
        f.saw(path.to_owned());
        if let Some(res) = f.scripted(path).await {
            return res;
        }
        let wrote = body["messages"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
        let msg = if wrote {
            json!({"role": "assistant", "content": "done"})
        } else if path == "check" {
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "schema_get", "arguments": "{}"}}]})
        } else {
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "batch", "arguments": "{\"operations\":[]}"}}]})
        };
        Json(json!({"choices": [{"message": msg, "finish_reason": "stop"}]})).into_response()
    }

    async fn messages(
        State(f): State<Arc<Fake>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(
            headers.get("x-api-key").map(|v| v.as_bytes()),
            Some(KEY.as_bytes())
        );
        let path = asked(&body);
        f.saw(path.to_owned());
        f.scripted(path)
            .await
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
    }

    async fn listen(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    async fn serve(sessions: usize, script: Script) -> (Arc<Fake>, FetchConfig) {
        let fake = Arc::new(Fake {
            script: Mutex::new(script),
            waiting: Mutex::new((1..=sessions).map(|i| format!("s{i}")).collect()),
            ..Fake::default()
        });
        let closed = |path: &'static str| {
            post(move |State(f): State<Arc<Fake>>, Json(body): Json<Value>| close(f, path, body))
        };
        let router = Router::new()
            .route("/v1/worker/next", post(next))
            .route("/v1/worker/mcp", post(tools))
            .route("/v1/worker/finish", closed("finish"))
            .route("/v1/worker/release", closed("release"))
            .route("/v1/chat/completions", post(chat))
            .route("/v1/messages", post(messages))
            .route(
                "/v1/models",
                get(|State(f): State<Arc<Fake>>| async move {
                    f.scripted("models")
                        .await
                        .unwrap_or_else(|| StatusCode::OK.into_response())
                }),
            )
            .with_state(Arc::clone(&fake));
        let url = listen(router).await;
        let cfg = FetchConfig {
            provider: InferenceProvider::OpenAi {
                base_url: format!("{url}/v1"),
                model: "small".to_owned(),
                api_key: Some(KEY.to_owned()),
            },
            url,
            token: TOKEN.to_owned(),
            state_dir: None,
        };
        (fake, cfg)
    }

    async fn work(fake: &Fake, cfg: &FetchConfig, stop: impl Future<Output = ()>) -> Vec<String> {
        let res = tokio::time::timeout(Duration::from_secs(30), run(cfg, stop))
            .await
            .unwrap_or_else(|_| panic!("not stopped: {:?}", fake.lines()));
        assert_eq!(res, Ok(()));
        fake.lines()
    }

    async fn run_until(sessions: usize, script: Script, line: &str) -> Vec<String> {
        let (fake, cfg) = serve(sessions, script).await;
        work(&fake, &cfg, fake.until(line)).await
    }

    fn begins(lines: &[String], want: &[&str]) {
        assert_eq!(lines[..want.len().min(lines.len())], *want, "{lines:?}");
    }

    fn count(lines: &[String], start: &str) -> usize {
        lines.iter().filter(|l| l.starts_with(start)).count()
    }

    #[tokio::test]
    async fn a_session_is_learned_finished_and_followed_by_the_next_ask() {
        assert_eq!(
            run_until(1, vec![], "next false").await,
            [
                "next true null",
                "chat",
                "tool s1 \"batch\"",
                "chat",
                "finish \"s1\" null",
                "next false null",
            ]
        );
    }

    #[tokio::test]
    async fn stopping_in_the_middle_gives_the_session_back() {
        assert_eq!(
            run_until(1, vec![("chat", 1, Reply::Hang)], "chat").await,
            ["next true null", "chat", "release \"s1\" \"stopped\""]
        );
    }

    #[tokio::test]
    async fn stopping_while_a_session_is_handed_out_gives_it_back() {
        assert_eq!(
            run_until(1, vec![("next", 1, Reply::Slow)], "next").await,
            ["next true null", "release \"s1\" \"stopped\""]
        );
    }

    #[tokio::test]
    async fn a_refused_model_key_is_reported_without_taking_a_session() {
        assert_eq!(
            run_until(1, vec![("models", ALWAYS, status(401))], "next").await,
            ["next true \"key_refused\""]
        );
    }

    #[tokio::test]
    async fn a_key_that_may_not_list_models_still_learns() {
        let lines = run_until(1, vec![("models", ALWAYS, status(403))], "finish").await;
        assert_eq!(lines[0], "next true null");
    }

    #[tokio::test]
    async fn an_answer_that_is_empty_cut_off_or_declined_never_finishes_a_session() {
        let refusal = Reply::Json(
            json!({"choices": [{"message": {"role": "assistant", "content": null, "refusal": "No."}, "finish_reason": "stop"}]}),
        );
        for reply in [
            said("", "stop"),
            said("All saved.", "stop"),
            said("", "length"),
            said("", "content_filter"),
            said("All saved.", "something_new"),
            refusal,
        ] {
            let (fake, cfg) = serve(5, broken(&reply)).await;
            let lines = work(&fake, &cfg, fake.times("release", 3)).await;
            assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
            assert_eq!(count(&lines, "chat"), 3, "{lines:?}");
            assert_eq!(count(&lines, "check"), 3, "{lines:?}");
            assert_eq!(count(&lines, "release \"s1\" \"no_model\""), 3);
            let gaps = fake.gaps("chat");
            assert!(gaps[0] >= SECOND * 15 && gaps[1] >= SECOND * 30, "{gaps:?}");

            let (fake, cfg) = serve(5, vec![("chat", ALWAYS, reply)]).await;
            let lines = work(&fake, &cfg, fake.times("release", 3)).await;
            assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
            assert_eq!(count(&lines, "tool s1 \"schema_get\""), 1, "{lines:?}");
            assert_eq!(count(&lines, "release \"s1\" \"failed\""), 3);
        }
    }

    #[tokio::test]
    async fn an_anthropic_answer_that_stops_early_never_finishes_a_session() {
        for stop in ["max_tokens", "end_turn", "refusal", "pause_turn"] {
            let reply = json!({"content": [{"type": "text", "text": ""}], "stop_reason": stop});
            let (fake, mut cfg) = serve(1, broken(&Reply::Json(reply))).await;
            cfg.provider = InferenceProvider::Anthropic {
                base_url: cfg.url.clone(),
                model: "small".to_owned(),
                api_key: Some(KEY.to_owned()),
            };
            let lines = work(&fake, &cfg, fake.until("release")).await;
            let released = "release \"s1\" \"no_model\"";
            begins(&lines, &["next true null", "chat", "check", released]);
            assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
        }
    }

    #[tokio::test]
    async fn an_answer_cut_off_before_anything_was_saved_is_not_finished() {
        for last in [
            said("", "length"),
            said("I will now", "length"),
            said("", "stop"),
        ] {
            let script = vec![("chat", 1, uses("schema_get")), ("chat", 1, last)];
            begins(
                &run_until(1, script, "release").await,
                &[
                    "next true null",
                    "chat",
                    "tool s1 \"schema_get\"",
                    "chat",
                    "release \"s1\" \"failed\"",
                ],
            );
        }
    }

    #[tokio::test]
    async fn an_answer_cut_off_after_the_memories_were_saved_is_finished() {
        for (tool, last) in [
            ("batch", said("I saved", "length")),
            ("batch", said("", "stop")),
            ("schema_get", said("Nothing new.", "stop")),
        ] {
            let script = vec![("chat", 1, uses(tool)), ("chat", 1, last)];
            let used = format!("tool s1 \"{tool}\"");
            begins(
                &run_until(1, script, "next false").await,
                &[
                    "next true null",
                    "chat",
                    &used,
                    "chat",
                    "finish \"s1\" null",
                    "next false null",
                ],
            );
        }
        let script = vec![
            ("chat", 1, uses("batch")),
            ("chat", 1, said("", "content_filter")),
        ];
        let lines = run_until(1, script, "release").await;
        assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
    }

    #[tokio::test]
    async fn memories_that_did_not_arrive_give_the_session_back() {
        for (asks, lost) in [(2, status(503)), (1, status(429))] {
            let lines = run_until(1, vec![("batch", asks, lost)], "release").await;
            let mut want = vec!["next true null", "chat"];
            want.extend(vec!["batch lost s1"; asks]);
            want.push("release \"s1\" \"busy\"");
            begins(&lines, &want);
        }
    }

    #[tokio::test]
    async fn a_model_that_cannot_work_holds_the_queue_and_one_bad_session_does_not() {
        let bad = Reply::Status(400, "", "no tools here".to_owned());
        let held = "next false \"no_model\"";
        let lines = run_until(3, broken(&bad), held).await;
        assert_eq!(count(&lines, "chat"), 6, "{lines:?}");
        assert_eq!(count(&lines, "check"), 6, "{lines:?}");
        assert_eq!(count(&lines, "release \"s1\" \"no_model\""), 6, "{lines:?}");
        assert_eq!(count(&lines, "release"), 6, "{lines:?}");

        for code in [400, 403, 404, 413, 422] {
            let lines = run_until(2, vec![("chat", 1, status(code))], "finish").await;
            begins(
                &lines,
                &[
                    "next true null",
                    "chat",
                    "check",
                    "tool s1 \"schema_get\"",
                    "check",
                    "release \"s1\" \"failed\"",
                    "next false null",
                ],
            );
            let lines = run_until(2, broken(&status(code)), "release").await;
            let released = "release \"s1\" \"no_model\"";
            begins(&lines, &["next true null", "chat", "check", released]);
        }

        let script = vec![("chat", 2, Reply::Normal), ("chat", 1, bad)];
        let lines = run_until(2, script, "release").await;
        assert_eq!(count(&lines, "finish \"s1\""), 1, "{lines:?}");
        assert_eq!(count(&lines, "check"), 2, "{lines:?}");
        assert_eq!(count(&lines, "release \"s2\" \"failed\""), 1, "{lines:?}");
    }

    #[tokio::test]
    async fn a_refused_key_is_reported_and_a_busy_check_blames_nobody() {
        let released = "release \"s1\" \"key_refused\"";
        let lines = run_until(1, broken(&status(401)), "release").await;
        begins(&lines, &["next true null", "chat", released]);

        let script = vec![("chat", 1, status(400)), ("check", ALWAYS, status(503))];
        let lines = run_until(1, script, "release").await;
        assert_eq!(count(&lines, "release \"s1\" \"busy\""), 1, "{lines:?}");
    }

    #[tokio::test]
    async fn an_account_without_credit_is_asked_once() {
        let body = json!({"error": {
            "message": "You exceeded your current quota, please check your plan and billing details.",
            "type": "insufficient_quota",
            "code": "insufficient_quota",
        }});
        let reply = Reply::Status(429, "", body.to_string());
        begins(
            &run_until(1, vec![("chat", ALWAYS, reply)], "release").await,
            &["next true null", "chat", "release \"s1\" \"no_credit\""],
        );
    }

    #[tokio::test]
    async fn an_ordinary_rate_limit_is_waited_out() {
        let text = "Rate limit reached for small on tokens per min. Please try again in 20s.";
        let reply = Reply::Status(429, "retry-after=0", text.to_owned());
        let lines = run_until(1, vec![("chat", 2, reply)], "finish").await;
        assert_eq!(count(&lines, "chat"), 4, "{lines:?}");
        assert_eq!(count(&lines, "release"), 0, "{lines:?}");
    }

    #[tokio::test]
    async fn a_silent_or_limited_model_gives_the_session_back_before_it_expires() {
        let limited = Reply::Status(429, "retry-after=300", "slow down".to_owned());
        for (reply, reason) in [(Reply::Hang, "failed"), (limited, "busy")] {
            let lines = run_until(1, broken(&reply), "release").await;
            let released = format!("release \"s1\" \"{reason}\"");
            begins(&lines, &["next true null", "chat", &released]);
        }
    }

    #[tokio::test]
    async fn a_removed_token_stops_the_asking() {
        let (fake, cfg) = serve(1, vec![("next", ALWAYS, status(401))]).await;
        let lines = work(&fake, &cfg, tokio::time::sleep(SECOND * 200)).await;
        assert_eq!(lines, ["next true null"]);

        let script = vec![
            ("mcp", ALWAYS, status(401)),
            ("next", 1, Reply::Normal),
            ("next", ALWAYS, status(401)),
        ];
        let lines = run_until(1, script, "next false").await;
        assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
        assert_eq!(count(&lines, "chat"), 0, "{lines:?}");
    }

    #[tokio::test]
    async fn the_worker_waits_when_the_platform_is_busy_or_down() {
        let script = vec![
            (
                "next",
                1,
                Reply::Status(429, "retry-after=1", String::new()),
            ),
            ("next", 2, status(503)),
            ("next", 1, status(409)),
        ];
        let (fake, cfg) = serve(1, script).await;
        let lines = work(&fake, &cfg, fake.until("finish")).await;
        assert_eq!(count(&lines, "next true null"), 5, "{lines:?}");
        let gaps = fake.gaps("next");
        assert!(gaps[0] >= Duration::from_secs(1), "{gaps:?}");
        assert!(gaps[1] >= SECOND * 30 && gaps[2] >= SECOND * 60, "{gaps:?}");
        assert!(gaps[3] >= BUSY_WAIT, "{gaps:?}");
    }

    #[tokio::test]
    async fn a_learned_session_is_finished_before_the_next_one_is_asked_for() {
        let lines = run_until(2, vec![("finish", 6, status(502))], "next false").await;
        let finish = ["finish \"s1\" null"; 7];
        let start = ["next true null", "chat", "tool s1 \"batch\"", "chat"];
        begins(
            &lines,
            &[&start[..], &finish, &["next false null"]].concat(),
        );

        let lines = run_until(1, vec![("finish", ALWAYS, status(409))], "next false").await;
        assert_eq!(count(&lines, "finish"), 1, "{lines:?}");
    }

    #[tokio::test]
    async fn stopping_with_an_unfinished_session_finishes_it_once_more() {
        let lines = run_until(1, vec![("finish", 1, status(502))], "finish").await;
        assert_eq!(count(&lines, "finish \"s1\" null"), 2, "{lines:?}");
        assert_eq!(count(&lines, "release"), 0, "{lines:?}");
    }

    #[tokio::test]
    async fn an_unknown_state_is_not_asked_again_at_full_speed() {
        let (fake, cfg) = serve(0, vec![("next", 1, Reply::Json(json!({"state": "new"})))]).await;
        work(&fake, &cfg, fake.times("next", 3)).await;
        let gaps = fake.gaps("next");
        assert!(gaps[0] >= BUSY_WAIT && gaps[1] >= MIN_WAIT, "{gaps:?}");
    }

    #[tokio::test]
    async fn no_key_or_token_follows_a_redirect_to_another_address() {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let other = listen(Router::new().fallback(move || async move {
            seen.fetch_add(1, Ordering::Relaxed);
            StatusCode::OK
        }))
        .await;
        let away: &'static str =
            Box::leak(format!("location={other}/v1/messages").into_boxed_str());
        for path in ["models", "chat", "next", "mcp"] {
            let reply = Reply::Status(307, away, String::new());
            let script = vec![(path, ALWAYS, reply.clone()), ("check", ALWAYS, reply)];
            let (fake, mut cfg) = serve(1, script).await;
            cfg.provider = InferenceProvider::Anthropic {
                base_url: cfg.url.clone(),
                model: "small".to_owned(),
                api_key: Some(KEY.to_owned()),
            };
            let lines = work(&fake, &cfg, fake.times("next", 2)).await;
            assert_eq!(count(&lines, "finish"), 0, "{path}: {lines:?}");
            assert_eq!(hits.load(Ordering::Relaxed), 0, "{path}: {lines:?}");
        }
    }

    #[cfg(unix)]
    fn program(name: &str, body: &str) -> (PathBuf, String) {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("sa-fetch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let bin = dir.join(name);
        std::fs::write(&bin, format!("#!/bin/sh\ndir=$(dirname \"$0\")\n{body}"))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        (dir, bin.to_string_lossy().into_owned())
    }

    #[cfg(unix)]
    const CLAUDE: &str = r#"cat >/dev/null
for arg; do
  case $arg in *mcp.json) echo "$arg" >"$dir/path"; cp "$arg" "$dir/tmp" && mv "$dir/tmp" "$dir/mcp" ;; esac
done
while [ -e "$dir/wait" ]; do sleep 0.02; done
echo '{"type":"result","subtype":"success","is_error":false,"result":"Done."}'
"#;

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_program_that_exits_well_without_a_tool_call_finishes_nothing() {
        const CODEX: &str = r#"if [ "$1 $2" = "features list" ]; then
  echo "view_image stable true"
  echo "codex_hooks under development true"
  echo "browser_use stable true"
  exit 0
fi
case "$*" in *app-server)
  read -r _ && read -r _ && read -r _
  echo '{"id":0,"result":{}}'
  echo '{"id":1,"result":{"data":[{"skills":[{"name":"my deploy"},{"name":"b"},{"name":"b"}]}]}}'
  exit 0 ;;
esac
cat >/dev/null
echo "$@" >"$dir/args"
echo '{"type":"turn.completed","usage":{}}'
"#;
        for (kind, name, body) in [
            (HarnessKind::ClaudeCode, "claude", CLAUDE),
            (HarnessKind::Codex, "codex", CODEX),
        ] {
            let (dir, bin) = program(name, body);
            let (fake, mut cfg) = serve(3, vec![]).await;
            cfg.provider = InferenceProvider::Harness {
                kind,
                model: None,
                bin: Some(bin),
            };
            let lines = work(&fake, &cfg, fake.times("release \"s1\" \"no_model\"", 2)).await;
            assert_eq!(count(&lines, "finish"), 0, "{lines:?}");
            assert!(fake.gaps("release")[0] >= FIRST_RETRY, "{lines:?}");
            if kind == HarnessKind::Codex {
                let args = std::fs::read_to_string(dir.join("args")).unwrap_or_default();
                assert!(args.contains("--disable view_image"), "{args}");
                assert!(args.contains("--disable codex_hooks"), "{args}");
                assert!(!args.contains("--disable hooks"), "{args}");
                assert!(args.contains("--disable browser_use"), "{args}");
                assert!(
                    args.contains(
                        r#"-c skills.config=[{name="b",enabled=false},{name="my deploy",enabled=false}]"#
                    ),
                    "{args}"
                );
                assert!(!args.contains("computer_use"), "{args}");
                assert!(!args.contains(TOKEN), "{args}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    async fn call_batch(dir: &Path) -> Value {
        while !dir.join("mcp").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let raw = std::fs::read_to_string(dir.join("mcp")).unwrap_or_else(|e| panic!("{e}"));
        assert!(!raw.contains(TOKEN));
        let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}"));
        let server = &doc["mcpServers"]["superaligned"];
        let auth = &server["headers"]["Authorization"];
        client(ASK_TIMEOUT)
            .unwrap_or_else(|e| panic!("{e}"))
            .post(server["url"].as_str().unwrap_or_default())
            .header("authorization", auth.as_str().unwrap_or_default())
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "batch", "arguments": {}}}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .json()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[cfg(unix)]
    async fn with_claude(sessions: usize, script: Script) -> (PathBuf, Arc<Fake>, FetchConfig) {
        let (dir, bin) = program("claude", CLAUDE);
        std::fs::write(dir.join("wait"), "").unwrap_or_else(|e| panic!("{e}"));
        let (fake, mut cfg) = serve(sessions, script).await;
        cfg.provider = InferenceProvider::Harness {
            kind: HarnessKind::ClaudeCode,
            model: None,
            bin: Some(bin),
        };
        (dir, fake, cfg)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_program_whose_memories_did_not_arrive_finishes_nothing() {
        for (fails, end) in [(1, "release \"s1\" \"busy\""), (2, "finish \"s1\" null")] {
            let (dir, fake, cfg) = with_claude(1, vec![("batch", 2, status(503))]).await;
            let agent = async {
                for i in 0..fails {
                    let res = call_batch(&dir).await;
                    assert_eq!(res["error"].is_null(), i == 1, "{res}");
                }
                std::fs::remove_file(dir.join("wait")).unwrap_or_else(|e| panic!("{e}"));
                fake.until(end).await;
            };
            let lines = work(&fake, &cfg, agent).await;
            let other = if fails == 1 { "finish" } else { "release" };
            assert_eq!(count(&lines, other), 0, "{lines:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_program_that_takes_too_long_fails_the_session_without_a_check() {
        let (dir, fake, cfg) = with_claude(1, vec![]).await;
        let lines = work(&fake, &cfg, fake.until("release")).await;
        begins(&lines, &["next true null", "release \"s1\" \"failed\""]);
        let _ = std::fs::remove_dir_all(&dir);

        const LATE: &str = r#"cat >/dev/null
echo run >>"$dir/runs"
echo '{"type":"result","subtype":"error","is_error":true,"result":"The request timed out"}'
"#;
        let (dir, bin) = program("claude", LATE);
        let (fake, mut cfg) = serve(1, vec![]).await;
        cfg.provider = InferenceProvider::Harness {
            kind: HarnessKind::ClaudeCode,
            model: None,
            bin: Some(bin),
        };
        let lines = work(&fake, &cfg, fake.until("release")).await;
        begins(&lines, &["next true null", "release \"s1\" \"failed\""]);
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap_or_default();
        assert_eq!(runs.lines().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agent_program_that_uses_a_tool_finishes_and_never_sees_the_token() {
        let (dir, fake, cfg) = with_claude(1, vec![]).await;
        let agent = async {
            assert!(call_batch(&dir).await["error"].is_null());
            std::fs::remove_file(dir.join("wait")).unwrap_or_else(|e| panic!("{e}"));
            fake.until("next false").await;
        };
        assert_eq!(
            work(&fake, &cfg, agent).await,
            [
                "next true null",
                "tool s1 \"batch\"",
                "finish \"s1\" null",
                "next false null",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_an_agent_program_removes_its_folder() {
        let (dir, fake, cfg) = with_claude(1, vec![]).await;
        let started = async {
            while !dir.join("mcp").exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let path = std::fs::read_to_string(dir.join("path")).unwrap_or_default();
            assert!(Path::new(path.trim()).exists(), "{path}");
        };
        assert_eq!(
            work(&fake, &cfg, started).await,
            ["next true null", "release \"s1\" \"stopped\""]
        );
        let path = std::fs::read_to_string(dir.join("path")).unwrap_or_default();
        let agent = Path::new(path.trim()).parent().map(Path::to_owned);
        assert!(agent.is_some_and(|p| !p.exists()), "{path}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_health_check_passes_while_the_worker_asks_for_work() {
        let dir = std::env::temp_dir().join(format!("sa-fetch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let nobody = "http://127.0.0.1:9/healthz";
        assert!(probe(nobody, Some(&dir)).await.is_err());
        let (fake, mut cfg) = serve(1, vec![]).await;
        cfg.state_dir = Some(dir.clone());
        assert_eq!(run(&cfg, fake.until("next false")).await, Ok(()));
        assert_eq!(probe(nobody, Some(&dir)).await, Ok(()));
        std::fs::write(dir.join(ALIVE_FILE), "1").unwrap_or_else(|e| panic!("{e}"));
        assert!(probe(nobody, Some(&dir)).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
