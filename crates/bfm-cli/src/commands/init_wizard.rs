use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use bfm_engine::core::compat::env_value;
use bfm_engine::service::config::load_config_file;

use crate::commands::{init, install, service};
use crate::harness::detect::{HarnessStatus, display_name, path_with, status_all};
use crate::install_paths::default_url;
use crate::platform;
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;
use crate::tui::{Choice, PromptError, Tui};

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
    pub harnesses: Vec<&'static str>,
}

fn validate_pg_url(raw: &str) -> Result<(), String> {
    if raw.starts_with("postgres://") || raw.starts_with("postgresql://") {
        url::Url::parse(raw)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with postgres:// or postgresql://".to_owned())
    }
}

fn app_dirs(home: &str) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications"),
            Path::new(home).join("Applications"),
        ]
    } else {
        Vec::new()
    }
}

fn detect_harnesses(sys: &Sys) -> Vec<HarnessStatus> {
    let cur = env_value(&sys.env, "PATH").unwrap_or_default();
    let path = path_with(&cur, platform::EXTRA_BIN_DIRS);
    let apps = app_dirs(&sys.home);
    let mut list = status_all(&sys.home, &sys.env, &apps, &path, false);
    list.sort_by_key(|h| (!h.found, !h.registered));
    list
}

pub fn prompt_plan<R: Read, W: Write>(
    tui: &mut Tui<R, W>,
    target: &str,
    config_exists: bool,
    harnesses: &[HarnessStatus],
) -> Result<WizardPlan, PromptError> {
    tui.intro("Superaligned");

    let reconfigure = if config_exists {
        tui.warn(&format!("Found existing config at {target}"));
        let choices = vec![
            Choice::new(false, "Keep existing config")
                .with_hint("skip storage setup, configure service & agents"),
            Choice::new(true, "Reconfigure storage").with_hint("overwrite config file"),
        ];
        tui.select("How should setup handle the existing config?", &choices)?
    } else {
        true
    };

    let storage = if !reconfigure {
        StorageChoice::Keep
    } else {
        let storage_choices = vec![
            Choice::new(0u8, "Local PostgreSQL 18")
                .with_hint("Docker-free, managed in ~/.superaligned (recommended)"),
            Choice::new(1u8, "Docker container").with_hint("postgres:18-alpine on 127.0.0.1:54329"),
            Choice::new(2u8, "Existing PostgreSQL URL")
                .with_hint("connect to a PostgreSQL 18 server you already run"),
        ];
        match tui.select("Where should memories live?", &storage_choices)? {
            0 => StorageChoice::LocalPg,
            1 => StorageChoice::Docker,
            _ => {
                let url = tui.text(
                    "PostgreSQL connection URL",
                    "postgres://user:pass@127.0.0.1:5432/bfm",
                    validate_pg_url,
                )?;
                StorageChoice::ExistingUrl(url)
            }
        }
    };

    let svc_title = if cfg!(target_os = "macos") {
        "Run Superaligned automatically in the background? (launchd)"
    } else {
        "Run Superaligned automatically in the background? (systemd)"
    };
    let install_service = tui.confirm(svc_title, true)?;

    let agent_choices: Vec<Choice<&'static str>> = harnesses
        .iter()
        .map(|h| {
            let hint = match (h.found, h.registered) {
                (true, true) => "detected · connected",
                (true, false) => "detected",
                (false, true) => "connected",
                (false, false) => "not detected",
            };
            Choice::new(h.id, h.name)
                .with_hint(hint)
                .with_selected(h.found || h.registered)
        })
        .collect();
    let chosen_harnesses = tui.multiselect(
        "Which agents should connect to Superaligned?",
        &agent_choices,
    )?;

    Ok(WizardPlan {
        storage,
        install_service,
        harnesses: chosen_harnesses,
    })
}

