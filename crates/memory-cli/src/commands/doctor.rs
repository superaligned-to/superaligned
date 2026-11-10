use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_service::agent::backend::chat::probe as probe_chat_tools;
use memory_service::agent::backend::codex::probe as probe_codex_tools;
use memory_service::config::Config;
use memory_service::config::LlmProvider;
use memory_service::decide::select::{
    DecisionConfig, DecisionProvider, describe_decision, select_decision_model,
};
use memory_service::decide::{DecisionModel, DecisionRequest, Opt, Question};
use memory_service::doctor::{
    ProbeFetch, ProbeOutcome, ProbeRequest, RateSample, ReqwestProbeFetch, error_of,
    is_throttle_message, namespaces_of, probe_once, refusal, sustained_rate_line,
};
use memory_service::embeddings::{
    EmbedOpts, EmbeddingConfig, Embeddings, create_embeddings, describe_embeddings,
};
use memory_service::env_compat::Env;
use memory_service::llm::cli::{ContainedRunner, Readiness, contained_env};
use memory_service::llm::codex::{
    LoginStatus, ProbeLoginOptions, ProcessSpawner, Spawner, probe_login,
};
use memory_service::llm::openai::OpenAiTransport;
use memory_service::llm::select::{describe_provider, keyless_public_endpoint, select_transport};
use memory_service::llm::{
    CompleteRequest, LlmClient, LlmOptions, Tier, create_llm_client, user_message,
};
use memory_service::llm::{claude, opencode};
use url::Url;

use crate::harness::settings::{parse_settings, settings_path};
use crate::result::CommandResult;
use crate::sys::Sys;
use crate::sys::now_ms;

pub mod harness;
pub mod ollama;
pub mod profiles;
pub mod storage;

use harness::{Install, check_install, is_executable};

type Reader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Exists = Box<dyn Fn(&str) -> bool + Send + Sync>;

pub struct HarnessProbe<F> {
    pub home: String,
    pub env: Env,
    pub read_text: Reader,
    pub executable: Exists,
    pub fetch: F,
    pub timeout_ms: u64,
}

pub fn real_harness_probe(
    home: &str,
    env: &Env,
) -> Result<HarnessProbe<ReqwestProbeFetch>, String> {
    memory_service::tls::install_crypto_provider();
    let fetch = ReqwestProbeFetch::new().map_err(|e| e.message)?;
    Ok(HarnessProbe {
        home: home.to_owned(),
        env: env.clone(),
        read_text: Box::new(|p| std::fs::read_to_string(p).ok()),
        executable: Box::new(is_executable),
        fetch,
        timeout_ms: 5000,
    })
}

pub struct DecisionCheck {
    pub label: String,
    pub model: Arc<dyn DecisionModel>,
}

pub struct ToolsCheck {
    pub label: String,
    pub transport: Arc<OpenAiTransport>,
    pub model: String,
    pub timeout_ms: u64,
}

pub struct DoctorOpts {
    pub login: Option<LoginStatus>,
    pub spawner: Option<Arc<dyn Spawner>>,
    pub now: Box<dyn Fn() -> f64 + Send + Sync>,
    pub rate_probe_calls: u32,
    pub decision: Option<Result<DecisionCheck, String>>,
    pub tools: Option<Result<ToolsCheck, String>>,
    pub cli: Option<Result<Readiness, String>>,
    pub ollama_keep_alive: bool,
}

impl Default for DoctorOpts {
    fn default() -> Self {
        Self {
            login: None,
            spawner: None,
            now: Box::new(now_ms),
            rate_probe_calls: 5,
            decision: None,
            tools: None,
            cli: None,
            ollama_keep_alive: false,
        }
    }
}

async fn probe_get<F: ProbeFetch>(
    deps: &HarnessProbe<F>,
    url: &str,
    method: Option<&str>,
) -> ProbeOutcome {
    probe_once(
        &deps.fetch,
        url,
        &ProbeRequest {
            method: method.map(str::to_owned),
            headers: Vec::new(),
            body: None,
        },
        deps.timeout_ms,
    )
    .await
}

