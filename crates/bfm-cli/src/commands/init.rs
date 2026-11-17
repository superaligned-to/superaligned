use std::path::Path;

use bfm_core::compat::{Env, env_value};
use bfm_core::toml_json;
use bfm_service::config::{
    Config, EmbeddingDriver, expand_tilde, home_config_path, load_config_file, parse_config,
    secret_env_value,
};
use bfm_service::embeddings::EmbeddingConfig;
use bfm_service::llm::codex::LoginStatus;
use bfm_service::settings::read_store;
use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Password, Select, Text};
use serde_json::Value;

use super::doctor::storage::{memory_files, vector_mode};
use super::embedding_catalog::{
    CatalogEntry, EMBEDDING_CATALOG, LOCAL_EMBEDDING_ID, ProvisionPlan, Provisioner,
    check_embedding, find_entry, plan_ollama, plan_provision, same_model,
};
use super::embeddings;
use super::init_agent::{harness_menu, harness_of, run_agent_init};
use super::init_consent::{consent, save, unsaved};
use super::init_discover::{
    Found, Kind, Model, State, discover_net, discover_ollama, harnesses as harnesses_found,
    keyed_origins, ollama_base, probe_note, render,
};
use super::init_plan::{
    CliBackend, InitAnswers, OWNED_KEYS, QUICK_SETUP_EMBEDDING_ID, QUICK_SETUP_NAMESPACES,
    QuickSetupEnv, ROUTE_KEYS, StorageChoice, build_config, check_prompt, collected_secrets,
    defaults, directories_to_create, final_line, is_loopback_url, keep_prev_embedding,
    keep_prev_llm, merge_config, models_state, parse_namespaces, quick_setup_models,
    quick_setup_provider, read_quick_setup_env, reembed_prompt, restart_hint, review_lines,
    route_problem, same_store, schema_defaults, should_auto_start, space_changed, storage_labels,
    terms_note, validate_built_config, validate_data_dir, validate_port, validate_postgres_url,
    validate_url,
};
use super::postgres::{host_pin, run_install};
use crate::args::{has, index_of};
use crate::backend::Backend;
use crate::dispatch::{close_store, open_store};
use crate::pg_embedded::{Layout, ensure_running, read_install};
use crate::prompt::{PromptCancelled, can_prompt, cancelled, current_io, missing_flags};
use crate::result::CommandResult;
use crate::server_guard::{locked, serve_lock_path};
use crate::sys::Sys;

type Ask<T> = Result<T, PromptCancelled>;

fn text(msg: &str, initial: Option<&str>, check: fn(&str) -> Option<String>) -> Ask<String> {
    let mut t = Text::new(msg).with_validator(move |v: &str| {
        Ok(match check(v) {
            Some(m) => Validation::Invalid(m.into()),
            None => Validation::Valid,
        })
    });
    if let Some(i) = initial {
        t = t.with_initial_value(i);
    }
    cancelled(t.prompt())
}

fn plain(_: &str) -> Option<String> {
    None
}

fn confirm(msg: &str, initial: bool) -> Ask<bool> {
    cancelled(Confirm::new(msg).with_default(initial).prompt())
}

fn select(msg: &str, labels: Vec<String>) -> Ask<usize> {
    let pick = cancelled(Select::new(msg, labels.clone()).prompt())?;
    Ok(labels.iter().position(|l| *l == pick).unwrap_or(0))
}

fn select_at(msg: &str, labels: Vec<String>, at: usize) -> Ask<usize> {
    let pick = cancelled(
        Select::new(msg, labels.clone())
            .with_starting_cursor(at)
            .prompt(),
    )?;
    Ok(labels.iter().position(|l| *l == pick).unwrap_or(0))
}

fn secret(msg: &str) -> Ask<String> {
    cancelled(Password::new(msg).without_confirmation().prompt())
}

fn note(body: &str, title: &str) {
    println!("{title}");
    for l in body.lines() {
        println!("  {l}");
    }
}

fn required(v: &str) -> Option<String> {
    v.trim()
        .is_empty()
        .then(|| "name a model (OpenCode wants provider/model)".to_owned())
}

const MANUAL: &str = "manual, not verified";

struct Detected {
    ready: Vec<CliBackend>,
    found: Vec<Found>,
    ollama: Option<Found>,
    codex_login: Option<LoginStatus>,
}

async fn detect_backends(env: &Env, harnesses: bool) -> Ask<Detected> {
    let origins = keyed_origins(env);
    let send_keys = !origins.is_empty()
        && confirm(
            &format!(
                "Send your API key to {} to list its models?",
                origins.join(", ")
            ),
            false,
        )?;
    if let Some(l) = probe_note(harnesses) {
        println!("{l}");
    }
    let (hs, net) = tokio::join!(
        async {
            if harnesses {
                harnesses_found().await
            } else {
                (Vec::new(), None)
            }
        },
        discover_net(env, send_keys)
    );
    let (mut found, codex_login) = hs;
    let ready = CliBackend::ALL
        .into_iter()
        .filter(|b| {
            found
                .iter()
                .any(|f| f.id == b.provider() && f.state == State::Authenticated)
        })
        .collect();
    let ollama = net.iter().find(|f| f.id == "ollama").cloned();
    found.extend(net);
    for l in render(&found) {
        println!("{l}");
    }
    Ok(Detected {
        ready,
        found,
        ollama,
        codex_login,
    })
}

fn models_for(det: &Detected, prov: &str, base: Option<&str>, env: &Env) -> Option<Vec<Model>> {
    let by = |id: &str| {
        det.found
            .iter()
            .find(|f| f.id == id)
            .and_then(|f| f.models.clone())
    };
    if prov != "openai" {
        return by(prov);
    }
    let base = base?.trim_end_matches('/');
    if base == format!("{}/v1", ollama_base(env)) {
        return by("ollama");
    }
    let cfg = env_value(env, "BFM_LLM_BASE_URL")?;
    (cfg.trim_end_matches('/') == base)
        .then(|| by("llm-endpoint"))
        .flatten()
}

fn typed(msg: &str, hint: Option<&str>) -> Ask<String> {
    Ok(text(&format!("{msg} ({MANUAL})"), hint, required)?
        .trim()
        .to_owned())
}

