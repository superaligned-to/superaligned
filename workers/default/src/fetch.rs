use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aclp_hooks::cloud::Bearer;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent::{
    ANTHROPIC_VERSION, anthropic_messages_url, anthropic_with_prompt, chat_with_prompt, harness,
    parse_secs, redact_secrets,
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
const MODEL_TIMEOUT: Duration = Duration::from_secs(600);
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const LAST_WORD: Duration = Duration::from_secs(5);
const MIN_WAIT: Duration = Duration::from_secs(1);
const SHORT_WAIT: Duration = Duration::from_secs(5);
const FIRST_RETRY: Duration = Duration::from_secs(15);
const BUSY_WAIT: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(300);
const REFUSED_WAIT: Duration = Duration::from_secs(600);
const MAX_WAIT: Duration = Duration::from_secs(3600);
const GRACE: Duration = Duration::from_secs(180);
const FINISH_TRIES: u32 = 5;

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
    wait_sec: u64,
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
    open: Option<Open>,
    problem: Option<Reason>,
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
    if set(env, "ANTHROPIC_API_KEY").is_some() {
        out.insert("SUPERALIGNED_PROVIDER".into(), "anthropic".into());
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
    if url::Url::parse(&url).is_err() {
        return Err(format!("invalid {URL_ENV}: {url}"));
    }
    Ok(Some(FetchConfig {
        url: url.trim_end_matches('/').to_owned(),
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
    let (_, rest) = err.split_once("returned HTTP ")?;
    rest.get(..3)?.parse().ok()
}

fn reason_for(err: &str) -> Reason {
    if err.starts_with("mcp ") {
        return Reason::Busy;
    }
    let lower = err.to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if is_usage_limit(err) || says(&["credit balance", "insufficient credit"]) {
        return Reason::NoCredit;
    }
    match http_status(err) {
        Some(401 | 403) => Reason::KeyRefused,
        Some(402) => Reason::NoCredit,
        Some(404) => Reason::NoModel,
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
        None if is_throttle_error(err) => Reason::Busy,
        None => Reason::Failed,
    }
}

fn backoff(fails: u32) -> Duration {
    FIRST_RETRY
        .saturating_mul(1 << fails.saturating_sub(1).min(8))
        .min(MAX_RETRY)
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_config())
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
            open: None,
            problem: None,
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

    async fn post(&self, path: &str, body: &Value) -> Result<reqwest::Response, Trouble> {
        let res = self
            .platform
            .post(format!("{}/v1/worker/{path}", self.cfg.url))
            .bearer_auth(&self.cfg.token)
            .json(body)
            .send()
            .await
            .map_err(|e| {
                Trouble::Later(redact_secrets(&e.to_string(), Some(&self.cfg.token)), None)
            })?;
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
            Ok(res) if matches!(res.status().as_u16(), 401 | 403) => Some(Reason::KeyRefused),
            Ok(_) => None,
        }
    }

    async fn ask_model(&self, a: &Answer) -> Result<String, String> {
        let mut mcp = Mcp::new(&self.cfg.url, Bearer::Key(self.cfg.token.clone()))?;
        mcp.url = format!("{}/v1/worker/mcp?session={}", self.cfg.url, a.session);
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
                    &mcp,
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
                    &mcp,
                    &a.graph,
                    &a.system,
                    &a.task,
                )
                .await
            }
            InferenceProvider::Harness { kind, model, bin } => {
                let prompt = format!("{}\n\n{}", a.system, a.task);
                harness(*kind, bin.as_deref(), model.as_deref(), &mcp, &prompt).await
            }
            _ => Err("no model".to_owned()),
        }
    }

    async fn finish(&mut self, session: &str) {
        let body = json!({ "session": session });
        for i in 1..=FINISH_TRIES {
            match self.post("finish", &body).await {
                Ok(_) => return self.say(&format!("learned {session}")),
                Err(Trouble::Later(err, after)) if i < FINISH_TRIES => {
                    self.say(&format!("could not finish {session}: {err}"));
                    tokio::time::sleep(after.unwrap_or_else(|| backoff(i))).await;
                }
                Err(Trouble::Later(err, _)) => {
                    return self.say(&format!("could not finish {session}: {err}"));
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
        let res = tokio::select! {
            res = self.ask_model(&a) => res,
            never = self.beat() => match never {},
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
                let reason = reason_for(&err);
                let err = crate::scrub::scrub_text(&err);
                self.say(&format!("{session} was not learned: {err}"));
                let body = json!({ "session": session, "reason": reason.as_str() });
                let _ = self.post("release", &body).await;
                if reason.is_problem() {
                    self.problem = Some(reason);
                    self.fails += 1;
                    backoff(self.fails)
                } else if reason == Reason::Busy {
                    BUSY_WAIT
                } else {
                    SHORT_WAIT
                }
            }
        };
        self.open = None;
        self.alive(wait);
        wait
    }

    async fn cycle(&mut self) -> Duration {
        if self.started || self.problem.is_some() {
            self.problem = self.check_model().await;
        }
        let body = json!({
            "model": self.model_name(),
            "problem": self.problem.map(Reason::as_str),
            "started": self.started,
        });
        let answer = match self.post("next", &body).await {
            Ok(res) => res
                .json::<Answer>()
                .await
                .map_err(|_| Trouble::Later("the answer is not readable".to_owned(), None)),
            Err(e) => Err(e),
        };
        let answer = match answer {
            Ok(a) => a,
            Err(Trouble::Refused) => {
                self.say("Superaligned refused the token. Create a new command under Settings > AI > Your own worker");
                return REFUSED_WAIT;
            }
            Err(Trouble::Closed) => return BUSY_WAIT,
            Err(Trouble::Later(err, after)) => {
                self.say(&format!("could not reach {}: {err}", self.cfg.url));
                self.fails += 1;
                return after.unwrap_or_else(|| backoff(self.fails));
            }
        };
        self.started = false;
        if let Some(problem) = self.problem {
            self.say(match problem {
                Reason::KeyRefused => "the model refused the key",
                _ => "the model does not answer",
            });
            self.fails += 1;
            let wait = backoff(self.fails);
            self.alive(wait);
            return wait;
        }
        if answer.state == "open" {
            return self.learn(answer).await;
        }
        self.fails = 0;
        self.say(match answer.state.as_str() {
            "idle" => "no session is waiting",
            "busy" => "another session is still open",
            "paused" => "learning is paused",
            _ => "another provider learns now",
        });
        let wait = Duration::from_secs(answer.wait_sec).clamp(MIN_WAIT, MAX_WAIT);
        self.alive(wait);
        wait
    }

    async fn leave(&mut self) {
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
        Ok(Some(cfg)) => run(&cfg, stop).await,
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
            (
                "anthropic returned HTTP 403 Forbidden: x",
                Reason::KeyRefused,
            ),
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
                Reason::NoModel,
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
            ("agent did not finish", Reason::Failed),
        ] {
            assert_eq!(reason_for(err), reason, "{err}");
        }
    }

    #[test]
    fn retries_slow_down_and_stay_under_five_minutes() {
        let secs: Vec<u64> = [1, 2, 3, 5, 6, 40].map(|n| backoff(n).as_secs()).to_vec();
        assert_eq!(secs, [15, 30, 60, 240, 300, 300]);
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Model {
        Works,
        Hangs,
        Refuses,
    }

    struct Fake {
        model: Model,
        opened: Mutex<bool>,
        seen: Mutex<Vec<String>>,
    }

    impl Fake {
        fn saw(&self, line: String) {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line);
        }

        fn lines(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        async fn until(&self, start: &str) {
            while !self.lines().iter().any(|l| l.starts_with(start)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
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
        if !body["problem"].is_null() {
            return Json(json!({"state": "problem", "wait_sec": 1})).into_response();
        }
        let mut opened = f.opened.lock().unwrap_or_else(PoisonError::into_inner);
        if *opened {
            return Json(json!({"state": "idle", "wait_sec": 1})).into_response();
        }
        *opened = true;
        Json(json!({"state": "open", "session": "s1", "graph": "home", "system": "Rules", "task": "Text"}))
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
        let result = if body["method"] == "tools/list" {
            json!({"tools": [{"name": "batch", "description": "Write", "inputSchema": {"type": "object", "properties": {"operations": {"type": "array"}}}}]})
        } else {
            f.saw(format!("tool {session} {}", body["params"]["name"]));
            json!({"content": [{"type": "text", "text": "saved"}], "isError": false})
        };
        Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
    }

    async fn chat(
        State(f): State<Arc<Fake>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(bearer(&headers), format!("Bearer {KEY}"));
        f.saw("chat".to_owned());
        if f.model == Model::Hangs {
            std::future::pending::<()>().await;
        }
        let wrote = body["messages"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
        let msg = if wrote {
            json!({"role": "assistant", "content": "done"})
        } else {
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "batch", "arguments": "{\"operations\":[]}"}}]})
        };
        Json(json!({"choices": [{"message": msg, "finish_reason": "stop"}]})).into_response()
    }

    async fn serve(model: Model) -> (Arc<Fake>, FetchConfig) {
        let fake = Arc::new(Fake {
            model,
            opened: Mutex::new(false),
            seen: Mutex::new(Vec::new()),
        });
        let closed = |path: &'static str| {
            post(
                move |State(f): State<Arc<Fake>>, Json(body): Json<Value>| async move {
                    f.saw(format!("{path} {} {}", body["session"], body["reason"]));
                    StatusCode::NO_CONTENT
                },
            )
        };
        let router = Router::new()
            .route("/v1/worker/next", post(next))
            .route("/v1/worker/mcp", post(tools))
            .route("/v1/worker/finish", closed("finish"))
            .route("/v1/worker/release", closed("release"))
            .route("/v1/chat/completions", post(chat))
            .route(
                "/v1/models",
                get(|State(f): State<Arc<Fake>>| async move {
                    if f.model == Model::Refuses {
                        StatusCode::UNAUTHORIZED
                    } else {
                        StatusCode::OK
                    }
                }),
            )
            .with_state(Arc::clone(&fake));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url = format!("http://{addr}");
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

    async fn run_until(model: Model, line: &str) -> Vec<String> {
        let (fake, cfg) = serve(model).await;
        let work = run(&cfg, fake.until(line));
        let res = tokio::time::timeout(Duration::from_secs(20), work)
            .await
            .unwrap_or_else(|_| panic!("no {line:?} in {:?}", fake.lines()));
        assert_eq!(res, Ok(()));
        fake.lines()
    }

    #[tokio::test]
    async fn a_session_is_learned_finished_and_followed_by_the_next_ask() {
        assert_eq!(
            run_until(Model::Works, "next false").await,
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
            run_until(Model::Hangs, "chat").await,
            ["next true null", "chat", "release \"s1\" \"stopped\""]
        );
    }

    #[tokio::test]
    async fn a_refused_model_key_is_reported_without_taking_a_session() {
        assert_eq!(
            run_until(Model::Refuses, "next").await,
            ["next true \"key_refused\""]
        );
    }

    #[tokio::test]
    async fn the_health_check_passes_while_the_worker_asks_for_work() {
        let dir = std::env::temp_dir().join(format!("sa-fetch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let nobody = "http://127.0.0.1:9/healthz";
        assert!(probe(nobody, Some(&dir)).await.is_err());
        let (fake, mut cfg) = serve(Model::Works).await;
        cfg.state_dir = Some(dir.clone());
        assert_eq!(run(&cfg, fake.until("next false")).await, Ok(()));
        assert_eq!(probe(nobody, Some(&dir)).await, Ok(()));
        std::fs::write(dir.join(ALIVE_FILE), "1").unwrap_or_else(|e| panic!("{e}"));
        assert!(probe(nobody, Some(&dir)).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