pub async fn check_harness<F: ProbeFetch>(
    deps: &HarnessProbe<F>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let read = |p: &str| (deps.read_text)(p);
    let hermes = crate::commands::install::hermes_home(&deps.env)
        .unwrap_or_else(|| crate::harness::plan::path_join(&[&deps.home, ".hermes"]));
    let install = Install {
        home: &deps.home,
        hermes: &hermes,
        env: &deps.env,
        read: &read,
        executable: &*deps.executable,
    };
    let registry = crate::harness::aclp_registry::registry_path(&deps.home);
    let stale_registry =
        read(&registry).is_some_and(|raw| crate::harness::aclp_registry::has_stale_memory(&raw));
    if stale_registry {
        err.push(format!(
            "aclp registry: {registry} still lists memory as a stdio server (`memory aclp serve`), which no longer exists. Run: memory install claude-code (it removes the entry), or `aclp server remove memory` if you use aclp-ts"
        ));
    }
    let Some(mut failed) = check_install(&install, out, err) else {
        return true;
    };
    failed |= stale_registry;
    let default = settings_path(&deps.env, &deps.home);
    let mut files = Vec::new();
    for harness in harness::installed(&install) {
        if crate::harness::native::IDS.contains(&harness) {
            if let Ok(path) = crate::harness::native::config_path(harness, &deps.home, &deps.env)
                && let Some(raw) = read(&path)
                && let Some(settings_files) =
                    harness::managed_native_settings(harness, &deps.home, &raw)
            {
                let entries = if settings_files.is_empty() {
                    vec![(default.clone(), false)]
                } else {
                    settings_files
                        .into_iter()
                        .map(|file| (file, true))
                        .collect()
                };
                for entry in entries {
                    if !files.contains(&entry) {
                        files.push(entry);
                    }
                }
            }
        } else {
            let entry = (default.clone(), false);
            if !files.contains(&entry) {
                files.push(entry);
            }
        }
    }
    for (configured, selected) in files {
        failed |= check_bridge(deps, &configured, selected, out, err).await;
    }
    failed
}

async fn check_bridge<F: ProbeFetch>(
    deps: &HarnessProbe<F>,
    configured: &str,
    selected: bool,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let isolated_env = selected.then(|| {
        let mut env = deps.env.clone();
        for key in ["MEMORY_URL", "MEMORY_NAMESPACE"] {
            env.remove(key);
        }
        env
    });
    let env = isolated_env.as_ref().unwrap_or(&deps.env);
    let settings = parse_settings(env, (deps.read_text)(configured).as_deref());
    let Some(base) = settings.url.clone() else {
        err.push(format!(
            "bridge reachability: {configured} carries no url, so the bridge has nothing to call"
        ));
        return true;
    };
    let probe = match Url::parse(&base).and_then(|u| u.join("/v1/namespaces")) {
        Ok(u) => u.to_string(),
        Err(_) => {
            err.push(format!(
                "bridge reachability: {configured} carries url {}, which is not a URL (a scheme such as http:// is required), so the bridge has nothing to call",
                JsonValue::String(base).to_json_string()
            ));
            return true;
        }
    };

    let res = match probe_get(deps, &probe, None).await {
        ProbeOutcome::Unreachable(m) => {
            err.push(format!("bridge reachability: {m}"));
            return true;
        }
        ProbeOutcome::Answered(r) => r,
    };
    if res.ok {
        let reachable = namespaces_of(&res);
        if reachable.contains(&settings.namespace) {
            out.push(format!(
                "bridge reachability: {probe} answered {}; the bridge reaches namespace {}",
                res.status, settings.namespace
            ));
        } else {
            err.push(format!(
                "bridge reachability: {probe} answered {}, but the bridge does not reach namespace {} - it reaches {}, so every observation it posts is refused",
                res.status,
                settings.namespace,
                if reachable.is_empty() { "no configured namespace".to_owned() } else { reachable.join(", ") }
            ));
            return true;
        }
    } else {
        err.push(format!(
            "bridge reachability: {}",
            refusal(&probe, res.status, None)
        ));
        return true;
    }

    let mut listing = match Url::parse(&base).and_then(|u| u.join("/v1/memories")) {
        Ok(u) => u,
        Err(_) => return true,
    };
    listing
        .query_pairs_mut()
        .append_pair("namespace", &settings.namespace);
    let memories = listing.to_string();
    let listing_response = match probe_get(deps, &memories, Some("GET")).await {
        ProbeOutcome::Unreachable(message) => {
            err.push(format!("bridge memories: {message}"));
            return true;
        }
        ProbeOutcome::Answered(response) => response,
    };
    if listing_response.ok {
        out.push(format!(
            "bridge memories: {memories} answered {} for namespace {}",
            listing_response.status, settings.namespace
        ));
        return match &settings.aclp_url {
            Some(aclp) => check_aclp(deps, aclp, out, err).await,
            None => false,
        };
    }
    err.push(format!(
        "bridge memories: {}",
        refusal(
            &memories,
            listing_response.status,
            error_of(&listing_response).as_deref()
        )
    ));
    true
}