fn ask_model(msg: &str, models: Option<&[Model]>, hint: Option<&str>) -> Ask<String> {
    let names: Vec<String> = models
        .into_iter()
        .flatten()
        .filter(|m| m.kind != Kind::Embedding)
        .map(|m| m.name.clone())
        .collect();
    if names.is_empty() {
        return typed(msg, hint);
    }
    let mut labels = names.clone();
    labels.push(format!("Type a model name  ({MANUAL})"));
    let i = select(msg, labels)?;
    match names.get(i) {
        Some(n) => Ok(n.clone()),
        None => typed(msg, hint),
    }
}

fn ask_key(prev: Option<&str>, likely: bool) -> Ask<Option<String>> {
    if let Some(k) = prev
        && confirm("Keep the saved API key?", true)?
    {
        return Ok(Some(k.to_owned()));
    }
    if confirm("Does this endpoint need an API key?", likely)? {
        return Ok(Some(secret("Inference API key")?));
    }
    Ok(None)
}

fn ask_url(prev: Option<&Config>, env: &Env) -> Ask<(String, Option<String>)> {
    let openai = schema_defaults().llm_base_url;
    let base = text("Base URL", Some(&openai), validate_url)?
        .trim()
        .to_owned();
    let saved = prev
        .filter(|p| p.llm_base_url == base && secret_env_value(env, "llm_api_key").is_none())
        .and_then(|p| p.llm_api_key.as_deref());
    let key = ask_key(saved, base == openai)?;
    Ok((base, key))
}

async fn ollama_choice(det: &mut Detected, env: &Env) -> Ask<Option<(String, String)>> {
    loop {
        let cur = det.ollama.clone();
        if let Some(f) = cur.as_ref().filter(|f| f.state == State::Reachable) {
            let m = ask_model("Model", f.models.as_deref(), None)?;
            return Ok(Some((format!("{}/v1", ollama_base(env)), m)));
        }
        note(
            cur.as_ref().map_or("", |f| f.reason.as_str()),
            "Ollama is not available",
        );
        let pick = select(
            "What now?",
            vec!["Check again".to_owned(), "Choose another".to_owned()],
        )?;
        if pick != 0 {
            return Ok(None);
        }
        let f = discover_ollama(&ollama_base(env)).await;
        det.found.retain(|x| x.id != "ollama");
        det.found.push(f.clone());
        det.ollama = Some(f);
    }
}

enum Src {
    Keep,
    Harness(CliBackend),
    Ollama,
    Endpoint,
    Url,
}

async fn ask_default(
    a: &mut InitAnswers,
    det: &mut Detected,
    prev: Option<&Config>,
    env: &Env,
) -> Ask<()> {
    loop {
        let mut menu: Vec<(String, Src)> = Vec::new();
        if let Some(p) = prev {
            menu.push((
                format!(
                    "Keep current  ({} / {})",
                    p.llm_provider.as_str(),
                    p.model_fast
                ),
                Src::Keep,
            ));
        }
        for b in &det.ready {
            menu.push((b.label().to_owned(), Src::Harness(*b)));
        }
        let ollama = match &det.ollama {
            Some(f) if f.state == State::Reachable => {
                let n = f
                    .models
                    .iter()
                    .flatten()
                    .filter(|m| m.kind != Kind::Embedding)
                    .count();
                format!("reachable, {n} text model(s)")
            }
            _ => "not reachable; install or start it, then check again".to_owned(),
        };
        menu.push((format!("Ollama  ({ollama})"), Src::Ollama));
        if let Some(f) = det.found.iter().find(|f| f.id == "llm-endpoint") {
            menu.push((
                format!("Configured endpoint  ({})", f.reason),
                Src::Endpoint,
            ));
        }
        menu.push((
            "Any OpenAI-compatible endpoint  (OpenAI, a gateway, a hosted provider; type a URL)"
                .to_owned(),
            Src::Url,
        ));
        let idx = select(
            "Which model provider should run text jobs?",
            menu.iter().map(|(l, _)| l.clone()).collect(),
        )?;
        a.routes.clear();
        match &menu[idx].1 {
            Src::Keep => {
                if let Some(p) = prev {
                    keep_prev_llm(p, env, a);
                }
                return Ok(());
            }
            Src::Harness(b) => {
                let hint = b.models().map(|m| m.0);
                let m = ask_model(
                    "Model",
                    models_for(det, b.provider(), None, env).as_deref(),
                    hint.as_deref(),
                )?;
                set_llm(a, b.provider(), None, None, m);
                return Ok(());
            }
            Src::Ollama => {
                if let Some((base, m)) = ollama_choice(det, env).await? {
                    set_llm(a, "openai", Some(base), None, m);
                    return Ok(());
                }
            }
            Src::Endpoint => {
                let Some(base) = env_value(env, "BFM_LLM_BASE_URL") else {
                    continue;
                };
                let m = ask_model(
                    "Model",
                    models_for(det, "openai", Some(&base), env).as_deref(),
                    None,
                )?;
                let key = ask_key(None, false)?;
                set_llm(a, "openai", Some(base), key, m);
                return Ok(());
            }
            Src::Url => {
                let (base, key) = ask_url(prev, env)?;
                let openai = schema_defaults().llm_base_url;
                let hint = (base == openai).then(|| defaults().model_fast);
                let m = match models_for(det, "openai", Some(&base), env) {
                    Some(ms) => ask_model("Model", Some(&ms), hint.as_deref())?,
                    None => typed("Model", hint.as_deref())?,
                };
                set_llm(a, "openai", Some(base), key, m);
                return Ok(());
            }
        }
    }
}

fn set_llm(a: &mut InitAnswers, prov: &str, base: Option<String>, key: Option<String>, m: String) {
    a.llm_provider = prov.to_owned();
    a.llm_base_url = base;
    a.llm_api_key = key;
    a.model_fast.clone_from(&m);
    a.model_deep = m;
}

