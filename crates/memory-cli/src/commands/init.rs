use std::path::Path;

use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Password, Select, Text};
use memory_core::js_json::JsonValue;
use memory_service::config::{expand_tilde, home_config_path, load_config_file};
use memory_service::env_compat::Env;
use memory_service::llm::cli::{ContainedRunner, contained_env, discover};
use memory_service::llm::codex::{LoginStatus, ProbeLoginOptions, ProcessSpawner, probe_login};
use memory_service::llm::{claude, opencode};

use super::doctor::storage::{memory_files, vector_mode};
use super::embedding_catalog::{
    CatalogEntry, EMBEDDING_CATALOG, ProvisionPlan, Provisioner, find_entry, plan_provision,
};
use super::init_agent::{harness_menu, harness_of, run_agent_init};
use super::init_plan::{
    CliBackend, DECISION_CHOICES, InitAnswers, LOCAL_RUNTIMES, QUICK_SETUP_EMBEDDING_ID,
    QUICK_SETUP_NAMESPACES, QuickSetupEnv, StorageChoice, build_config, collected_secrets,
    decision_key_note, defaults, directories_to_create, has_decision_env_key, parse_namespaces,
    quick_setup_decision, quick_setup_models, quick_setup_provider, read_quick_setup_env,
    schema_defaults, should_auto_start, storage_labels, terms_note, validate_built_config,
    validate_data_dir, validate_port, validate_postgres_url, validate_url,
};
use super::postgres::{host_pin, run_install};
use crate::args::{has, index_of};
use crate::pg_embedded::{Layout, ensure_running, read_install};
use crate::prompt::{PromptCancelled, can_prompt, cancelled, current_io, missing_flags};
use crate::result::CommandResult;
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
    codex_login: Option<LoginStatus>,
}