async fn check_aclp<F: ProbeFetch>(
    deps: &HarnessProbe<F>,
    aclp: &str,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let body =
        r#"{"jsonrpc":"2.0","method":"session.started","params":{"sessionId":"memory-doctor"}}"#;
    let req = ProbeRequest {
        method: Some("POST".to_owned()),
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: Some(body.to_owned()),
    };
    match probe_once(&deps.fetch, aclp, &req, deps.timeout_ms).await {
        ProbeOutcome::Answered(res) if res.status == 202 => {
            out.push(format!(
                "aclp endpoint: {aclp} admitted a session.started notification"
            ));
            false
        }
        ProbeOutcome::Answered(res) => {
            err.push(format!(
                "aclp endpoint: {aclp} answered {} instead of 202, so hooks get no memory; is `memory serve` current?",
                res.status
            ));
            true
        }
        ProbeOutcome::Unreachable(m) => {
            err.push(format!("aclp endpoint: {m}"));
            true
        }
    }
}

pub async fn run_harness_doctor_with<F: ProbeFetch>(deps: &HarnessProbe<F>) -> CommandResult {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let failed = check_harness(deps, &mut out, &mut err).await;
    CommandResult {
        exit_code: u32::from(failed),
        out,
        err,
        linger: false,
    }
}

pub async fn run_harness_doctor(sys: &Sys) -> CommandResult {
    match real_harness_probe(&sys.home, &sys.env) {
        Ok(d) => run_harness_doctor_with(&d).await,
        Err(e) => CommandResult::fail(vec![e]),
    }
}

pub async fn probe_sustained_rate(
    client: &LlmClient,
    calls: u32,
    now: &(dyn Fn() -> f64 + Send + Sync),
) -> Result<RateSample, String> {
    let started = now();
    let mut succeeded = 0;
    let mut throttled = 0;
    for _ in 0..calls {
        let req = CompleteRequest::new(
            Tier::Fast,
            vec![user_message("reply with the single word: ok")],
        );
        match client.complete(&req).await {
            Ok(_) => succeeded += 1,
            Err(e) if is_throttle_message(&e.message) => throttled += 1,
            Err(e) => return Err(e.message),
        }
    }
    Ok(RateSample {
        attempted: calls,
        succeeded,
        throttled,
        elapsed_ms: now() - started,
    })
}

