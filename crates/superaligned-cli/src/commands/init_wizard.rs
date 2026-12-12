use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use rprompts::{LiveTerminal, cancel, outro, spinner};
use rprompts::{
    LogOptions, MessageOptions, OptionItem, PromptError, Style, TerminalIo, confirm, intro_to, log,
    multiselect, password, select, text,
};
use superaligned_engine::core::compat::{Env, env_value};
#[cfg(unix)]
use superaligned_engine::service::config::load_config_file;

use crate::commands::embeddings::EmbeddingsChoice;
use crate::commands::init::{self, WorkerProviderChoice};
#[cfg(unix)]
use crate::commands::{install, service};
use crate::harness::detect::HarnessStatus;
#[cfg(unix)]
use crate::harness::detect::{display_name, status_all};
#[cfg(unix)]
use crate::install_paths::default_url;
use crate::platform;
#[cfg(unix)]
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const OPENROUTER_DEFAULT_MODEL: &str = "openai/gpt-4.1-mini";
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const OPENAI_DEFAULT_MODEL: &str = "gpt-4.1-mini";
pub const OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const OLLAMA_DEFAULT_MODEL: &str = "qwen2.5:7b";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageChoice {
    Keep,
    LocalPg,
    Docker,
    ExistingUrl(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WizardPlan {
    pub storage: StorageChoice,
    pub install_service: bool,
    pub worker_provider: WorkerProviderChoice,
    pub embeddings: EmbeddingsChoice,
    pub harnesses: Vec<&'static str>,
}

pub fn is_interactive(env: &Env) -> bool {
    if !io::stdout().is_terminal() {
        return false;
    }
    if env
        .get("CI")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return false;
    }
    if env
        .get("SUPERALIGNED_NO_PROMPT")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    #[cfg(unix)]
    {
        if io::stdin().is_terminal() {
            std::fs::File::open("/dev/fd/0")
                .or_else(|_| std::fs::File::open("/dev/tty"))
                .is_ok()
        } else {
            std::fs::File::open("/dev/tty").is_ok()
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn validate_pg_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        url::Url::parse(trimmed)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with postgres:// or postgresql://".to_owned())
    }
}

fn validate_http_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        url::Url::parse(trimmed)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with http:// or https://".to_owned())
    }
}

