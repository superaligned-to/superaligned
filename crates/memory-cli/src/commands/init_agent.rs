use std::time::Duration;

use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Select, Text};
use memory_core::js_json::JsonValue;
use url::Url;

use super::init_plan::validate_server_url;
use crate::harness::install::apply;
use crate::harness::plan::{HARNESS_IDS, InstallOpts, plan_for_env};
use crate::http::{client, failure_text};
use crate::install_paths::{hook_binary_path, normalize_server_url};
use crate::prompt::{PromptCancelled, cancelled};
use crate::result::CommandResult;
use crate::sys::Sys;

pub struct ReachResult {
    pub ok: bool,
    pub detail: String,
}

pub async fn reach_server(url: &str) -> ReachResult {
    let target = match Url::parse(url).and_then(|b| b.join("/v1/health")) {
        Ok(t) => t,
        Err(e) => {
            return ReachResult {
                ok: false,
                detail: format!("could not reach {url} ({e})"),
            };
        }
    };
    let Ok(c) = client() else {
        return ReachResult {
            ok: false,
            detail: format!("could not reach {url} (no http client)"),
        };
    };
    let res = match c
        .get(target.as_str())
        .timeout(Duration::from_millis(8000))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ReachResult {
                ok: false,
                detail: format!("could not reach {url} ({})", failure_text(&e)),
            };
        }
    };
    let status = res.status().as_u16();
    if !res.status().is_success() {
        return ReachResult {
            ok: false,
            detail: format!("the server answered HTTP {status}"),
        };
    }
    ReachResult {
        ok: true,
        detail: format!("reached {url}"),
    }
}

pub async fn namespaces_for(url: &str) -> Vec<String> {
    let Ok(target) = Url::parse(url).and_then(|b| b.join("/v1/namespaces")) else {
        return Vec::new();
    };
    let Ok(c) = client() else {
        return Vec::new();
    };
    let Ok(res) = c
        .get(target.as_str())
        .timeout(Duration::from_millis(8000))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !res.status().is_success() {
        return Vec::new();
    }
    let Ok(text) = res.text().await else {
        return Vec::new();
    };
    let Ok(page) = JsonValue::from_json_str(&text) else {
        return Vec::new();
    };
    page.get("items")
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn labels() -> Vec<(&'static str, &'static str)> {
    vec![
        ("claude-code", "Claude Code  (~/.claude/settings.json)"),
        ("codex", "Codex  (~/.codex/hooks.json)"),
        (
            "opencode",
            "OpenCode V2  (the ACLP plugin under ~/.config/opencode/plugins)",
        ),
        (
            "openclaw",
            "OpenClaw  (a plugin under ~/.openclaw/extensions)",
        ),
        ("hermes", "Hermes  (~/.hermes/plugins)"),
        ("omp", "OMP  (active profile extensions)"),
        (
            "cursor",
            "Cursor Desktop  (~/.cursor/hooks.json; local only)",
        ),
        ("gemini-cli", "Gemini CLI  (~/.gemini/settings.json)"),
        ("copilot-cli", "GitHub Copilot CLI  ($COPILOT_HOME/hooks)"),
        ("kiro-cli", "Kiro CLI V3  (~/.kiro/hooks)"),
        ("amp", "Amp  ($XDG_CONFIG_HOME/amp/plugins)"),
        (
            "cline-cli",
            "Cline CLI/SDK  (~/.cline/plugins; not editor extensions)",
        ),
        (
            "devin-cli",
            "Devin CLI/Local  ($XDG_CONFIG_HOME/devin/config.json)",
        ),
    ]
}

pub fn harness_menu() -> Vec<String> {
    labels().iter().map(|(_, l)| (*l).to_owned()).collect()
}

pub fn harness_of(label: &str) -> Option<&'static str> {
    labels().iter().find(|(_, l)| *l == label).map(|(h, _)| *h)
}

fn fail1(msg: String) -> CommandResult {
    eprintln!("{msg}");
    CommandResult::fail(vec![msg])
}