async fn detect_backends() -> Detected {
    println!("checking which agent CLIs are signed in on this machine");
    let sd = schema_defaults();
    let env = contained_env(std::env::vars());
    let codex = async {
        let exe = discover(&sd.codex_executable, "codexExecutable")
            .await
            .ok()?;
        Some(
            probe_login(&ProbeLoginOptions {
                executable: exe,
                codex_home: sd.codex_home.clone(),
                spawner: std::sync::Arc::new(ProcessSpawner),
            })
            .await,
        )
    };
    let cl = claude::readiness(
        &ContainedRunner,
        &sd.claude_executable,
        sd.claude_home.as_deref(),
        &env,
    );
    let oc = opencode::readiness(
        &ContainedRunner,
        &sd.opencode_executable,
        &sd.opencode_home,
        &env,
    );
    let (codex, cl, oc) = tokio::join!(codex, cl, oc);
    let mut ready = Vec::new();
    if codex.as_ref().is_some_and(|l| l.authenticated) {
        ready.push(CliBackend::Codex);
    }
    if cl.is_ok_and(|r| r.ready()) {
        ready.push(CliBackend::Claude);
    }
    if oc.is_ok_and(|r| r.ready()) {
        ready.push(CliBackend::OpenCode);
    }
    Detected {
        ready,
        codex_login: codex,
    }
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

fn ask_decision(a: &mut InitAnswers, key_in_env: bool) -> Ask<()> {
    let idx = select(
        "Which decision model should answer yes/no and pick-one questions?",
        DECISION_CHOICES
            .iter()
            .map(|(l, _)| (*l).to_owned())
            .collect(),
    )?;
    let p = DECISION_CHOICES[idx].1;
    a.decision_provider = p;
    let Some((base, model)) = p.defaults() else {
        return Ok(());
    };
    a.decision_base_url = Some(text("Decision endpoint", Some(base), validate_url)?);
    a.decision_model = Some(text("Decision model", Some(model), plain)?);
    a.decision_api_key = if key_in_env {
        None
    } else {
        Some(secret("Decision API key")?)
    };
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

fn embedding_answers(entry: &CatalogEntry, reuse: Option<String>, a: &mut InitAnswers) -> Ask<()> {
    let key = match reuse {
        Some(k) => Some(k),
        None => ask_embedding_key(entry.base_url, entry.provisioner == Provisioner::None)?,
    };
    a.embedding_base_url = entry.base_url.to_owned();
    a.embedding_model = entry.model.to_owned();
    a.embedding_dimensions = Some(entry.dimensions);
    a.embedding_api_key = key;
    Ok(())
}

fn ask_embeddings(a: &mut InitAnswers) -> Ask<()> {
    let mut labels: Vec<String> = EMBEDDING_CATALOG
        .iter()
        .map(|e| format!("{}  ({})", e.label, e.note))
        .collect();
    labels.push("Something else  (any OpenAI-compatible endpoint)".to_owned());
    let idx = select("Which embedding model?", labels.clone())?;
    if idx == labels.len() - 1 {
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
        return Ok(());
    }
    let entry = &EMBEDDING_CATALOG[idx];
    match plan_provision(entry, &tool_exists) {
        ProvisionPlan::Manual { command, missing } => note(
            &format!(
                "{}\n\nmemory cannot run this: {missing} is not installed.",
                command.join(" ")
            ),
            &format!("Run this yourself to serve {}", entry.model),
        ),
        ProvisionPlan::Run { command, what } => {
            if confirm(&format!("Let memory {what} now?"), true)? {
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
    embedding_answers(entry, None, a)
}

fn collect(env: &Env, ready: &[CliBackend]) -> Ask<InitAnswers> {
    let d = defaults();
    let mut a = InitAnswers {
        data_dir: text(
            "Where should memories live?",
            Some(d.data_dir),
            validate_data_dir,
        )?,
        ..InitAnswers::default()
    };
    let (prov, base, key, fast, deep) = ask_provider(ready)?;
    a.llm_provider = prov;
    a.llm_base_url = base;
    a.llm_api_key = key;
    a.model_fast = fast;
    a.model_deep = deep;
    ask_decision(&mut a, has_decision_env_key(env))?;
    ask_embeddings(&mut a)?;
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
    a.janitor_applies = Some(
        select(
            "The janitor curates the corpus nightly. What should it do?",
            vec![
                "Apply on its own  (archives, merges and concludes unattended; all of it reversible)".to_owned(),
                "Propose only  (records what it would do; change it later with `memory janitor`)".to_owned(),
            ],
        )? == 0,
    );
    Ok(a)
}

struct Quick {
    answers: InitAnswers,
    login: Option<LoginStatus>,
    env_secrets: Vec<&'static str>,
}

async fn collect_quick(sys: &Sys) -> Ask<Quick> {
    let env: QuickSetupEnv = read_quick_setup_env(&sys.env);
    let sd = schema_defaults();
    let det = if env.has_llm_key {
        Detected {
            ready: Vec::new(),
            codex_login: None,
        }
    } else {
        detect_backends().await
    };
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
        janitor_applies: Some(false),
        llm_provider: prov,
        llm_base_url: base,
        llm_api_key: key,
        model_fast: fast,
        model_deep: deep,
        ..InitAnswers::default()
    };
    let decision = quick_setup_decision(&sys.env);
    a.decision_provider = decision.provider;
    a.decision_base_url = decision.base();
    a.decision_model = decision.model_name();
    if env.has_embedding_key {
        a.embedding_base_url = entry.base_url.to_owned();
        a.embedding_model = entry.model.to_owned();
        a.embedding_dimensions = Some(entry.dimensions);
    } else {
        embedding_answers(entry, reuse, &mut a)?;
    }
    let mut env_secrets = Vec::new();
    if env.has_llm_key {
        env_secrets.push("MEMORY_LLM_API_KEY");
    }
    if env.has_embedding_key {
        env_secrets.push("MEMORY_EMBEDDING_API_KEY");
    }
    Ok(Quick {
        answers: a,
        login: if is_codex { det.codex_login } else { None },
        env_secrets,
    })
}

async fn setup_embedded(home: &str) -> Ask<Result<(), String>> {
    let l = Layout::at(home);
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
    Ok(mode
        .map(|m| println!("managed PostgreSQL is ready (vectors {m}); `memory serve` starts it")))
}

// Existing memory files stay put until `migrate-store` moves them.
async fn choose_storage(data_dir: &str, quick: bool, home: &str) -> Ask<StorageChoice> {
    let existing = memory_files(Path::new(&expand_tilde(data_dir)));
    let mb = host_pin().ok().map(|p| p.size / 1_000_000);
    let mut pick = (quick && existing == 0).then_some(0);
    loop {
        let idx = match pick.take() {
            Some(i) => i,
            None => select_at(
                "Where should memory keep memories?",
                storage_labels(mb, existing),
                if existing > 0 { 3 } else { 0 },
            )?,
        };
        match idx {
            0 => match setup_embedded(home).await? {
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
            2 => return Ok(StorageChoice::Sqlite),
            _ => return Ok(StorageChoice::Filesystem),
        }
    }
}

async fn copy_existing_files(a: &InitAnswers, target: &str, sys: &Sys) -> Ask<()> {
    let dir = expand_tilde(&a.data_dir);
    let n = memory_files(Path::new(&dir));
    if n == 0 || a.storage == StorageChoice::Filesystem {
        return Ok(());
    }
    let to = a.storage.driver();
    if !confirm(
        &format!("Copy the {n} memories already in {dir} into {to} now? The files stay."),
        true,
    )? {
        note(
            &format!(
                "memory migrate-store --to {to}  (run it with storageDriver set back to filesystem)"
            ),
            "The files were left out of the new store",
        );
        return Ok(());
    }
    let cfg = match load_config_file(target, &sys.env, &sys.home, true) {
        Ok(mut c) => {
            c.storage_driver = memory_service::config::StorageDriver::Filesystem;
            c
        }
        Err(e) => {
            println!("could not reload {target}: {}", e.text());
            return Ok(());
        }
    };
    let mut argv = vec!["--to".to_owned(), to.to_owned(), "--no-switch".to_owned()];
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
    note("memory doctor\nmemory serve", "Then");
}

fn offer_service() -> Ask<bool> {
    confirm(
        "Keep memory running in the background, starting at login and after crashes?",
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
        "Also start memory at boot, before you log in? (loginctl enable-linger)",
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
        note(&installed.out.join("\n"), "memory service install");
    }
    if !installed.err.is_empty() {
        note(
            &installed.err.join("\n"),
            "memory service install: problems",
        );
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
        note(&daemon.out.join("\n"), "memory start");
    }
    if !daemon.err.is_empty() {
        note(&daemon.err.join("\n"), "memory start: problems");
    }
    daemon
}

fn offer_local_hooks(config_path: &str) -> Ask<()> {
    if !confirm("Wire up agents on this machine now?", true)? {
        note(
            &format!("memory install <harness> --config {config_path}"),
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
        .map(|h| format!("memory install {h} --config {config_path}"))
        .collect();
    note(&cmds.join("\n"), "Wire up the agents you chose");
    Ok(())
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
    let quick = if quick_setup {
        Some(collect_quick(sys).await?)
    } else {
        None
    };
    let mut answers = match &quick {
        Some(q) => q.answers.clone(),
        None => {
            let det = detect_backends().await;
            collect(&sys.env, &det.ready)?
        }
    };
    answers.storage = choose_storage(&answers.data_dir, quick_setup, &sys.home).await?;
    if let Some((body, title)) = terms_note(&answers.llm_provider) {
        note(body, title);
    }
    let cfg = build_config(&answers);
    if let Some(problem) = validate_built_config(&cfg, &sys.home) {
        eprintln!("the answers do not produce a loadable config: {problem}");
        return Ok(CommandResult {
            exit_code: 1,
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        });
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
                "{} stayed in the environment and the file does not carry them.\nExport them wherever memory runs, such as the service's environment file.",
                q.env_secrets.join(" and ")
            ),
            "Keys",
        );
    }
    if let Some((body, title)) = decision_key_note(&answers, &sys.env) {
        note(&body, &title);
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
            "memory is running."
        } else {
            "Server setup complete, but memory is not running yet."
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
    println!("memory setup");
    let kind = match select(
        "What are you setting up?",
        vec![
            "A memory server  (stores memories, runs extraction, serves agents)".to_owned(),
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
