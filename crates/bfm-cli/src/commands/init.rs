use std::path::Path;

use bfm_core::compat::Env;
use bfm_core::js_json::JsonValue;
use bfm_service::config::{
    Config, EmbeddingDriver, expand_tilde, home_config_path, load_config_file, parse_config,
    secret_env_value,
};
use bfm_service::embeddings::EmbeddingConfig;
use bfm_service::llm::codex::LoginStatus;
use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Password, Select, Text};

use super::doctor::storage::{memory_files, vector_mode};
use super::embedding_catalog::{
    CatalogEntry, EMBEDDING_CATALOG, LOCAL_EMBEDDING_ID, ProvisionPlan, Provisioner,
    check_embedding, find_entry, plan_ollama, plan_provision, same_model,
};
use super::embeddings;
use super::init_agent::{harness_menu, harness_of, run_agent_init};
use super::init_discover::{
    Found, Kind, State, discover_net, discover_ollama, harnesses as harnesses_found, keyed_origins,
    ollama_base, render,
};
use super::init_plan::{
    CliBackend, InitAnswers, LOCAL_RUNTIMES, QUICK_SETUP_EMBEDDING_ID, QUICK_SETUP_NAMESPACES,
    QuickSetupEnv, StorageChoice, build_config, check_prompt, collected_secrets, defaults,
    directories_to_create, is_loopback_url, keep_prev_embedding, parse_namespaces,
    quick_setup_models, quick_setup_provider, read_quick_setup_env, reembed_prompt, same_store,
    schema_defaults, should_auto_start, space_changed, storage_labels, terms_note,
    validate_built_config, validate_data_dir, validate_port, validate_postgres_url, validate_url,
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

type ProviderAnswers = (String, Option<String>, Option<String>, String, String);

fn required(v: &str) -> Option<String> {
    v.trim()
        .is_empty()
        .then(|| "name a model (OpenCode wants provider/model)".to_owned())
}

fn ask_cli_models(b: CliBackend) -> Ask<ProviderAnswers> {
    let (fast, deep) = b.models().unzip();
    let fast = text("Fast model", fast.as_deref(), required)?;
    let deep = text("Deep model", deep.as_deref(), required)?;
    Ok((b.provider().to_owned(), None, None, fast, deep))
}

struct Detected {
    ready: Vec<CliBackend>,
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
    println!("checking which agent CLIs are signed in on this machine");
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
        ollama,
        codex_login,
    })
}