fn ask_route(
    job: &'static str,
    a: &mut InitAnswers,
    det: &Detected,
    prev: Option<&Config>,
    env: &Env,
) -> Ask<()> {
    let allowed = |p: &str| job != "extraction" || matches!(p, "openai" | "codex");
    let mut provs: Vec<String> = Vec::new();
    provs.push(a.llm_provider.clone());
    provs.extend(det.ready.iter().map(|b| b.provider().to_owned()));
    provs.push("openai".to_owned());
    provs.retain(|p| allowed(p));
    let mut seen = Vec::new();
    provs.retain(|p| {
        let fresh = !seen.contains(p);
        seen.push(p.clone());
        fresh
    });
    let labels = provs
        .iter()
        .map(|p| {
            if *p == a.llm_provider {
                format!("{p}  (same as the default)")
            } else {
                p.clone()
            }
        })
        .collect();
    let prov = provs[select(&format!("Provider for {job}"), labels)?].clone();
    let have_openai = a.llm_provider == "openai" || a.routes.iter().any(|(_, p, _)| p == "openai");
    if prov == "openai" && !have_openai {
        let (base, key) = ask_url(prev, env)?;
        a.llm_base_url = Some(base);
        a.llm_api_key = key;
    }
    let base = a.llm_base_url.clone();
    let hint = (prov == a.llm_provider).then(|| a.model_fast.clone());
    let m = ask_model(
        &format!("Model for {job}"),
        models_for(det, &prov, base.as_deref(), env).as_deref(),
        hint.as_deref(),
    )?;
    a.routes.retain(|(j, _, _)| *j != job);
    a.routes.push((job, prov, m));
    Ok(())
}

fn ask_routes(
    a: &mut InitAnswers,
    det: &Detected,
    prev: Option<&Config>,
    env: &Env,
    quick: bool,
) -> Ask<()> {
    let mut jobs: Vec<&'static str> = ROUTE_KEYS.iter().map(|r| r.0).collect();
    if quick {
        if route_problem(a).is_none() {
            return Ok(());
        }
        jobs = vec!["extraction"];
    } else if confirm("Use this for every text job?", a.routes.is_empty())? {
        a.routes.clear();
        if route_problem(a).is_none() {
            return Ok(());
        }
        jobs = vec!["extraction"];
    }
    if let Some(p) = route_problem(a) {
        note(&p, "Extraction needs its own route");
    }
    for job in jobs {
        ask_route(job, a, det, prev, env)?;
    }
    Ok(())
}

fn tool_exists(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_command(cmd: &[String]) -> Result<(), String> {
    let Some((bin, args)) = cmd.split_first() else {
        return Err("no command".to_owned());
    };
    match std::process::Command::new(bin).args(args).status() {
        Err(e) => Err(e.to_string()),
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!(
            "{bin} exited {}",
            s.code().map_or("null".to_owned(), |c| c.to_string())
        )),
    }
}

fn ask_embedding_key(base_url: &str, likely_hosted: bool) -> Ask<Option<String>> {
    let host = url::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| base_url.to_owned());
    if confirm(&format!("Does {host} need an API key?"), likely_hosted)? {
        return Ok(Some(secret("Embedding API key")?));
    }
    Ok(None)
}

fn embedding_answers(
    entry: &CatalogEntry,
    base_url: &str,
    reuse: Option<String>,
    a: &mut InitAnswers,
) -> Ask<()> {
    let key = match reuse {
        Some(k) => Some(k),
        None => ask_embedding_key(base_url, entry.provisioner == Provisioner::None)?,
    };
    a.embedding_base_url = base_url.to_owned();
    a.embedding_model = entry.model.to_owned();
    a.embedding_dimensions = Some(entry.dimensions);
    a.embedding_api_key = key;
    Ok(())
}

enum Pick {
    Keep,
    Local(String),
    Catalog(usize),
    Other,
    KeywordOnly,
}

fn embedding_menu(prev: Option<&Config>, ollama: Option<&Found>) -> Vec<(String, Pick)> {
    let mut menu = Vec::new();
    if let Some(p) = prev {
        let cur = if p.embedding_driver == EmbeddingDriver::None {
            "keyword search only".to_owned()
        } else {
            format!("{} at {}", p.embedding_model, p.embedding_base_url)
        };
        menu.push((format!("Keep current  ({cur})"), Pick::Keep));
    }
    let local: Vec<&str> = ollama
        .and_then(|f| f.models.as_ref())
        .into_iter()
        .flatten()
        .filter(|m| m.kind == Kind::Embedding)
        .map(|m| m.name.as_str())
        .collect();
    for name in &local {
        let rec = if same_model(name, LOCAL_EMBEDDING_ID) {
            ", recommended local"
        } else {
            ""
        };
        menu.push((
            format!("{name}  (already downloaded in Ollama{rec})"),
            Pick::Local((*name).to_owned()),
        ));
    }
    for (i, e) in EMBEDDING_CATALOG.iter().enumerate() {
        if e.provisioner == Provisioner::Ollama && local.iter().any(|n| same_model(n, e.model)) {
            continue;
        }
        let rec = if e.id == LOCAL_EMBEDDING_ID {
            "recommended local: "
        } else {
            ""
        };
        menu.push((format!("{}  ({rec}{})", e.label, e.note), Pick::Catalog(i)));
    }
    menu.push((
        "Something else  (any OpenAI-compatible endpoint)".to_owned(),
        Pick::Other,
    ));
    menu.push((
        "None  (keyword search only, no embedding model)".to_owned(),
        Pick::KeywordOnly,
    ));
    menu
}

async fn provision(entry: &CatalogEntry, ollama: &mut Option<Found>, env: &Env) -> Ask<bool> {
    if entry.provisioner != Provisioner::Ollama {
        match plan_provision(entry, &tool_exists) {
            ProvisionPlan::Manual { command, missing } => note(
                &format!(
                    "{}\n\nBFM cannot run this: {missing} is not installed.",
                    command.join(" ")
                ),
                &format!("Run this yourself to serve {}", entry.model),
            ),
            ProvisionPlan::Run { command, what } => {
                if confirm(&format!("Let BFM {what} now?"), false)? {
                    println!("{}", command.join(" "));
                    match run_command(&command) {
                        Ok(()) => println!("{} is ready", entry.model),
                        Err(d) => {
                            println!("that did not finish: {d}");
                            note(
                                &command.join(" "),
                                "Run this yourself before starting the service",
                            );
                        }
                    }
                } else {
                    note(&command.join(" "), "Run this before starting the service");
                }
            }
            ProvisionPlan::NothingToDo { .. } => {}
        }
        return Ok(true);
    }
    let base = ollama_base(env);
    loop {
        let cur = match ollama.clone() {
            Some(f) => f,
            None => {
                let f = discover_ollama(&base).await;
                *ollama = Some(f.clone());
                f
            }
        };
        match plan_ollama(entry, &cur, tool_exists("ollama")) {
            ProvisionPlan::Manual { command, missing } => {
                note(
                    &format!("{}\n\n{missing}", command.join(" ")),
                    &format!("To use {}", entry.model),
                );
                let pick = select(
                    "What now?",
                    vec!["Check again".to_owned(), "Choose another".to_owned()],
                )?;
                if pick != 0 {
                    return Ok(false);
                }
                *ollama = Some(discover_ollama(&base).await);
            }
            ProvisionPlan::NothingToDo { .. } | ProvisionPlan::Run { .. } => return Ok(true),
        }
    }
}