fn init_settings_file(
    harnesses: &[&str],
    home: &str,
    env: &memory_service::env_compat::Env,
) -> Result<Option<String>, String> {
    if !harnesses
        .iter()
        .any(|harness| crate::harness::native::IDS.contains(harness))
    {
        return Ok(None);
    }
    let selected = crate::harness::settings::settings_path(env, home);
    if !crate::harness::plan::is_absolute(&selected) {
        return Err("MEMORY_HARNESS_CONFIG must be an absolute path".into());
    }
    let default =
        crate::harness::settings::settings_path(&memory_service::env_compat::Env::default(), home);
    if std::path::Path::new(&selected) != std::path::Path::new(&default)
        && let Some(harness) = harnesses
            .iter()
            .find(|harness| !crate::harness::native::IDS.contains(harness) && **harness != "hermes")
    {
        return Err(format!(
            "{harness} cannot share a custom native settings profile; install it separately."
        ));
    }
    Ok(Some(selected))
}

fn target_settings_file(harness: &str, selected: Option<&str>, home: &str) -> Option<String> {
    selected
        .filter(|selected| {
            crate::harness::native::IDS.contains(&harness)
                || std::path::Path::new(selected)
                    != std::path::Path::new(&crate::harness::settings::settings_path(
                        &memory_service::env_compat::Env::default(),
                        home,
                    ))
        })
        .map(str::to_owned)
}

pub async fn run_agent_init(home: &str) -> Result<CommandResult, PromptCancelled> {
    let sys = Sys::process();
    let answer = cancelled(
        Text::new("Where is the memory server?")
            .with_initial_value("http://127.0.0.1:8787")
            .with_validator(|v: &str| {
                Ok(match validate_server_url(v) {
                    Some(m) => Validation::Invalid(m.into()),
                    None => Validation::Valid,
                })
            })
            .prompt(),
    )?;
    let server = match normalize_server_url(&answer) {
        Ok(s) => s,
        Err(e) => return Ok(fail1(e)),
    };
    let picked = cancelled(
        MultiSelect::new("Which agents on this machine?", harness_menu())
            .with_validator(|s: &[inquire::list_option::ListOption<&String>]| {
                Ok(if s.is_empty() {
                    Validation::Invalid("pick at least one".into())
                } else {
                    Validation::Valid
                })
            })
            .prompt(),
    )?;
    let harnesses: Vec<&str> = picked.iter().filter_map(|l| harness_of(l)).collect();
    let selected_settings = match init_settings_file(&harnesses, home, &sys.env) {
        Ok(file) => file,
        Err(error) => return Ok(fail1(error)),
    };
    if let Err(error) =
        crate::harness::native::preflight_selected(&harnesses, home, &sys.cwd, &sys.env)
    {
        return Ok(fail1(error.0));
    }
    let base = if harnesses
        .iter()
        .any(|h| crate::harness::native::IDS.contains(h))
    {
        match crate::harness::aclp_cli::base(&sys.env) {
            Ok(b) => Some(b),
            Err(e) => return Ok(fail1(e)),
        }
    } else {
        None
    };
    let reach = reach_server(&server).await;
    if reach.ok {
        println!("{}", reach.detail);
    } else {
        println!("{}", reach.detail);
        let anyway = cancelled(
            Confirm::new("Write the hooks anyway?")
                .with_default(false)
                .prompt(),
        )?;
        if !anyway {
            println!("Nothing was written.");
            return Ok(CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: Vec::new(),
                linger: false,
            });
        }
    }
    let reachable = namespaces_for(&server).await;
    let namespace = if reachable.is_empty() {
        cancelled(
            Text::new("Which namespace should this agent write to?")
                .with_initial_value("default")
                .prompt(),
        )?
    } else {
        cancelled(Select::new("Which namespace should this agent write to?", reachable).prompt())?
    };
    let mut plans = Vec::new();
    for h in &harnesses {
        match plan_for_env(
            &InstallOpts {
                harness: (*h).to_owned(),
                bin: hook_binary_path(),
                url: server.clone(),
                namespace: namespace.clone(),
                home: home.to_owned(),
                settings_file: target_settings_file(h, selected_settings.as_deref(), home),
                aclp_url: crate::install_paths::aclp_url(&server, None),
                ..InstallOpts::default()
            },
            &sys.env,
        ) {
            Ok(p) => plans.push(p),
            Err(e) => return Ok(fail1(e.0)),
        }
    }
    println!("Files to write");
    for p in &plans {
        for t in &p.targets {
            println!("  {}  ({:o})", t.path, t.mode);
        }
    }
    let go = cancelled(Confirm::new("Write them?").with_default(true).prompt())?;
    if !go {
        println!("Nothing was written.");
        return Ok(CommandResult::ok(Vec::new()));
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let run = |a: &[String]| crate::harness::install::run_command(a, home, &path);
    let aclp = crate::install_paths::aclp_url(&server, None);
    for p in &plans {
        match apply(p, home, &path) {
            Ok(r) => {
                for w in &r.written {
                    println!("{w}");
                }
                if let Some(base) = &base
                    && crate::harness::native::IDS.contains(&p.harness.as_str())
                {
                    match crate::harness::aclp_cli::finish(
                        &run,
                        base,
                        home,
                        &p.harness,
                        aclp.as_deref(),
                    ) {
                        Ok(lines) => lines.iter().for_each(|l| println!("{l}")),
                        Err(e) => return Ok(fail1(e)),
                    }
                }
                println!("{}", p.harness);
                for n in &r.notes {
                    println!("  {n}");
                }
            }
            Err(e) => return Ok(fail1(e.0)),
        }
    }
    println!("{} now recall from {server}.", harnesses.join(", "));
    Ok(CommandResult::ok(Vec::new()))
}