fn validate_non_empty(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        Err("value cannot be empty".to_owned())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn detect_harnesses(sys: &Sys) -> Vec<HarnessStatus> {
    let path = platform::cli_search_path(&sys.home, &sys.env);
    let apps = platform::app_dirs(&sys.home);
    let mut list = status_all(&sys.home, &sys.env, &apps, &path);
    list.sort_by_key(|h| (!h.found, !h.registered));
    list
}

#[must_use]
pub fn detect_worker_cli_harnesses_in(home: &str, env: &Env) -> Vec<(&'static str, bool)> {
    let path = platform::cli_search_path(home, env);
    let mut entries: Vec<(&'static str, bool)> = init::WORKER_HARNESS_PROVIDERS
        .into_iter()
        .map(|(id, bin)| (id, platform::find_bin(bin, &path).is_some()))
        .collect();
    entries.sort_by_key(|(_, found)| !*found);
    entries
}

#[cfg(any(target_os = "linux", test))]
fn systemd_available(env: &Env) -> bool {
    if std::path::Path::new("/run/systemd/system").is_dir() {
        return true;
    }
    let path = env_value(env, "PATH").unwrap_or_default();
    platform::find_bin("systemctl", &path).is_some()
}

pub fn prompt_worker_provider<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    env: &Env,
    detected_cli_harnesses: &[(&'static str, bool)],
) -> Result<WorkerProviderChoice, PromptError> {
    let choice = select("How should background memory extraction run?")
        .option(
            OptionItem::new(0u8, "OpenRouter (recommended)")
                .hint("https://openrouter.ai/api/v1, works with any model"),
        )
        .option(OptionItem::new(1u8, "OpenAI API").hint("https://api.openai.com/v1"))
        .option(
            OptionItem::new(2u8, "Ollama (local)")
                .hint("http://127.0.0.1:11434/v1, no API key required"),
        )
        .option(
            OptionItem::new(3u8, "Custom OpenAI-compatible endpoint")
                .hint("any base URL implementing /chat/completions"),
        )
        .option(
            OptionItem::new(
                4u8,
                "Local agent CLI (claude-code, codex, opencode, agy, pi, ...)",
            )
            .hint("runs a locally installed CLI agent"),
        )
        .option(
            OptionItem::new(5u8, "Raw passthrough")
                .hint("stores raw text only, no entity/graph extraction"),
        )
        .interact_with(io)?;

    match choice {
        0 => {
            let model = text("OpenRouter model")
                .placeholder(OPENROUTER_DEFAULT_MODEL)
                .default_value(OPENROUTER_DEFAULT_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            let env_key = env_value(env, "OPENROUTER_API_KEY")
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let msg = if env_key.is_some() {
                "OpenRouter API key (press Enter to use OPENROUTER_API_KEY from env)"
            } else {
                "OpenRouter API key (or press Enter to configure later)"
            };
            let entered = password(msg).interact_with(io)?;
            let api_key = non_empty_owned(&entered).or(env_key);
            Ok(WorkerProviderChoice::OpenAi {
                base_url: OPENROUTER_BASE_URL.to_owned(),
                model: model.trim().to_owned(),
                api_key,
            })
        }
        1 => {
            let model = text("OpenAI model")
                .placeholder(OPENAI_DEFAULT_MODEL)
                .default_value(OPENAI_DEFAULT_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            let env_key = env_value(env, "OPENAI_API_KEY")
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let msg = if env_key.is_some() {
                "OpenAI API key (press Enter to use OPENAI_API_KEY from env)"
            } else {
                "OpenAI API key (or press Enter to configure later)"
            };
            let entered = password(msg).interact_with(io)?;
            let api_key = non_empty_owned(&entered).or(env_key);
            Ok(WorkerProviderChoice::OpenAi {
                base_url: OPENAI_BASE_URL.to_owned(),
                model: model.trim().to_owned(),
                api_key,
            })
        }
        2 => {
            let model = text("Ollama model")
                .placeholder(OLLAMA_DEFAULT_MODEL)
                .default_value(OLLAMA_DEFAULT_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: OLLAMA_BASE_URL.to_owned(),
                model: model.trim().to_owned(),
                api_key: None,
            })
        }
        3 => {
            let base_url = text("OpenAI-compatible base URL")
                .placeholder("https://api.example.com/v1")
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Model name")
                .placeholder("gpt-4.1-mini")
                .validate(validate_non_empty)
                .interact_with(io)?;
            let entered = password("API key (optional, press Enter to skip)").interact_with(io)?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                api_key: non_empty_owned(&entered),
            })
        }
        4 => {
            let mut prompt = select("Which local agent CLI should run extraction?");
            let entries: Vec<(&str, bool)> = if detected_cli_harnesses.is_empty() {
                init::WORKER_HARNESS_PROVIDERS
                    .into_iter()
                    .map(|(id, _)| (id, false))
                    .collect()
            } else {
                detected_cli_harnesses.to_vec()
            };
            for (id, found) in entries {
                let hint = if found { "detected" } else { "not detected" };
                prompt = prompt.option(OptionItem::new(id, id).hint(hint));
            }
            let picked = prompt.interact_with(io)?;
            Ok(WorkerProviderChoice::Harness(picked.to_owned()))
        }
        _ => Ok(WorkerProviderChoice::Passthrough),
    }
}

fn non_empty_owned(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn prompt_plan<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    target: &str,
    config_exists: bool,
    harnesses: &[HarnessStatus],
    env: &Env,
    detected_cli_harnesses: &[(&'static str, bool)],
) -> Result<WizardPlan, PromptError> {
    let badge = rprompts::ansi::paint(&[Style::BgCyan, Style::Black], " Superaligned ", io.color());
    intro_to(io, badge, MessageOptions::new())?;

    let reconfigure = if config_exists {
        log::warn_to(
            io,
            format!("Found existing config at {target}"),
            &LogOptions::new(),
        )?;
        select("How should setup handle the existing config?")
            .option(
                OptionItem::new(false, "Keep existing config")
                    .hint("skip storage setup, configure service & agents"),
            )
            .option(OptionItem::new(true, "Reconfigure storage").hint("overwrite config file"))
            .interact_with(io)?
    } else {
        true
    };

    let storage = if !reconfigure {
        StorageChoice::Keep
    } else {
        let choice = select("Where should memories live?")
            .option(
                OptionItem::new(0u8, "Local PostgreSQL 18")
                    .hint("Docker-free, managed in ~/.superaligned (recommended)"),
            )
            .option(
                OptionItem::new(1u8, "Docker container")
                    .hint("postgres:18-alpine on 127.0.0.1:54329"),
            )
            .option(
                OptionItem::new(2u8, "Existing PostgreSQL URL")
                    .hint("connect to a PostgreSQL 18 server you already run"),
            )
            .interact_with(io)?;
        match choice {
            0 => StorageChoice::LocalPg,
            1 => StorageChoice::Docker,
            _ => {
                let url = text("PostgreSQL connection URL")
                    .placeholder("postgres://127.0.0.1:5432/superaligned")
                    .validate(validate_pg_url)
                    .interact_with(io)?;
                StorageChoice::ExistingUrl(url.trim().to_owned())
            }
        }
    };

    let install_service = if cfg!(target_os = "windows") {
        false
    } else if cfg!(target_os = "macos") {
        confirm("Run Superaligned automatically in the background? (launchd)")
            .initial_value(true)
            .interact_with(io)?
    } else {
        #[cfg(target_os = "linux")]
        let default_yes = systemd_available(env);
        #[cfg(not(target_os = "linux"))]
        let default_yes = false;
        confirm("Run Superaligned automatically in the background? (systemd)")
            .initial_value(default_yes)
            .interact_with(io)?
    };

    let worker_provider = prompt_worker_provider(io, env, detected_cli_harnesses)?;
    let embeddings = prompt_embeddings(io, env)?;

    let mut initial_harnesses = Vec::new();
    let mut agent_options = Vec::with_capacity(harnesses.len());
    for h in harnesses {
        let hint = match (h.found, h.registered) {
            (true, true) => "detected, connected",
            (true, false) => "detected",
            (false, true) => "connected",
            (false, false) => "not detected",
        };
        if h.found || h.registered {
            initial_harnesses.push(h.id);
        }
        agent_options.push(OptionItem::new(h.id, h.name).hint(hint));
    }
    let chosen_harnesses = multiselect("Which agents should connect to Superaligned?")
        .options(agent_options)
        .initial_values(initial_harnesses)
        .required(false)
        .interact_with(io)?;

    Ok(WizardPlan {
        storage,
        install_service,
        worker_provider,
        embeddings,
        harnesses: chosen_harnesses,
    })
}

pub fn prompt_embeddings<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    env: &Env,
) -> Result<EmbeddingsChoice, PromptError> {
    let choice = select("Enable optional semantic embeddings? (hybrid recall)")
        .option(
            OptionItem::new(0u8, "Off (recommended default)")
                .hint("BM25 lexical retrieval only, zero extra dependencies"),
        )
        .option(
            OptionItem::new(1u8, "Ollama (local or sidecar)")
                .hint("qwen3-embedding:0.6b via http://127.0.0.1:11434/v1"),
        )
        .option(
            OptionItem::new(2u8, "OpenAI-compatible URL")
                .hint("OpenAI, Voyage, LiteLLM, vLLM, or any /v1/embeddings endpoint"),
        )
        .interact_with(io)?;
    match choice {
        0 => Ok(EmbeddingsChoice::Off),
        1 => {
            let base_url = text("Ollama OpenAI-compatible base URL")
                .default_value(superaligned_engine::service::config::DEFAULT_OLLAMA_BASE_URL)
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Ollama embedding model")
                .default_value(superaligned_engine::service::config::DEFAULT_OLLAMA_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            Ok(EmbeddingsChoice::Ollama {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                dimensions: None,
            })
        }
        _ => {
            let base_url = text("Embeddings API base URL")
                .placeholder("https://api.openai.com/v1")
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Embeddings model name")
                .default_value("text-embedding-3-small")
                .validate(validate_non_empty)
                .interact_with(io)?;
            let env_key = env_value(
                env,
                superaligned_engine::service::config::EMBEDDINGS_API_KEY_ENV,
            )
            .and_then(|v| non_empty_owned(&v));
            let api_key = if let Some(found) = env_key {
                Some(found)
            } else {
                let entered =
                    password("Embeddings API key (optional; Enter to skip)").interact_with(io)?;
                non_empty_owned(&entered)
            };
            Ok(EmbeddingsChoice::OpenAi {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                dimensions: None,
                api_key,
            })
        }
    }
}

#[cfg(unix)]
fn silent_exit(code: u32) -> CommandResult {
    CommandResult {
        exit_code: code,
        out: Vec::new(),
        err: Vec::new(),
    }
}

#[cfg(unix)]
pub async fn run_interactive(target: &str, sys: &Sys) -> CommandResult {
    let harnesses = detect_harnesses(sys);
    let cli_harnesses = detect_worker_cli_harnesses_in(&sys.home, &sys.env);
    let config_exists = Path::new(target).exists();

    let plan = {
        let mut term = match LiveTerminal::enter() {
            Ok(t) => t,
            Err(PromptError::Io(e)) => return CommandResult::fail(vec![e.to_string()]),
            Err(PromptError::Cancelled) => {
                return CommandResult::fail(vec!["cancelled".to_owned()]);
            }
        };
        match prompt_plan(
            &mut term,
            target,
            config_exists,
            &harnesses,
            &sys.env,
            &cli_harnesses,
        ) {
            Ok(p) => p,
            Err(PromptError::Cancelled) => {
                drop(term);
                let _ = cancel("Setup cancelled.");
                return silent_exit(130);
            }
            Err(PromptError::Io(e)) => {
                drop(term);
                let _ = log::error(e.to_string());
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
        }
    };

    let target_path = Path::new(target);
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        let _ = log::error(format!("Could not create {}: {e}", parent.display()));
        let _ = cancel("Setup failed.");
        return silent_exit(1);
    }

    match &plan.storage {
        StorageChoice::Keep => {
            let _ = log::step(format!("Keeping existing config at {target}"));
        }
        StorageChoice::LocalPg => {
            let mut s = spinner();
            s.start("Provisioning local PostgreSQL 18");
            let mut logs = Vec::new();
            let res = init::plain_pg_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!("PostgreSQL 18 ready, wrote {target} (mode 600)"));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel(
                        "Setup failed. Re-run `superaligned init` to choose Docker or an existing URL.",
                    );
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::Docker => {
            let mut s = spinner();
            s.start("Starting Docker PostgreSQL 18 container");
            let mut logs = Vec::new();
            let res = init::docker_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!(
                        "Docker PostgreSQL 18 ready, wrote {target} (mode 600)"
                    ));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel("Setup failed.");
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::ExistingUrl(dsn) => {
            let body = init::render_config(dsn);
            if let Err(e) = write_private(target, &body) {
                let _ = log::error(format!("Could not write {target}: {e}"));
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
            let _ = log::step(format!("Saved PostgreSQL URL, wrote {target} (mode 600)"));
        }
    }

    if plan.embeddings != EmbeddingsChoice::Off {
        if let Err(e) = crate::commands::embeddings::write_embeddings_to_config_file(
            Path::new(target),
            &plan.embeddings,
            None,
            None,
        ) {
            let _ = log::warn(format!("Could not save embeddings config: {e}"));
        } else {
            let _ = log::step(
                "Configured optional semantic embeddings (background backfill starts with server)",
            );
        }
    }

    let cfg = match load_config_file(target, &sys.env, true) {
        Ok(c) => c,
        Err(e) => {
            let _ = log::error(format!("Could not load {target}: {}", e.text()));
            let _ = cancel("Setup failed.");
            return silent_exit(1);
        }
    };
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    match init::write_worker_config_preserving(
        &sys.home,
        listen_port,
        Some(&plan.worker_provider),
        None,
        None,
        None,
    ) {
        Ok(wp) => {
            let _ = log::step(format!("Wrote {wp} (mode 600)"));
            if plan.worker_provider == WorkerProviderChoice::Passthrough {
                let _ = log::warn(init::PASSTHROUGH_WARNING);
            }
        }
        Err(e) => {
            let _ = log::error(e);
            let _ = cancel("Setup failed.");
            return silent_exit(1);
        }
    }
    let base_url = default_url(&cfg);

    let mut service_running = false;
    if plan.install_service {
        let mut s = spinner();
        s.start("Starting Superaligned background service");
        let install_arg = vec!["install".to_owned()];
        let svc = service::run_service(&cfg, &install_arg, target, sys).await;
        if svc.exit_code == 0 {
            service_running = true;
            s.stop(format!("Background service listening on {base_url}"));
        } else {
            let msg = if svc.err.is_empty() {
                svc.out.join("; ")
            } else {
                svc.err.join("; ")
            };
            s.clear();
            let _ = log::warn(format!("Background service not started: {msg}"));
        }
    }

    if !plan.harnesses.is_empty() {
        let mut connected = Vec::new();
        for &id in &plan.harnesses {
            let args = vec![id.to_owned(), "--url".to_owned(), base_url.clone()];
            let r = install::run_install(Some(&cfg), &args, sys);
            let label = display_name(id).unwrap_or(id);
            if r.exit_code == 0 {
                connected.push(label);
            } else {
                let _ = log::warn(format!("Could not connect {label}: {}", r.err.join("; ")));
            }
        }
        if !connected.is_empty() {
            let _ = log::step(format!(
                "Connected {} (MCP, hooks, and memory rules)",
                connected.join(", ")
            ));
        }
    }

    if service_running {
        let _ = outro("Setup complete. Try: superaligned recall \"what are we working on?\"");
    } else {
        let _ = outro("Setup complete. Start the server with: superaligned serve");
    }
    CommandResult::ok(Vec::new())
}

#[cfg(not(unix))]
pub async fn run_interactive(_target: &str, _sys: &Sys) -> CommandResult {
    CommandResult::fail(vec![
        "interactive setup requires a Unix TTY; pass --yes, --docker, or --database-url".to_owned(),
    ])
}

#[cfg(test)]
mod tests {
    use rprompts::TestIo;

    use super::*;

    fn sample_harnesses() -> Vec<HarnessStatus> {
        vec![
            HarnessStatus {
                id: "claude-code",
                name: "Claude Code",
                found: true,
                registered: false,
            },
            HarnessStatus {
                id: "codex",
                name: "Codex",
                found: false,
                registered: false,
            },
        ]
    }

    fn sample_cli_harnesses() -> Vec<(&'static str, bool)> {
        vec![("claude-code", true), ("codex", false), ("opencode", false)]
    }

    #[test]
    fn fresh_wizard_defaults_to_local_pg_service_openrouter_and_detected_agents() {
        let mut env = Env::new();
        env.insert("OPENROUTER_API_KEY".to_owned(), "sk-or-env".to_owned());
        let keys: &[u8] = if cfg!(target_os = "windows") {
            b"\r\r\r\r\r\r"
        } else {
            b"\r\r\r\r\r\r\r"
        };
        let expected_service = if cfg!(target_os = "macos") {
            true
        } else if cfg!(target_os = "linux") {
            systemd_available(&env)
        } else {
            false
        };
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &env,
            &sample_cli_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::LocalPg,
                install_service: expected_service,
                worker_provider: WorkerProviderChoice::OpenAi {
                    base_url: OPENROUTER_BASE_URL.to_owned(),
                    model: OPENROUTER_DEFAULT_MODEL.to_owned(),
                    api_key: Some("sk-or-env".to_owned()),
                },
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code"],
            })
        );
        let rendered = io.plain_output();
        assert!(rendered.contains("Superaligned"), "{rendered}");
        assert!(rendered.contains("Local PostgreSQL 18"), "{rendered}");
        assert!(
            rendered.contains("How should background memory extraction run?"),
            "{rendered}"
        );
        assert!(rendered.contains("OpenRouter (recommended)"), "{rendered}");
        assert!(rendered.contains("Claude Code"), "{rendered}");
    }

    #[test]
    fn existing_config_can_be_kept_with_ollama_and_custom_agents_picked() {
        let keys: &[u8] = if cfg!(target_os = "windows") {
            b"\r\x1b[B\x1b[B\r\r\r\x1b[B \r"
        } else {
            b"\rn\r\x1b[B\x1b[B\r\r\r\x1b[B \r"
        };
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            true,
            &sample_harnesses(),
            &Env::new(),
            &sample_cli_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::Keep,
                install_service: false,
                worker_provider: WorkerProviderChoice::OpenAi {
                    base_url: OLLAMA_BASE_URL.to_owned(),
                    model: OLLAMA_DEFAULT_MODEL.to_owned(),
                    api_key: None,
                },
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code", "codex"],
            })
        );
    }

    #[test]
    fn existing_postgres_url_prompt_validates_scheme_and_picks_local_cli() {
        let keys: &[u8] = if cfg!(target_os = "windows") {
            b"\x1b[B\x1b[B\rbad\r\x7f\x7f\x7fpostgres://u@127.0.0.1:5432/superaligned\r\x1b[B\x1b[B\x1b[B\x1b[B\r\x1b[B\r\ra\r"
        } else {
            b"\x1b[B\x1b[B\rbad\r\x7f\x7f\x7fpostgres://u@127.0.0.1:5432/superaligned\ry\r\x1b[B\x1b[B\x1b[B\x1b[B\r\x1b[B\r\ra\r"
        };
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &sample_cli_harnesses(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::ExistingUrl(
                    "postgres://u@127.0.0.1:5432/superaligned".to_owned()
                ),
                install_service: !cfg!(target_os = "windows"),
                worker_provider: WorkerProviderChoice::Harness("codex".to_owned()),
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code", "codex"],
            })
        );
        assert!(
            io.plain_output()
                .contains("must start with postgres:// or postgresql://")
        );
    }

    #[test]
    fn prompt_worker_provider_supports_custom_endpoint_and_passthrough() {
        let mut io_custom = TestIo::new(
            b"\x1b[B\x1b[B\x1b[B\rhttps://llm.local/v1\rmy-model\rsk-custom\r".to_vec(),
        );
        let custom = prompt_worker_provider(&mut io_custom, &Env::new(), &sample_cli_harnesses())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            custom,
            WorkerProviderChoice::OpenAi {
                base_url: "https://llm.local/v1".to_owned(),
                model: "my-model".to_owned(),
                api_key: Some("sk-custom".to_owned()),
            }
        );

        let mut io_pass = TestIo::new(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\r".to_vec());
        let pass = prompt_worker_provider(&mut io_pass, &Env::new(), &sample_cli_harnesses())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pass, WorkerProviderChoice::Passthrough);
        assert!(
            io_pass
                .plain_output()
                .contains("stores raw text only, no entity/graph extraction")
        );
    }

    #[test]
    fn ctrl_c_cancels_wizard_cleanly() {
        let mut io = TestIo::new(b"\x03".to_vec());
        let res = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &sample_cli_harnesses(),
        );
        assert!(rprompts::is_cancel(&res));
    }

    #[cfg(unix)]
    #[test]
    fn worker_cli_detection_searches_user_bin_dirs() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = std::env::temp_dir().join(format!("sa-wiz-bins-{}", uuid::Uuid::new_v4()));
        let opencode_dir = root.join(".opencode").join("bin");
        let local_dir = root.join(".local").join("bin");
        std::fs::create_dir_all(&opencode_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&local_dir).unwrap_or_else(|e| panic!("{e}"));
        for bin in [opencode_dir.join("opencode"), local_dir.join("claude")] {
            std::fs::write(&bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let entries = detect_worker_cli_harnesses_in(&root.to_string_lossy(), &Env::new());
        assert!(entries.contains(&("opencode", true)), "{entries:?}");
        assert!(entries.contains(&("claude-code", true)), "{entries:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