pub fn decision_probe() -> DecisionRequest {
    DecisionRequest {
        state: "memory doctor probe: the sky on a clear day".to_owned(),
        questions: vec![Question::Choice {
            name: "probe".to_owned(),
            instructions: "Which colour is the sky on a clear day?".to_owned(),
            options: vec![Opt::new("blue"), Opt::new("green")],
        }],
        timeout_ms: None,
    }
}

pub async fn check_decision(
    check: &Result<DecisionCheck, String>,
    now: &(dyn Fn() -> f64 + Send + Sync),
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let c = match check {
        Ok(c) => c,
        Err(e) => {
            err.push(format!("decision model: {e}"));
            return true;
        }
    };
    let started = now();
    match c.model.decide(&decision_probe()).await {
        Ok(d) => {
            out.push(format!(
                "decision model: {} answered a two-option choice in {} ms (model {})",
                c.label,
                (now() - started).round(),
                d.model
            ));
            false
        }
        Err(e) => {
            err.push(format!("decision model ({}): {e}", c.label));
            true
        }
    }
}

pub fn tools_check(cfg: &Config) -> Option<Result<ToolsCheck, String>> {
    if cfg.llm_provider != LlmProvider::OpenAi {
        return None;
    }

    memory_service::tls::install_crypto_provider();

    let transport = match OpenAiTransport::connect(&cfg.llm_base_url, cfg.llm_api_key.clone()) {
        Ok(t) => t,
        Err(e) => return Some(Err(e.message)),
    };

    Some(Ok(ToolsCheck {
        label: describe_provider(cfg),
        transport: Arc::new(transport),
        model: cfg.model_fast.clone(),
        timeout_ms: u64::from(cfg.llm_timeout_ms),
    }))
}

pub async fn check_tools(
    check: &Result<ToolsCheck, String>,
    now: &(dyn Fn() -> f64 + Send + Sync),
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let c = match check {
        Ok(c) => c,
        Err(e) => {
            err.push(format!("tool calling: {e}"));
            return true;
        }
    };

    let started = now();

    match probe_chat_tools(&c.transport, &c.model, c.timeout_ms).await {
        Ok(p) => {
            let said = if p.called {
                "the model called the probe tool"
            } else {
                "the model answered in text"
            };

            out.push(format!(
                "tool calling: {} accepted a tools request in {} ms (model {}, {said})",
                c.label,
                (now() - started).round(),
                c.model
            ));
            false
        }
        Err(e) => {
            err.push(format!("tool calling ({}): {e}", c.label));
            true
        }
    }
}

pub fn decision_check(cfg: &Config) -> Option<Result<DecisionCheck, String>> {
    let d = DecisionConfig::from_config(cfg);
    if d.provider == DecisionProvider::None {
        return None;
    }
    let chat = match d.provider {
        DecisionProvider::Chat => match build_client(cfg) {
            Ok(c) => Some((Arc::new(c), cfg.model_fast.clone())),
            Err(e) => return Some(Err(e)),
        },
        _ => None,
    };
    let picked = match select_decision_model(&d, chat, None) {
        Ok(Some(m)) => m,
        Ok(None) => return None,
        Err(e) => return Some(Err(e.to_string())),
    };
    Some(Ok(DecisionCheck {
        label: describe_decision(&d),
        model: picked,
    }))
}

pub async fn cli_check(cfg: &Config) -> Option<Result<Readiness, String>> {
    let env = contained_env(std::env::vars());
    let r = match cfg.llm_provider {
        LlmProvider::Claude => {
            claude::readiness(
                &ContainedRunner,
                &cfg.claude_executable,
                cfg.claude_home.as_deref(),
                &env,
            )
            .await
        }
        LlmProvider::OpenCode => {
            opencode::readiness(
                &ContainedRunner,
                &cfg.opencode_executable,
                &cfg.opencode_home,
                &env,
            )
            .await
        }
        LlmProvider::Codex | LlmProvider::OpenAi | LlmProvider::ChatGpt => return None,
    };
    Some(r.map_err(|e| e.message))
}

