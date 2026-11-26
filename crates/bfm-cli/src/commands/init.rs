use std::path::Path;

use bfm_core::compat::Env;
use bfm_core::toml_json;
use bfm_service::config::{
    Config, expand_tilde, home_config_path, load_config_file, secret_env_value,
};
use bfm_worker::llm::harness::SPECS;
use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Password, Select, Text};
use serde_json::Value;

use super::doctor::storage::vector_mode;
use super::init_agent::{harness_menu, harness_of, run_agent_init};
use super::init_plan::{
    DATA_DIR, Embedding, InitAnswers, StorageChoice, build_config, restart_hint, schema_defaults,
    storage_labels, validate_built_config, validate_dimensions, validate_postgres_url,
    validate_url,
};
use super::postgres::{host_pin, run_install};
use crate::args::{has, index_of};
use crate::harness::aclp_cli::on_path;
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
    Ok(cancelled(t.prompt())?.trim().to_owned())
}

fn confirm(msg: &str, initial: bool) -> Ask<bool> {
    cancelled(Confirm::new(msg).with_default(initial).prompt())
}

fn select(msg: &str, labels: Vec<String>) -> Ask<usize> {
    let pick = cancelled(Select::new(msg, labels.clone()).prompt())?;
    Ok(labels.iter().position(|l| *l == pick).unwrap_or(0))
}

fn note(body: &str, title: &str) {
    println!("{title}");
    for l in body.lines() {
        println!("  {l}");
    }
}

fn required(v: &str) -> Option<String> {
    v.trim().is_empty().then(|| "name a model".to_owned())
}

fn ask_key(what: &str, key: &str, saved: Option<&str>, env: &Env) -> Ask<Option<String>> {
    if secret_env_value(env, key).is_some() {
        println!("{what}: taken from the environment, not written to the file");
        return Ok(None);
    }
    if let Some(k) = saved
        && confirm(&format!("Keep the saved {what}?"), true)?
    {
        return Ok(Some(k.to_owned()));
    }
    let k = cancelled(
        Password::new(&format!("{what} (blank for none)"))
            .without_confirmation()
            .prompt(),
    )?;
    Ok(Some(k.trim().to_owned()).filter(|k| !k.is_empty()))
}

fn ask_embedding(a: &InitAnswers, prev: Option<&Config>, env: &Env) -> Ask<Embedding> {
    let d = schema_defaults();
    let mut labels = vec![
        format!("Same endpoint  ({})", a.llm_base_url),
        "Another OpenAI-compatible endpoint".to_owned(),
        "None  (keyword search only)".to_owned(),
    ];
    let skipped = usize::from(a.harness.is_some());
    labels.drain(..skipped);
    let pick = select("Embeddings", labels)? + skipped;
    if pick == 2 {
        return Ok(Embedding::None);
    }
    let (base_url, api_key) = if pick == 0 {
        (a.llm_base_url.clone(), a.llm_api_key.clone())
    } else {
        let base = text(
            "Embedding endpoint",
            Some(&d.embedding_base_url),
            validate_url,
        )?;
        let saved = prev
            .filter(|p| p.embedding_base_url == base)
            .and_then(|p| p.embedding_api_key.as_deref());
        let key = ask_key("embedding API key", "embedding_api_key", saved, env)?;
        (base, key)
    };
    let model = text("Embedding model", Some(&d.embedding_model), required)?;
    let dims = text(
        "Dimensions (blank to use what the model returns)",
        None,
        validate_dimensions,
    )?;
    Ok(Embedding::Endpoint {
        base_url,
        api_key,
        model,
        dimensions: dims.parse().ok(),
    })
}

fn ask_harness(env: &Env) -> Ask<Option<InitAnswers>> {
    let found: Vec<(&str, String)> = SPECS
        .iter()
        .filter_map(|s| Some((s.provider, on_path(s.bin, env)?)))
        .collect();
    if found.is_empty() {
        return Ok(None);
    }
    let mut labels: Vec<String> = found
        .iter()
        .map(|(p, bin)| format!("{p}  (the CLI you are signed in to, {bin})"))
        .collect();
    labels.push("An OpenAI-compatible endpoint with an API key".to_owned());
    let Some((provider, _)) = found.get(select("Where does inference come from?", labels)?) else {
        return Ok(None);
    };
    let model = text("Model (blank for the CLI's default)", None, |_| None)?;
    Ok(Some(InitAnswers {
        harness: Some((*provider).to_owned()),
        model_fast: model.clone(),
        model_deep: model,
        ..InitAnswers::default()
    }))
}