async fn verify(a: &mut InitAnswers, env: &Env) -> Ask<bool> {
    let url = a.embedding_base_url.clone();
    if !confirm(&check_prompt(&url), is_loopback_url(&url))? {
        println!("configured, not verified");
        return Ok(true);
    }
    let cfg = EmbeddingConfig {
        driver: "openai-compatible".to_owned(),
        base_url: url,
        api_key: a
            .embedding_api_key
            .clone()
            .or_else(|| secret_env_value(env, "embedding_api_key")),
        model: a.embedding_model.clone(),
        dimensions: a.embedding_dimensions,
        timeout_ms: 15_000,
        max_retries: 0,
        client: None,
        data_dir: None,
    };
    match check_embedding(cfg).await {
        Ok(n) => {
            println!("verified ({n} dims)");
            if a.embedding_dimensions.is_none() {
                a.embedding_dimensions = u32::try_from(n).ok();
            }
            Ok(true)
        }
        Err(e) => {
            println!("the check failed: {e}");
            let pick = select(
                "What now?",
                vec!["Choose another".to_owned(), "Keep it unverified".to_owned()],
            )?;
            Ok(pick != 0)
        }
    }
}

async fn ask_embeddings(
    a: &mut InitAnswers,
    prev: Option<&Config>,
    ollama: Option<&Found>,
    env: &Env,
) -> Ask<()> {
    let mut ollama = ollama.cloned();
    let url = format!("{}/v1", ollama_base(env));
    loop {
        let menu = embedding_menu(prev, ollama.as_ref());
        let labels = menu.iter().map(|(l, _)| l.clone()).collect();
        let idx = select("Which embedding model?", labels)?;
        a.keyword_only = false;
        match &menu[idx].1 {
            Pick::Keep => {
                if let Some(p) = prev {
                    keep_prev_embedding(p, env, a);
                }
                return Ok(());
            }
            Pick::KeywordOnly => {
                a.keyword_only = true;
                return Ok(());
            }
            Pick::Other => {
                let d = defaults();
                a.embedding_base_url = text(
                    "Embedding endpoint",
                    Some(d.embedding_base_url),
                    validate_url,
                )?;
                a.embedding_model = text("Embedding model", Some(d.embedding_model), plain)?;
                let width = text(
                    "Dimensions, or blank to adopt whatever the provider returns",
                    None,
                    |v| {
                        if v.trim().is_empty() {
                            None
                        } else {
                            validate_port(v)
                        }
                    },
                )?;
                a.embedding_dimensions = width.trim().parse::<u32>().ok();
                a.embedding_api_key = ask_embedding_key(&a.embedding_base_url, false)?;
            }
            Pick::Local(name) => {
                a.embedding_base_url.clone_from(&url);
                a.embedding_model.clone_from(name);
                a.embedding_dimensions = EMBEDDING_CATALOG
                    .iter()
                    .find(|e| same_model(name, e.model))
                    .map(|e| e.dimensions);
                a.embedding_api_key = ask_embedding_key(&url, false)?;
            }
            Pick::Catalog(i) => {
                let entry = &EMBEDDING_CATALOG[*i];
                if !provision(entry, &mut ollama, env).await? {
                    continue;
                }
                let base = if entry.provisioner == Provisioner::Ollama {
                    url.as_str()
                } else {
                    entry.base_url
                };
                embedding_answers(entry, base, None, a)?;
            }
        }
        if verify(a, env).await? {
            return Ok(());
        }
    }
}

async fn collect(det: &mut Detected, prev: Option<&Config>, env: &Env) -> Ask<InitAnswers> {
    let d = defaults();
    let mut a = InitAnswers {
        data_dir: text(
            "Where should memories live?",
            Some(d.data_dir),
            validate_data_dir,
        )?,
        ..InitAnswers::default()
    };
    ask_default(&mut a, det, prev, env).await?;
    ask_routes(&mut a, det, prev, env, false)?;
    let ollama = det.ollama.clone();
    ask_embeddings(&mut a, prev, ollama.as_ref(), env).await?;
    let ns = text("Namespaces, comma separated", Some("team"), |v| {
        parse_namespaces(v).err()
    })?;
    a.namespaces = parse_namespaces(&ns).unwrap_or_default();
    a.listen_address = if select(
        "Who should reach this server?",
        vec![
            "This machine only  (loopback)".to_owned(),
            "Other machines too  (put TLS in front of it)".to_owned(),
        ],
    )? == 0
    {
        "127.0.0.1".to_owned()
    } else {
        "0.0.0.0".to_owned()
    };
    let port = text(
        "Port to listen on",
        Some(&d.listen_port.to_string()),
        validate_port,
    )?;
    a.listen_port = port.trim().parse().unwrap_or(d.listen_port);
    Ok(a)
}

struct Quick {
    answers: InitAnswers,
    login: Option<LoginStatus>,
    env_secrets: Vec<&'static str>,
}