fn report_cli(
    name: &str,
    r: &Result<Readiness, String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            err.push(format!("{name} CLI: {e}"));
            return true;
        }
    };
    out.push(format!("{name} CLI: {} ({})", r.executable, r.version));
    out.push(format!("{name} auth: {}", r.login.detail));
    if !r.ready() {
        err.push(format!(
            "{name} is not authenticated - extraction cannot run"
        ));
        return true;
    }
    if !r.login.subscription {
        out.push(
            "warning: authenticated by API key, so calls bill credits rather than the subscription"
                .to_owned(),
        );
    }
    false
}

pub async fn run_doctor_with<F: ProbeFetch>(
    cfg: &Config,
    client: &LlmClient,
    embeddings: Option<&dyn Embeddings>,
    opts: &DoctorOpts,
    harness: &HarnessProbe<F>,
) -> CommandResult {
    let mut out = vec![format!("provider: {}", describe_provider(cfg))];
    let mut err: Vec<String> = Vec::new();
    let mut failed = false;
    if let Some(k) = keyless_public_endpoint(cfg) {
        out.push(format!("warning: {k}"));
    }
    if cfg.llm_provider == memory_service::config::LlmProvider::Codex {
        let spawner: Arc<dyn Spawner> = opts
            .spawner
            .clone()
            .unwrap_or_else(|| Arc::new(ProcessSpawner));
        let login = match &opts.login {
            Some(l) => l.clone(),
            None => {
                probe_login(&ProbeLoginOptions {
                    executable: cfg.codex_executable.clone(),
                    codex_home: cfg.codex_home.clone(),
                    spawner: Arc::clone(&spawner),
                })
                .await
            }
        };
        out.push(format!("codex auth: {}", login.detail));
        if !login.authenticated {
            err.push("codex is not authenticated - extraction cannot run".to_owned());
            failed = true;
        } else {
            if !login.subscription {
                out.push("warning: authenticated by API key, so calls bill credits rather than the subscription".to_owned());
            }
            match probe_codex_tools(&*spawner, &cfg.codex_executable, &cfg.codex_home).await {
                Ok(d) => out.push(format!("codex tools: {d}")),
                Err(e) => out.push(format!("warning: codex tools: {e}")),
            }
        }
    }
    if cfg.llm_provider == LlmProvider::ChatGpt {
        failed |= chatgpt_check(cfg, &mut out, &mut err).await;
    }
    if let Some(r) = &opts.cli
        && report_cli(cfg.llm_provider.as_str(), r, &mut out, &mut err)
    {
        failed = true;
    }
    if matches!(
        cfg.llm_provider,
        LlmProvider::Claude | LlmProvider::OpenCode
    ) {
        err.push(format!(
            "provider {} cannot serve extraction tools - use openai or codex",
            cfg.llm_provider.as_str()
        ));
        failed = true;
    }
    for tier in [Tier::Fast, Tier::Deep] {
        let model = if tier == Tier::Fast {
            &cfg.model_fast
        } else {
            &cfg.model_deep
        };
        let req = CompleteRequest::new(tier, vec![user_message("reply with the single word: ok")]);
        match client.complete(&req).await {
            Ok(r) => out.push(format!(
                "{} tier ({model}): round-trip ok, {}",
                tier.as_str(),
                r.content.trim().chars().take(40).collect::<String>()
            )),
            Err(e) => {
                err.push(format!("{} tier ({model}): {}", tier.as_str(), e.message));
                failed = true;
            }
        }
    }
    match embeddings {
        Some(emb) => {
            out.push(format!(
                "embeddings: {}",
                describe_embeddings(&embedding_config(cfg))
            ));
            let texts = vec!["memory embedding check".to_owned()];
            match emb.embed(&texts, EmbedOpts::default()).await {
                Ok(v) => {
                    let width = v.first().map_or(0, Vec::len);
                    let space = emb.space().map(|s| s.id).unwrap_or_default();
                    out.push(format!(
                        "embedding round-trip ok, {width} dimensions (space {space})"
                    ));
                    if opts.ollama_keep_alive
                        && let Some(w) = ollama::keep_alive_warning(
                            &cfg.embedding_base_url,
                            &cfg.embedding_model,
                            (opts.now)(),
                        )
                        .await
                    {
                        out.push(format!("warning: {w}"));
                    }
                }
                Err(e) => {
                    err.push(format!("embeddings: {e}"));
                    failed = true;
                }
            }
        }
        None => {
            out.push("embeddings: disabled — recall falls back to lexical search alone".to_owned())
        }
    }
    if !failed {
        match probe_sustained_rate(client, opts.rate_probe_calls, &*opts.now).await {
            Ok(s) => {
                out.push(sustained_rate_line(s));
                if s.throttled > 0 {
                    err.push(format!(
                        "the provider throttled {} of {} calls at the projected extraction cadence",
                        s.throttled, s.attempted
                    ));
                    failed = true;
                }
            }
            Err(m) => {
                err.push(format!("sustained rate: {m}"));
                failed = true;
            }
        }
    }
    if let Some(d) = &opts.decision
        && check_decision(d, &*opts.now, &mut out, &mut err).await
    {
        failed = true;
    }
    if let Some(t) = &opts.tools
        && check_tools(t, &*opts.now, &mut out, &mut err).await
    {
        failed = true;
    }
    if check_harness(harness, &mut out, &mut err).await {
        failed = true;
    }
    if profiles::check(cfg, &harness.home, &mut out, &mut err) {
        failed = true;
    }
    CommandResult {
        exit_code: u32::from(failed),
        out,
        err,
        linger: false,
    }
}