fn ask(prev: Option<&Config>, env: &Env) -> Ask<InitAnswers> {
    if let Some(mut a) = ask_harness(env)? {
        a.embedding = ask_embedding(&a, prev, env)?;
        return Ok(a);
    }
    let d = schema_defaults();
    let base = text(
        "Model endpoint (OpenAI-compatible base URL)",
        Some(prev.map_or(d.llm_base_url.as_str(), |p| p.llm_base_url.as_str())),
        validate_url,
    )?;
    let saved = prev
        .filter(|p| p.llm_base_url == base)
        .and_then(|p| p.llm_api_key.as_deref());
    let key = ask_key("model API key", "llm_api_key", saved, env)?;
    let fast = text(
        "Fast model, used for extraction",
        Some(
            prev.map(|p| p.model_fast.as_str())
                .filter(|m| !m.is_empty())
                .unwrap_or(d.model_fast.as_str()),
        ),
        required,
    )?;
    let deep = text(
        "Deep model",
        Some(
            prev.map(|p| p.model_deep.as_str())
                .filter(|m| !m.is_empty())
                .unwrap_or(fast.as_str()),
        ),
        required,
    )?;
    let mut a = InitAnswers {
        llm_base_url: base,
        llm_api_key: key,
        model_fast: fast,
        model_deep: deep,
        ..InitAnswers::default()
    };
    a.embedding = ask_embedding(&a, prev, env)?;
    Ok(a)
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

async fn choose_storage(home: &str) -> Ask<StorageChoice> {
    let mb = host_pin().ok().map(|p| p.size / 1_000_000);
    loop {
        if select("Where should BFM keep memories?", storage_labels(mb))? == 0 {
            match setup_embedded(home, &expand_tilde(DATA_DIR)).await? {
                Ok(()) => return Ok(StorageChoice::Embedded),
                Err(e) => println!("managed PostgreSQL is not available: {e}"),
            }
            continue;
        }
        let url = text("PostgreSQL URL", None, validate_postgres_url)?;
        match vector_mode(&url).await {
            Ok(m) => {
                println!("connected; vectors {m}");
                return Ok(StorageChoice::Postgres(url));
            }
            Err(e) => println!("could not use that database: {e}"),
        }
    }
}

fn write_config(target: &str, cfg: &Value, home: &str) -> Result<(), String> {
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

fn restart_note(sys: &Sys) {
    let svc = if cfg!(target_os = "macos") {
        super::service::installed(&sys.home)
    } else {
        Path::new(&super::systemd::unit_path(&sys.home)).exists()
    };
    let running = locked(&serve_lock_path(&sys.home));
    if let Some(cmd) = restart_hint(running, svc) {
        note(
            cmd,
            "Restart BFM so it reads the saved config; setup does not restart it",
        );
    }
}

async fn run_server_init(target: &str, force: bool, sys: &Sys) -> Ask<CommandResult> {
    let exists = Path::new(target).exists();
    if exists
        && !force
        && select(
            &format!("{target} already exists. What now?"),
            vec!["Leave it".to_owned(), "Start over".to_owned()],
        )? == 0
    {
        println!("Left the existing config alone.");
        return Ok(CommandResult::ok(Vec::new()));
    }
    let prev = load_config_file(target, &sys.env, &sys.home, true).ok();
    let mut a = ask(prev.as_ref(), &sys.env)?;
    a.storage = choose_storage(&sys.home).await?;
    let cfg = build_config(&a);
    if !confirm(&format!("Write {target}?"), true)? {
        println!("Nothing was written.");
        return Ok(CommandResult::ok(Vec::new()));
    }
    let dir = expand_tilde(DATA_DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Ok(CommandResult::fail(vec![format!(
            "could not create {dir}: {e}"
        )]));
    }
    if let Err(e) = write_config(target, &cfg, &sys.home) {
        return Ok(CommandResult::fail(vec![format!(
            "could not write {target}: {e}"
        )]));
    }
    println!("wrote {target} (mode 600)");
    if exists {
        note(
            "bfm embeddings rebuild",
            "If the embedding model changed, re-embed the stored memories",
        );
    }
    restart_note(sys);
    offer_local_hooks(target)?;
    if offer_service()? {
        offer_linger(sys)?;
        return Ok(start_service(target, sys).await);
    }
    manual_next_steps();
    Ok(CommandResult::ok(Vec::new()))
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

    fn answers() -> InitAnswers {
        InitAnswers {
            llm_base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model_fast: "m1".to_owned(),
            model_deep: "m1".to_owned(),
            ..InitAnswers::default()
        }
    }

    fn temp_home() -> String {
        let d = std::env::temp_dir().join(format!("bfm-init-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&d).is_ok());
        d.to_string_lossy().into_owned()
    }

    #[test]
    fn a_written_config_is_toml_that_loads() {
        let home = temp_home();
        let target = format!("{home}/bfm.toml");
        assert!(write_config(&target, &build_config(&answers()), &home).is_ok());
        let c = load_config_file(&target, &Env::new(), &home, true)
            .unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(c.model_fast, "m1");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_config_that_does_not_validate_writes_nothing() {
        let home = temp_home();
        let target = format!("{home}/bfm.toml");
        assert!(write_config(&target, &build_config(&answers()), &home).is_ok());
        let before = std::fs::read_to_string(&target).unwrap_or_default();
        let mut a = answers();
        a.model_fast = "--bad".to_owned();
        assert!(write_config(&target, &build_config(&a), &home).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap_or_default(), before);
        assert_eq!(std::fs::read_dir(&home).map_or(0, Iterator::count), 1);
        let _ = std::fs::remove_dir_all(&home);
    }
}