#[cfg(unix)]
pub async fn run_interactive(target: &str, sys: &Sys) -> CommandResult {
    let color = crate::tui::use_color(&sys.env);
    let harnesses = detect_harnesses(sys);
    let config_exists = Path::new(target).exists();

    let plan = {
        let mut raw = match crate::tui::RawTerminal::enter() {
            Ok(r) => r,
            Err(PromptError::Io(e)) => return CommandResult::fail(vec![e]),
            Err(PromptError::Cancelled) => {
                return CommandResult::fail(vec!["cancelled".to_owned()]);
            }
        };
        let mut out = io::stdout();
        let mut tui = Tui::live(raw.reader(), &mut out, color);
        match prompt_plan(&mut tui, target, config_exists, &harnesses) {
            Ok(p) => p,
            Err(PromptError::Cancelled) => {
                tui.cancel_outro("Setup cancelled.");
                return CommandResult {
                    exit_code: 130,
                    out: Vec::new(),
                    err: Vec::new(),
                    linger: false,
                };
            }
            Err(PromptError::Io(e)) => {
                tui.error(&e);
                tui.cancel_outro("Setup failed.");
                return CommandResult {
                    exit_code: 1,
                    out: Vec::new(),
                    err: Vec::new(),
                    linger: false,
                };
            }
        }
    };

    let mut out = io::stdout();
    let mut tui = Tui::new(io::empty(), &mut out, color);

    let target_path = Path::new(target);
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tui.error(&format!("Could not create {}: {e}", parent.display()));
        tui.cancel_outro("Setup failed.");
        return CommandResult {
            exit_code: 1,
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        };
    }

    match &plan.storage {
        StorageChoice::Keep => {
            tui.step(&format!("Keeping existing config at {target}"));
        }
        StorageChoice::LocalPg => {
            let mut logs = Vec::new();
            let res = crate::tui::spin(
                "Provisioning local PostgreSQL 18...",
                color,
                init::plain_pg_local_db(&sys.home, &mut logs),
            )
            .await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        tui.error(&format!("Could not write {target}: {e}"));
                        tui.cancel_outro("Setup failed.");
                        return CommandResult {
                            exit_code: 1,
                            out: Vec::new(),
                            err: Vec::new(),
                            linger: false,
                        };
                    }
                    tui.step(&format!("PostgreSQL 18 ready · wrote {target} (mode 600)"));
                }
                Err(e) => {
                    tui.error(&e);
                    tui.cancel_outro(
                        "Setup failed. Re-run `superaligned init` to choose Docker or an existing URL.",
                    );
                    return CommandResult {
                        exit_code: 1,
                        out: Vec::new(),
                        err: Vec::new(),
                        linger: false,
                    };
                }
            }
        }
        StorageChoice::Docker => {
            let mut logs = Vec::new();
            let res = crate::tui::spin(
                "Starting Docker PostgreSQL 18 container...",
                color,
                init::docker_local_db(&sys.home, &mut logs),
            )
            .await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        tui.error(&format!("Could not write {target}: {e}"));
                        tui.cancel_outro("Setup failed.");
                        return CommandResult {
                            exit_code: 1,
                            out: Vec::new(),
                            err: Vec::new(),
                            linger: false,
                        };
                    }
                    tui.step(&format!(
                        "Docker PostgreSQL 18 ready · wrote {target} (mode 600)"
                    ));
                }
                Err(e) => {
                    tui.error(&e);
                    tui.cancel_outro("Setup failed.");
                    return CommandResult {
                        exit_code: 1,
                        out: Vec::new(),
                        err: Vec::new(),
                        linger: false,
                    };
                }
            }
        }
        StorageChoice::ExistingUrl(dsn) => {
            let body = init::render_config(dsn);
            if let Err(e) = write_private(target, &body) {
                tui.error(&format!("Could not write {target}: {e}"));
                tui.cancel_outro("Setup failed.");
                return CommandResult {
                    exit_code: 1,
                    out: Vec::new(),
                    err: Vec::new(),
                    linger: false,
                };
            }
            tui.step(&format!("Saved PostgreSQL URL · wrote {target} (mode 600)"));
        }
    }

    let cfg = match load_config_file(target, &sys.env, true) {
        Ok(c) => c,
        Err(e) => {
            tui.error(&format!("Could not load {target}: {}", e.text()));
            tui.cancel_outro("Setup failed.");
            return CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: Vec::new(),
                linger: false,
            };
        }
    };
    let base_url = default_url(&cfg);

    let mut service_running = false;
    if plan.install_service {
        let install_arg = vec!["install".to_owned()];
        let svc = crate::tui::spin(
            "Starting Superaligned background service...",
            color,
            service::run_service(&cfg, &install_arg, target, sys),
        )
        .await;
        if svc.exit_code == 0 {
            service_running = true;
            tui.step(&format!("Background service listening on {base_url}"));
        } else {
            let msg = if svc.err.is_empty() {
                svc.out.join("; ")
            } else {
                svc.err.join("; ")
            };
            tui.warn(&format!("Background service not started: {msg}"));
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
                tui.warn(&format!("Could not connect {label}: {}", r.err.join("; ")));
            }
        }
        if !connected.is_empty() {
            tui.step(&format!("Connected {}", connected.join(", ")));
        }
    }

    if service_running {
        tui.outro("You're all set! Try: superaligned recall \"what are we working on?\"");
    } else {
        tui.outro("You're all set! Start the server with: superaligned serve");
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
    use std::io::Cursor;

    use super::*;

    fn sample_harnesses() -> Vec<HarnessStatus> {
        vec![
            HarnessStatus {
                id: "claude-code",
                name: "Claude Code",
                found: true,
                version: None,
                registered: false,
                config_path: "/h/.claude.json".to_owned(),
            },
            HarnessStatus {
                id: "codex",
                name: "Codex",
                found: false,
                version: None,
                registered: false,
                config_path: "/h/.codex/config.toml".to_owned(),
            },
        ]
    }

    #[test]
    fn fresh_wizard_defaults_to_local_pg_service_and_detected_agents() {
        // Enter (Local PG), Enter (Yes service), Enter (accept detected Claude Code)
        let input = Cursor::new(b"\r\r\r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let plan = prompt_plan(
            &mut tui,
            "/h/.superaligned/bfm.toml",
            false,
            &sample_harnesses(),
        );
        assert_eq!(
            plan,
            Ok(WizardPlan {
                storage: StorageChoice::LocalPg,
                install_service: true,
                harnesses: vec!["claude-code"],
            })
        );
        let rendered = String::from_utf8_lossy(&out);
        assert!(rendered.contains("┌  Superaligned"), "{rendered}");
        assert!(rendered.contains("Local PostgreSQL 18"), "{rendered}");
        assert!(rendered.contains("Claude Code"), "{rendered}");
    }

    #[test]
    fn existing_config_can_be_kept_and_custom_agents_picked() {
        // Enter (Keep existing), 'n' + Enter (No service), Down + Space (add Codex) + Enter
        let input = Cursor::new(b"\rn\r\x1b[B \r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let plan = prompt_plan(
            &mut tui,
            "/h/.superaligned/bfm.toml",
            true,
            &sample_harnesses(),
        );
        assert_eq!(
            plan,
            Ok(WizardPlan {
                storage: StorageChoice::Keep,
                install_service: false,
                harnesses: vec!["claude-code", "codex"],
            })
        );
    }

    #[test]
    fn existing_postgres_url_prompt_validates_scheme() {
        // Down, Down, Enter (Existing URL), type url + Enter, Enter (Yes service), 'a' (toggle all off? wait: only 1 of 2 is on, so 'a' selects all!) + Enter
        let input = Cursor::new(b"\x1b[B\x1b[B\rpostgres://u@127.0.0.1:5432/bfm\r\ra\r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let plan = prompt_plan(
            &mut tui,
            "/h/.superaligned/bfm.toml",
            false,
            &sample_harnesses(),
        );
        assert_eq!(
            plan,
            Ok(WizardPlan {
                storage: StorageChoice::ExistingUrl("postgres://u@127.0.0.1:5432/bfm".to_owned()),
                install_service: true,
                harnesses: vec!["claude-code", "codex"],
            })
        );
    }
}