pub fn known_harnesses() -> [&'static str; 13] {
    HARNESS_IDS
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn interactive_choices_cover_every_installable_harness_once() {
        let menu = harness_menu();
        let ids: Vec<_> = menu.iter().filter_map(|label| harness_of(label)).collect();
        for id in HARNESS_IDS {
            assert_eq!(ids.iter().filter(|found| **found == id).count(), 1, "{id}");
        }
        assert_eq!(ids.len(), HARNESS_IDS.len());
        assert_eq!(harness_of("not a harness"), None);
    }

    #[test]
    fn native_and_compatible_targets_share_the_selected_login_profile() {
        let env =
            memory_service::env_compat::env_of([("MEMORY_HARNESS_CONFIG", "/accounts/work.json")]);
        let selected = init_settings_file(
            &["omp", "cursor", "codex", "opencode", "hermes"],
            "/home/test",
            &env,
        )
        .expect("compatible agents accept the selected login profile");
        assert_eq!(selected.as_deref(), Some("/accounts/work.json"));
        for harness in ["omp", "cursor", "codex", "opencode", "hermes"] {
            let plan = plan_for_env(
                &InstallOpts {
                    harness: harness.into(),
                    home: "/home/test".into(),
                    bin: "/opt/memory".into(),
                    url: "http://localhost:8787".into(),
                    namespace: "work".into(),
                    settings_file: target_settings_file(harness, selected.as_deref(), "/home/test"),
                    ..InstallOpts::default()
                },
                &env,
            )
            .expect("compatible agent installation plan is valid");
            assert_eq!(
                plan.targets[0].path,
                selected
                    .as_deref()
                    .expect("native selection resolves a profile")
            );
        }
    }

    #[test]
    fn custom_native_profile_rejects_incompatible_mixed_targets() {
        let env =
            memory_service::env_compat::env_of([("MEMORY_HARNESS_CONFIG", "/accounts/work.json")]);
        let error = init_settings_file(&["omp", "openclaw"], "/home/test", &env)
            .expect_err("incompatible legacy target must reject a custom native profile");
        assert!(error.contains("openclaw"));
        assert!(error.contains("separate"));
    }

    #[test]
    fn default_native_mixed_install_keeps_existing_account_and_legacy_paths() {
        let selected = init_settings_file(
            &["cursor", "claude-code", "openclaw"],
            "/home/test",
            &memory_service::env_compat::Env::default(),
        )
        .expect("default native profile remains compatible with legacy targets");
        assert_eq!(selected.as_deref(), Some("/home/test/.memory/harness.json"));
        assert_eq!(
            target_settings_file("cursor", selected.as_deref(), "/home/test"),
            selected
        );
        assert_eq!(
            target_settings_file("claude-code", selected.as_deref(), "/home/test"),
            selected
        );
        assert_eq!(
            target_settings_file("openclaw", selected.as_deref(), "/home/test"),
            None
        );
    }
}