pub fn embedding_config(cfg: &Config) -> EmbeddingConfig {
    EmbeddingConfig {
        driver: cfg.embedding_driver.as_str().to_owned(),
        base_url: cfg.embedding_base_url.clone(),
        api_key: cfg.embedding_api_key.clone(),
        model: cfg.embedding_model.clone(),
        dimensions: cfg.embedding_dimensions,
        timeout_ms: u64::from(cfg.embedding_timeout_ms),
        max_retries: cfg.embedding_max_retries,
        client: None,
        data_dir: Some(std::path::PathBuf::from(&cfg.data_dir)),
    }
}

pub fn build_client(cfg: &Config) -> Result<LlmClient, String> {
    memory_service::tls::install_crypto_provider();
    let transport = select_transport(cfg, None).map_err(|e| e.message)?;
    let (fast, deep) = (cfg.model_fast.clone(), cfg.model_deep.clone());
    Ok(create_llm_client(LlmOptions {
        transport,
        max_in_flight: cfg.llm_concurrency as usize,
        max_queue: 256,
        models: Box::new(move || (fast.clone(), deep.clone())),
    }))
}

pub async fn run_doctor_login(
    cfg: &Config,
    sys: &Sys,
    login: Option<LoginStatus>,
) -> CommandResult {
    let client = match build_client(cfg) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let embeddings = match create_embeddings(embedding_config(cfg)) {
        Ok(e) => e,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    let harness = match real_harness_probe(&sys.home, &sys.env) {
        Ok(h) => h,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let opts = DoctorOpts {
        login,
        decision: decision_check(cfg),
        tools: tools_check(cfg),
        cli: cli_check(cfg).await,
        ollama_keep_alive: true,
        ..DoctorOpts::default()
    };
    run_doctor_with(cfg, &client, embeddings.as_deref(), &opts, &harness).await
}

pub async fn run_doctor(cfg: &Config, sys: &Sys) -> CommandResult {
    run_doctor_login(cfg, sys, None).await
}

fn ask_yes(q: &str) -> bool {
    inquire::Confirm::new(q)
        .with_default(false)
        .prompt()
        .unwrap_or(false)
}

async fn ensure_dist(home: &str, data_dir: &str) -> Result<Vec<String>, String> {
    let l = crate::pg_embedded::Layout::at(home, data_dir);
    let ready = crate::pg_embedded::read_install(&l)?
        .is_some_and(|i| crate::pg_embedded::dist::installed(&l.dist(&i.pg, &i.target)));
    if ready {
        return Ok(Vec::new());
    }
    crate::commands::postgres::run_install(&l).await
}

pub async fn run_doctor_cli(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    let mut res = run_doctor(cfg, sys).await;
    let embedded = cfg.storage_driver == memory_service::config::StorageDriver::PostgresEmbedded;
    if embedded && argv.iter().any(|a| a == "--fix") {
        match ensure_dist(&sys.home, &cfg.data_dir).await {
            Ok(lines) => res.out.extend(lines),
            Err(e) => res.err.push(format!("doctor --fix: {e}")),
        }
    }
    let r = storage::report(cfg, &sys.home).await;
    res.out.extend(r.out);
    if !r.err.is_empty() {
        res.err.extend(r.err);
        res.exit_code = 1;
    }
    let prompt = crate::prompt::can_prompt(&crate::prompt::current_io());
    if let Some(h) = storage::offer(cfg.storage_driver, r.memories, false, &|_| false).0 {
        res.out.push(h);
    }
    let asked = std::cell::Cell::new(false);
    let (_, yes) = storage::offer(cfg.storage_driver, r.memories, prompt, &|q| {
        crate::emit(&res);
        asked.set(true);
        ask_yes(q)
    });
    if !asked.get() {
        return res;
    }
    if !yes {
        return CommandResult {
            exit_code: res.exit_code,
            out: vec!["left the store as it is".to_owned()],
            err: Vec::new(),
            linger: false,
        };
    }
    let mut next = CommandResult::ok(Vec::new());
    match ensure_dist(&sys.home, &cfg.data_dir).await {
        Ok(lines) => next.out.extend(lines),
        Err(e) => return CommandResult::fail(vec![format!("could not install PostgreSQL: {e}")]),
    }
    let to = ["--to".to_owned(), "postgres-embedded".to_owned()];
    let moved = crate::commands::migrate_store::run_migrate_store(cfg, &to, config_path, sys).await;
    next.out.extend(moved.out);
    next.err.extend(moved.err);
    next.exit_code = moved.exit_code.max(res.exit_code);
    next
}

#[cfg(test)]
mod tests;

async fn chatgpt_check(cfg: &Config, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    use memory_service::llm::chatgpt_auth::{ChatGptTokens, Endpoints, Store, list_models, status};

    memory_service::tls::install_crypto_provider();
    let store = Store::in_dir(std::path::Path::new(&cfg.data_dir));
    let creds = match store.load() {
        Ok(c) => c,
        Err(e) => {
            err.push(format!("chatgpt auth: {}", e.message));
            return true;
        }
    };
    out.push(format!("chatgpt auth: {}", status(creds.as_ref())));
    if creds.is_none() {
        err.push("not signed in with ChatGPT - run `memory login chatgpt`".to_owned());
        return true;
    }
    let http = match memory_service::llm::openai::http_client() {
        Ok(h) => h,
        Err(e) => {
            err.push(e.message);
            return true;
        }
    };
    let tokens = ChatGptTokens::new(store, http.clone(), Endpoints::default());
    match list_models(&tokens, &http, &cfg.llm_base_url).await {
        Ok(models) => {
            out.push(format!("chatgpt models: {}", models.join(", ")));
            let mut bad = false;
            for m in [&cfg.model_fast, &cfg.model_deep] {
                if !models.contains(m) {
                    err.push(format!("model {m} is not available on this ChatGPT plan"));
                    bad = true;
                }
            }
            bad
        }
        Err(e) => {
            err.push(format!("chatgpt models: {}", e.message));
            true
        }
    }
}