fn ask_provider(ready: &[CliBackend]) -> Ask<ProviderAnswers> {
    let d = defaults();
    let mut labels = vec![
        "OpenAI-compatible endpoint  (OpenAI, a gateway, a hosted provider, or a local model)"
            .to_owned(),
    ];
    labels.extend(ready.iter().map(|b| b.label().to_owned()));
    let pick = select("Which model provider should run extraction?", labels)?;
    if let Some(b) = pick.checked_sub(1).and_then(|i| ready.get(i)) {
        return ask_cli_models(*b);
    }
    let openai = schema_defaults().llm_base_url;
    let mut labels = vec![format!("OpenAI  ({openai})")];
    labels.extend(
        LOCAL_RUNTIMES
            .iter()
            .map(|r| format!("{}  ({})", r.label, r.base_url)),
    );
    labels.push("Something else  (type a URL)".to_owned());
    let idx = select("Which endpoint?", labels.clone())?;
    let base = if idx == labels.len() - 1 {
        text("Base URL", Some("http://10.0.0.7:8000/v1"), validate_url)?
    } else if idx == 0 {
        openai.clone()
    } else {
        LOCAL_RUNTIMES[idx - 1].base_url.to_owned()
    };
    let runtime = LOCAL_RUNTIMES.iter().find(|r| r.base_url == base);
    let is_openai = base == openai;
    let fast_default = runtime.map_or(
        if is_openai {
            d.model_fast.clone()
        } else {
            "local-model".to_owned()
        },
        |r| r.model_hint.to_owned(),
    );
    let deep_default = runtime.map_or(
        if is_openai {
            d.model_deep.clone()
        } else {
            "local-model".to_owned()
        },
        |r| r.model_hint.to_owned(),
    );
    let key = if confirm("Does this endpoint need an API key?", is_openai)? {
        Some(secret("Inference API key")?)
    } else {
        None
    };
    let fast = text("Fast model", Some(&fast_default), plain)?;
    let deep = text("Deep model", Some(&deep_default), plain)?;
    Ok(("openai".to_owned(), Some(base), key, fast, deep))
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
                if confirm(&format!("Let BFM {what} now?"), true)? {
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

async fn collect(det: &Detected, prev: Option<&Config>, env: &Env) -> Ask<InitAnswers> {
    let d = defaults();
    let mut a = InitAnswers {
        data_dir: text(
            "Where should memories live?",
            Some(d.data_dir),
            validate_data_dir,
        )?,
        ..InitAnswers::default()
    };
    let (prov, base, key, fast, deep) = ask_provider(&det.ready)?;
    a.llm_provider = prov;
    a.llm_base_url = base;
    a.llm_api_key = key;
    a.model_fast = fast;
    a.model_deep = deep;
    ask_embeddings(&mut a, prev, det.ollama.as_ref(), env).await?;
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
    let det = detect_backends(&sys.env, !env.has_llm_key).await?;
    let chosen = quick_setup_provider(env.has_llm_key, &det.ready);
    if let Some(p) = &env.llm_base_url_problem {
        println!("{p}");
    }
    let backend = CliBackend::ALL
        .into_iter()
        .find(|b| Some(b.provider()) == chosen);
    let (prov, base, key, fast, deep) = match (chosen, backend) {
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
                    println!("{base} serves models this setup cannot guess; name them");
                    (
                        text("Fast model", None, plain)?,
                        text("Deep model", None, plain)?,
                    )
                }
            };
            ("openai".to_owned(), Some(base), None, f, dp)
        }
        (_, Some(b)) => match b.models() {
            Some((f, dp)) => (b.provider().to_owned(), None, None, f, dp),
            None => ask_cli_models(b)?,
        },
        _ => ask_provider(&det.ready)?,
    };
    let d = defaults();
    let is_codex = prov == "codex";
    let Some(entry) = find_entry(QUICK_SETUP_EMBEDDING_ID) else {
        return Err(PromptCancelled);
    };
    let reuse = (prov == "openai" && base.as_deref() == Some(entry.base_url))
        .then(|| key.clone())
        .flatten();
    let mut a = InitAnswers {
        data_dir: d.data_dir.to_owned(),
        namespaces: QUICK_SETUP_NAMESPACES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        listen_address: d.listen_address.to_owned(),
        listen_port: d.listen_port,
        llm_provider: prov,
        llm_base_url: base,
        llm_api_key: key,
        model_fast: fast,
        model_deep: deep,
        ..InitAnswers::default()
    };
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

fn write_config(target: &str, cfg: &JsonValue) -> std::io::Result<()> {
    if let Some(dir) = Path::new(target).parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = format!("{target}.memory-{}.tmp", std::process::id());
    let body = format!("{}\n", cfg.to_json_pretty_string());
    crate::private_file::write_private(&tmp, &body)?;
    std::fs::rename(&tmp, target).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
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

async fn run_server_init(target: &str, force: bool, sys: &Sys) -> Ask<CommandResult> {
    if Path::new(target).exists()
        && !force
        && !confirm(&format!("{target} already exists. Replace it?"), false)?
    {
        println!("Left the existing config alone.");
        return Ok(CommandResult::ok(Vec::new()));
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
    let mut answers = match &quick {
        Some(q) => q.answers.clone(),
        None => {
            let det = detect_backends(&sys.env, true).await?;
            collect(&det, prev.as_ref(), &sys.env).await?
        }
    };
    answers.storage = choose_storage(&answers.data_dir, quick_setup, &sys.home).await?;
    if let Some((body, title)) = terms_note(&answers.llm_provider) {
        note(body, title);
    }
    let mut cfg = build_config(&answers);
    if let Some(problem) = validate_built_config(&cfg, &sys.home) {
        eprintln!("the answers do not produce a loadable config: {problem}");
        return Ok(CommandResult {
            exit_code: 1,
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        });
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
    if let Err(e) = write_config(target, &cfg) {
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
    let service = offer_service()?;
    if service {
        offer_linger(sys)?;
    }
    if !quick_setup {
        if service {
            let installed = start_service(target, sys).await;
            println!("Server setup complete.");
            return Ok(installed);
        }
        manual_next_steps();
        println!("Server setup complete.");
        return Ok(CommandResult::ok(Vec::new()));
    }
    let login = quick.and_then(|q| q.login);
    let result = auto_start(target, login, service, sys).await;
    println!(
        "{}",
        if result.exit_code == 0 {
            "BFM is running."
        } else {
            "Server setup complete, but BFM is not running yet."
        }
    );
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
    use crate::commands::init_discover::Model;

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
}