async fn collect_quick(sys: &Sys, prev: Option<&Config>) -> Ask<Quick> {
    let env: QuickSetupEnv = read_quick_setup_env(&sys.env);
    let sd = schema_defaults();
    let mut det = detect_backends(&sys.env, !env.has_llm_key).await?;
    let chosen = quick_setup_provider(env.has_llm_key, &det.ready);
    if let Some(p) = &env.llm_base_url_problem {
        println!("{p}");
    }
    let backend = CliBackend::ALL
        .into_iter()
        .find(|b| Some(b.provider()) == chosen);
    let d = defaults();
    let mut a = InitAnswers {
        data_dir: d.data_dir.to_owned(),
        namespaces: QUICK_SETUP_NAMESPACES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        listen_address: d.listen_address.to_owned(),
        listen_port: d.listen_port,
        ..InitAnswers::default()
    };
    match (chosen, backend) {
        (Some("openai"), _) => {
            let base = match env.llm_base_url.clone() {
                Some(b) => b,
                None => text(
                    "Base URL of the OpenAI-compatible endpoint",
                    Some(&sd.llm_base_url),
                    validate_url,
                )?,
            };
            let (f, dp) = match quick_setup_models(&base, &env) {
                Some(m) => m,
                None => {
                    let ms = models_for(&det, "openai", Some(&base), &sys.env);
                    let m = ask_model("Model", ms.as_deref(), None)?;
                    (m.clone(), m)
                }
            };
            set_llm(&mut a, "openai", Some(base), None, f);
            a.model_deep = dp;
        }
        (_, Some(b)) => {
            let (f, dp) = match b.models() {
                Some(m) => m,
                None => {
                    let ms = models_for(&det, b.provider(), None, &sys.env);
                    let m = ask_model("Model", ms.as_deref(), None)?;
                    (m.clone(), m)
                }
            };
            set_llm(&mut a, b.provider(), None, None, f);
            a.model_deep = dp;
        }
        _ => ask_default(&mut a, &mut det, prev, &sys.env).await?,
    }
    ask_routes(&mut a, &det, prev, &sys.env, true)?;
    let is_codex = a.llm_provider == "codex" || a.routes.iter().any(|(_, p, _)| p == "codex");
    let Some(entry) = find_entry(QUICK_SETUP_EMBEDDING_ID) else {
        return Err(PromptCancelled);
    };
    let reuse = (a.llm_provider == "openai" && a.llm_base_url.as_deref() == Some(entry.base_url))
        .then(|| a.llm_api_key.clone())
        .flatten();
    if let Some(p) = prev {
        keep_prev_embedding(p, &sys.env, &mut a);
    } else if env.has_embedding_key {
        a.embedding_base_url = entry.base_url.to_owned();
        a.embedding_model = entry.model.to_owned();
        a.embedding_dimensions = Some(entry.dimensions);
    } else {
        embedding_answers(entry, entry.base_url, reuse, &mut a)?;
    }
    let mut env_secrets = Vec::new();
    if env.has_llm_key {
        env_secrets.push("BFM_LLM_API_KEY");
    }
    if env.has_embedding_key {
        env_secrets.push("BFM_EMBEDDING_API_KEY");
    }
    Ok(Quick {
        answers: a,
        login: if is_codex { det.codex_login } else { None },
        env_secrets,
    })
}

async fn setup_embedded(home: &str, data_dir: &str) -> Ask<Result<(), String>> {
    let l = Layout::at(home, data_dir);
    let ready = read_install(&l)
        .ok()
        .flatten()
        .is_some_and(|i| crate::pg_embedded::dist::installed(&l.dist(&i.pg, &i.target)));
    if !ready {
        let pin = match host_pin() {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        if !confirm(
            &format!(
                "Download PostgreSQL {} for {} ({} MB) into {}?",
                pin.version,
                pin.target,
                pin.size / 1_000_000,
                l.root.display()
            ),
            true,
        )? {
            return Ok(Err("PostgreSQL was not downloaded".to_owned()));
        }
        match run_install(&l).await {
            Ok(lines) => lines.iter().for_each(|x| println!("{x}")),
            Err(e) => return Ok(Err(e)),
        }
    }
    let run = match ensure_running(&l).await {
        Ok(r) => r,
        Err(e) => return Ok(Err(e)),
    };
    let mode = vector_mode(&run.dsn).await;
    let _ = run.stop_if_started().await;
    Ok(mode.map(|m| println!("managed PostgreSQL is ready (vectors {m}); `bfm serve` starts it")))
}

async fn choose_storage(data_dir: &str, quick: bool, home: &str) -> Ask<StorageChoice> {
    let mb = host_pin().ok().map(|p| p.size / 1_000_000);
    let mut pick = quick.then_some(0);
    loop {
        let idx = match pick.take() {
            Some(i) => i,
            None => select_at("Where should BFM keep memories?", storage_labels(mb), 0)?,
        };
        match idx {
            0 => match setup_embedded(home, &expand_tilde(data_dir)).await? {
                Ok(()) => return Ok(StorageChoice::Embedded),
                Err(e) => {
                    println!("managed PostgreSQL is not available: {e}");
                    if confirm("Use a SQLite file instead?", true)? {
                        return Ok(StorageChoice::Sqlite);
                    }
                }
            },
            1 => {
                let url = text("PostgreSQL URL", None, validate_postgres_url)?;
                match vector_mode(url.trim()).await {
                    Ok(m) => {
                        println!("connected; vectors {m}");
                        return Ok(StorageChoice::Postgres(url.trim().to_owned()));
                    }
                    Err(e) => println!("could not use that database: {e}"),
                }
            }
            _ => return Ok(StorageChoice::Sqlite),
        }
    }
}

async fn copy_existing_files(a: &InitAnswers, target: &str, sys: &Sys) -> Ask<()> {
    let dir = expand_tilde(&a.data_dir);
    let n = memory_files(Path::new(&dir));
    if n == 0 {
        return Ok(());
    }
    let to = a.storage.driver();
    if !confirm(
        &format!("Copy the {n} memories already in {dir} into {to} now? The files stay."),
        true,
    )? {
        note(
            &format!("bfm migrate-store --from-tree {dir}  (with storage_driver set to {to})"),
            "The files were left out of the new store",
        );
        return Ok(());
    }
    let cfg = match load_config_file(target, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(e) => {
            println!("could not reload {target}: {}", e.text());
            return Ok(());
        }
    };
    let mut argv = vec!["--from-tree".to_owned(), dir.clone()];
    if let StorageChoice::Postgres(url) = &a.storage {
        argv.extend(["--database-url".to_owned(), url.clone()]);
    }
    let r = super::migrate_store::run_migrate_store(&cfg, &argv, target, sys).await;
    r.out.iter().chain(&r.err).for_each(|l| println!("{l}"));
    Ok(())
}

pub(super) fn write_config(target: &str, cfg: &Value, home: &str) -> Result<(), String> {
    if let Some(p) = validate_built_config(cfg, home) {
        return Err(p);
    }
    if let Some(dir) = Path::new(target).parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = format!("{target}.bfm-{}.tmp", std::process::id());
    crate::private_file::write_private(&tmp, &toml_json::to_string(cfg))
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn manual_next_steps() {
    note("bfm doctor\nbfm serve", "Then");
}

fn offer_service() -> Ask<bool> {
    confirm(
        "Keep BFM running in the background, starting at login and after crashes?",
        true,
    )
}

fn offer_linger(sys: &Sys) -> Ask<()> {
    if cfg!(target_os = "macos") {
        return Ok(());
    }
    let user = sys.env.get("USER").cloned().unwrap_or_default();
    let shown = super::systemd::exec(
        "loginctl",
        &["show-user", &user, "--property=Linger", "--value"],
    );
    if user.is_empty() || shown.stdout.trim() == "yes" {
        return Ok(());
    }
    if !confirm(
        "Also start BFM at boot, before you log in? (loginctl enable-linger)",
        true,
    )? {
        return Ok(());
    }
    let done = super::systemd::exec("loginctl", &["enable-linger", &user]);
    if done.status != Some(0) {
        note(
            &format!(
                "loginctl enable-linger {user}
{}",
                done.stderr.trim()
            ),
            "Could not enable lingering; run this yourself",
        );
    }
    Ok(())
}

async fn start_service(target: &str, sys: &Sys) -> CommandResult {
    let cfg = match load_config_file(target, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
    };
    let installed = super::service::run_service(&cfg, &["install".to_owned()], target, sys).await;
    if !installed.out.is_empty() {
        note(&installed.out.join("\n"), "bfm service install");
    }
    if !installed.err.is_empty() {
        note(&installed.err.join("\n"), "bfm service install: problems");
    }
    installed
}

async fn auto_start(
    target: &str,
    login: Option<LoginStatus>,
    service: bool,
    sys: &Sys,
) -> CommandResult {
    let cfg = match load_config_file(target, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
    };
    let doctor = super::doctor::run_doctor_login(&cfg, sys, login).await;
    if !doctor.out.is_empty() {
        note(&doctor.out.join("\n"), "doctor");
    }
    if !doctor.err.is_empty() {
        note(&doctor.err.join("\n"), "doctor: problems");
    }
    if !should_auto_start(doctor.exit_code) {
        manual_next_steps();
        return doctor;
    }
    if service {
        return start_service(target, sys).await;
    }
    let daemon = crate::daemon::run_daemon_command(&cfg, "start", target).await;
    if !daemon.out.is_empty() {
        note(&daemon.out.join("\n"), "bfm start");
    }
    if !daemon.err.is_empty() {
        note(&daemon.err.join("\n"), "bfm start: problems");
    }
    daemon
}

fn offer_local_hooks(config_path: &str) -> Ask<()> {
    if !confirm("Wire up agents on this machine now?", true)? {
        note(
            &format!("bfm install <harness> --config {config_path}"),
            "Run this later to wire up an agent",
        );
        return Ok(());
    }
    let picked = cancelled(
        MultiSelect::new("Which agents?", harness_menu())
            .with_validator(|s: &[inquire::list_option::ListOption<&String>]| {
                Ok(if s.is_empty() {
                    Validation::Invalid("pick at least one".into())
                } else {
                    Validation::Valid
                })
            })
            .prompt(),
    )?;
    let cmds: Vec<String> = picked
        .iter()
        .filter_map(|l| harness_of(l))
        .map(|h| format!("bfm install {h} --config {config_path}"))
        .collect();
    note(&cmds.join("\n"), "Wire up the agents you chose");
    Ok(())
}

async fn rebuild_space(next: &Config, b: Option<&Backend>, sys: &Sys) -> Ask<bool> {
    let show = |r: &CommandResult| r.out.iter().chain(&r.err).for_each(|l| println!("{l}"));
    println!(
        "A new embedding model means re-embedding the memories already stored. The old vectors stay until the new ones are complete."
    );
    let dry = embeddings::run(
        next,
        &["rebuild".to_owned(), "--dry-run".to_owned()],
        b,
        &sys.home,
    )
    .await;
    show(&dry);
    if dry.exit_code != 0
        || !confirm(
            &reembed_prompt(&next.embedding_base_url),
            is_loopback_url(&next.embedding_base_url),
        )?
    {
        return Ok(false);
    }
    let done = embeddings::run(next, &["rebuild".to_owned()], b, &sys.home).await;
    show(&done);
    Ok(done.exit_code == 0)
}

async fn switch_space(mut next: Config, sys: &Sys) -> Ask<bool> {
    let (backend, pg) = match open_store(&mut next, &sys.home, true).await {
        Ok(s) => s,
        Err(e) => {
            println!("could not open the store to re-embed: {e}");
            return Ok(false);
        }
    };
    let done = rebuild_space(&next, backend.as_ref(), sys).await;
    close_store(backend, pg.as_ref(), &sys.home).await;
    done
}

fn note_after_switch(sys: &Sys) {
    if locked(&serve_lock_path(&sys.home)) {
        note(
            "bfm restart, then bfm embeddings rebuild",
            "A server is running: restart it, then embed what it wrote during the switch",
        );
    }
    note(
        "bfm stop\nbfm embeddings rebuild --prune-old",
        "Optional, later: free the old vectors once you are happy with the new model",
    );
}

async fn review_and_confirm(
    a: &InitAnswers,
    existing: Option<&Value>,
    login: Option<&LoginStatus>,
) -> Ask<bool> {
    let keys: Vec<String> = read_store(&expand_tilde(&a.data_dir))
        .await
        .map(|e| e.into_iter().map(|(k, _)| k).collect())
        .unwrap_or_default();
    for l in review_lines(a, existing, login, &keys) {
        println!("{l}");
    }
    let ok = confirm("Save these changes?", false)?;
    if !ok {
        println!("Nothing was written.");
    }
    Ok(ok)
}

fn restart_note(sys: &Sys) {
    let svc = if cfg!(target_os = "macos") {
        super::service::plist_path(&sys.home)
    } else {
        super::systemd::unit_path(&sys.home)
    };
    let running = locked(&serve_lock_path(&sys.home));
    if let Some(cmd) = restart_hint(running, Path::new(&svc).exists()) {
        note(
            cmd,
            "Restart BFM so it reads the saved config; setup does not restart it",
        );
    }
}

fn read_existing(target: &str) -> Option<Value> {
    toml_json::parse(&std::fs::read_to_string(target).ok()?).ok()
}

async fn run_reconfigure(target: &str, sys: &Sys) -> Ask<CommandResult> {
    let Some(existing) = read_existing(target) else {
        return Ok(CommandResult::fail(vec![format!(
            "could not read {target} as TOML; choose Start over"
        )]));
    };
    let prev = match load_config_file(target, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(e) => return Ok(CommandResult::fail(vec![e.text().to_owned()])),
    };
    let mut det = detect_backends(&sys.env, true).await?;
    let mut a = InitAnswers {
        data_dir: prev.data_dir.clone(),
        ..InitAnswers::default()
    };
    ask_default(&mut a, &mut det, Some(&prev), &sys.env).await?;
    ask_routes(&mut a, &det, Some(&prev), &sys.env, false)?;
    let ollama = det.ollama.clone();
    ask_embeddings(&mut a, Some(&prev), ollama.as_ref(), &sys.env).await?;
    if !review_and_confirm(&a, Some(&existing), det.codex_login.as_ref()).await? {
        return Ok(CommandResult::ok(Vec::new()));
    }
    let merged = merge_config(&existing, &build_config(&a), &OWNED_KEYS);
    let (probe, g) = consent(&merged, det.codex_login.as_ref(), sys).await?;
    match save(&g, target, &merged, &sys.home) {
        Ok(true) => {}
        Ok(false) => return Ok(unsaved(target)),
        Err(e) => {
            return Ok(CommandResult::fail(vec![format!(
                "nothing was written to {target}: {e}"
            )]));
        }
    }
    println!("updated {target}; everything else in it was kept");
    println!("{}.", models_state(&probe));
    restart_note(sys);
    Ok(CommandResult::ok(Vec::new()))
}

async fn run_server_init(target: &str, force: bool, sys: &Sys) -> Ask<CommandResult> {
    if Path::new(target).exists() && !force {
        match select(
            &format!("{target} already exists. What now?"),
            vec![
                "Change inference and embeddings (keep everything else)".to_owned(),
                "Start over".to_owned(),
                "Leave it".to_owned(),
            ],
        )? {
            0 => return run_reconfigure(target, sys).await,
            1 => {}
            _ => {
                println!("Left the existing config alone.");
                return Ok(CommandResult::ok(Vec::new()));
            }
        }
    }
    let quick_setup = select(
        "How should this be set up?",
        vec![
            "Quick setup (recommended defaults)  (a couple of questions)".to_owned(),
            "Step-by-step  (answer every question)".to_owned(),
        ],
    )? == 0;
    let prev = if Path::new(target).exists() {
        load_config_file(target, &sys.env, &sys.home, true).ok()
    } else {
        None
    };
    let quick = if quick_setup {
        Some(collect_quick(sys, prev.as_ref()).await?)
    } else {
        None
    };
    let mut login = quick.as_ref().and_then(|q| q.login.clone());
    let mut answers = match &quick {
        Some(q) => q.answers.clone(),
        None => {
            let mut det = detect_backends(&sys.env, true).await?;
            let a = collect(&mut det, prev.as_ref(), &sys.env).await?;
            login = det.codex_login;
            a
        }
    };
    answers.storage = choose_storage(&answers.data_dir, quick_setup, &sys.home).await?;
    if let Some((body, title)) = terms_note(&answers.llm_provider) {
        note(body, title);
    }
    let mut cfg = build_config(&answers);
    if let Some(problem) = validate_built_config(&cfg, &sys.home) {
        eprintln!("the answers do not produce a loadable config: {problem}");
        return Ok(cancelled_result());
    }
    if !review_and_confirm(&answers, read_existing(target).as_ref(), login.as_ref()).await? {
        return Ok(CommandResult::ok(Vec::new()));
    }
    let (probe, g) = consent(&cfg, login.as_ref(), sys).await?;
    if !g.save {
        return Ok(unsaved(target));
    }
    if let Some(p) = prev.as_ref()
        && let Ok(next) = parse_config(&cfg, &sys.env, &sys.home)
        && same_store(p, &next)
        && space_changed(p, &answers)
    {
        if switch_space(next, sys).await? {
            note_after_switch(sys);
        } else {
            keep_prev_embedding(p, &sys.env, &mut answers);
            cfg = build_config(&answers);
            note(
                "Run bfm init again to retry the switch.\nbfm embeddings rebuild continues a rebuild that stopped part way.",
                "The embedding model was not switched; the config keeps the previous one",
            );
        }
    }
    for dir in directories_to_create(&answers) {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return Ok(CommandResult::fail(vec![format!(
                "could not create {dir}: {e}"
            )]));
        }
        println!("created {dir}");
    }
    if let Err(e) = write_config(target, &cfg, &sys.home) {
        return Ok(CommandResult::fail(vec![format!(
            "could not write {target}: {e}"
        )]));
    }
    let n = collected_secrets(&answers).len();
    let with_keys = if n == 0 {
        String::new()
    } else {
        format!(", holding {n} API key(s)")
    };
    println!("wrote {target} (mode 600{with_keys})");
    restart_note(sys);
    if let Some(q) = &quick
        && !q.env_secrets.is_empty()
    {
        note(
            &format!(
                "{} stayed in the environment and the file does not carry them.\nExport them wherever BFM runs, such as the service's environment file.",
                q.env_secrets.join(" and ")
            ),
            "Keys",
        );
    }
    copy_existing_files(&answers, target, sys).await?;
    offer_local_hooks(target)?;
    if !g.auto_start {
        manual_next_steps();
        println!("{}", final_line(&probe, false));
        return Ok(CommandResult::ok(Vec::new()));
    }
    let service = offer_service()?;
    if service {
        offer_linger(sys)?;
    }
    if !quick_setup {
        if service {
            let installed = start_service(target, sys).await;
            println!("Server setup complete; {}.", models_state(&probe));
            return Ok(installed);
        }
        manual_next_steps();
        println!("Server setup complete; {}.", models_state(&probe));
        return Ok(CommandResult::ok(Vec::new()));
    }
    let result = auto_start(target, login, service, sys).await;
    println!("{}", final_line(&probe, result.exit_code == 0));
    Ok(result)
}

fn read_value(argv: &[String], name: &str) -> Option<String> {
    let i = index_of(argv, &format!("--{name}"))?;
    argv.get(i + 1).filter(|v| !v.starts_with("--")).cloned()
}

pub async fn run_init(argv: &[String], sys: &Sys) -> CommandResult {
    let target = read_value(argv, "config").map_or_else(
        || home_config_path(&sys.home),
        |c| std::path::absolute(&c).map_or(c, |p| p.to_string_lossy().into_owned()),
    );
    let force = has(argv, "--force");
    if !can_prompt(&current_io()) {
        return CommandResult::fail(missing_flags(
            "init",
            &["--config <path>", "or copy config.example.json and edit it"],
        ));
    }
    println!("BFM setup");
    let kind = match select(
        "What are you setting up?",
        vec![
            "A BFM server  (stores memories, runs extraction, serves agents)".to_owned(),
            "An agent on this machine  (connects to a server someone already runs)".to_owned(),
        ],
    ) {
        Ok(k) => k,
        Err(_) => return cancelled_result(),
    };
    let res = if kind == 1 {
        run_agent_init(&sys.home).await
    } else {
        run_server_init(&target, force, sys).await
    };
    res.unwrap_or_else(|_| cancelled_result())
}

fn cancelled_result() -> CommandResult {
    CommandResult {
        exit_code: 1,
        out: Vec::new(),
        err: Vec::new(),
        linger: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::init_plan::{Probe, save_choice};

    #[test]
    fn the_menu_lists_downloaded_models_before_the_catalogue() {
        let ollama = Found {
            id: "ollama".to_owned(),
            label: "Ollama".to_owned(),
            state: State::Reachable,
            reason: String::new(),
            models: Some(vec![
                Model {
                    name: "nomic-embed-text:latest".to_owned(),
                    kind: Kind::Embedding,
                },
                Model {
                    name: "qwen2.5:7b".to_owned(),
                    kind: Kind::Text,
                },
            ]),
        };
        let menu = embedding_menu(None, Some(&ollama));
        assert!(matches!(&menu[0].1, Pick::Local(n) if n == "nomic-embed-text:latest"));
        assert!(menu[0].0.contains("recommended local"));
        let catalog = menu
            .iter()
            .filter(|(_, p)| matches!(p, Pick::Catalog(_)))
            .count();
        assert_eq!(catalog, EMBEDDING_CATALOG.len() - 1);
        assert!(matches!(menu.last().map(|m| &m.1), Some(Pick::KeywordOnly)));
        let bare = embedding_menu(None, None);
        assert!(bare.iter().any(|(l, _)| l.contains("recommended local")));
    }

    fn answers() -> InitAnswers {
        InitAnswers {
            data_dir: "~/.bfm/data".to_owned(),
            llm_provider: "openai".to_owned(),
            llm_base_url: Some("http://127.0.0.1:11434/v1".to_owned()),
            model_fast: "m1".to_owned(),
            model_deep: "m1".to_owned(),
            embedding_base_url: "http://127.0.0.1:11434/v1".to_owned(),
            embedding_model: "nomic-embed-text".to_owned(),
            embedding_dimensions: Some(768),
            namespaces: vec!["team".to_owned()],
            listen_address: "127.0.0.1".to_owned(),
            listen_port: 8787,
            ..InitAnswers::default()
        }
    }

    fn temp_home() -> String {
        let d = std::env::temp_dir().join(format!("bfm-init-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&d).is_ok());
        d.to_string_lossy().into_owned()
    }

    fn load(target: &str, home: &str) -> Config {
        load_config_file(target, &Env::new(), home, true).unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[test]
    fn a_written_config_is_toml_that_loads_and_keyword_only_loads() {
        let home = temp_home();
        let target = format!("{home}/bfm.toml");
        assert!(write_config(&target, &build_config(&answers()), &home).is_ok());
        let c = load(&target, &home);
        assert_eq!(c.model_fast, "m1");
        assert!(c.judge_provider.is_none() && c.extraction_provider.is_none());
        let mut a = answers();
        a.keyword_only = true;
        assert!(write_config(&target, &build_config(&a), &home).is_ok());
        let body = std::fs::read_to_string(&target).unwrap_or_default();
        assert!(body.contains("embedding_driver = \"none\""));
        assert_eq!(load(&target, &home).embedding_driver, EmbeddingDriver::None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn reconfiguring_keeps_unrelated_keys_and_a_failed_validation_writes_nothing() {
        let home = temp_home();
        let target = format!("{home}/bfm.toml");
        let mut a = answers();
        a.storage = crate::commands::init_plan::StorageChoice::Postgres(
            "postgres://u:pw@db:5432/x".to_owned(),
        );
        assert!(write_config(&target, &build_config(&a), &home).is_ok());
        let before = std::fs::read_to_string(&target).unwrap_or_default();
        let existing = read_existing(&target).unwrap_or(Value::Null);
        let mut next = answers();
        next.model_fast = "m2".to_owned();
        next.model_deep = "m2".to_owned();
        let merged = merge_config(&existing, &build_config(&next), &OWNED_KEYS);
        assert!(write_config(&target, &merged, &home).is_ok());
        let after = std::fs::read_to_string(&target).unwrap_or_default();
        assert!(after.contains("database_url = \"postgres://u:pw@db:5432/x\""));
        assert!(after.contains("model_fast = \"m2\"") && before.contains("model_fast = \"m1\""));
        let bad = merge_config(
            &existing,
            &Value::Object(
                vec![("llm_provider".to_owned(), Value::String("nope".to_owned()))]
                    .into_iter()
                    .collect(),
            ),
            &OWNED_KEYS,
        );
        assert!(write_config(&target, &bad, &home).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap_or_default(), after);
        let left = std::fs::read_dir(&home).map_or(0, Iterator::count);
        assert_eq!(left, 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_refused_save_leaves_the_prior_config_bytes_alone() {
        let home = temp_home();
        let target = format!("{home}/bfm.toml");
        assert!(write_config(&target, &build_config(&answers()), &home).is_ok());
        let before = std::fs::read(&target).ok();
        let mut a = answers();
        a.llm_provider = "claude".to_owned();
        let next = build_config(&a);
        let p = Probe::Failed(vec!["incompatible"]);
        assert_eq!(
            save(&save_choice(&p, false), &target, &next, &home),
            Ok(false)
        );
        assert_eq!(std::fs::read(&target).ok(), before);
        assert_eq!(
            save(&save_choice(&p, true), &target, &next, &home),
            Ok(true)
        );
        assert_ne!(std::fs::read(&target).ok(), before);
    }
}
