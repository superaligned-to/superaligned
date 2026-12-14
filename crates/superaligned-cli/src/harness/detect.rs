use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use aclp_hooks::{HarnessId, Support, adapter_for};
use superaligned_engine::core::compat::Env;

use super::aclp::{all_connectable_harnesses, is_hook_installed};
use super::install::is_registered_in_raw;
use super::plan::{is_harness_id, mcp_config_path_in};
use crate::commands::hook::hook_env_from_sys;
use crate::platform;
use crate::sys::Sys;

const VERSION_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub apps: &'static [&'static str],
    pub bins: &'static [&'static str],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detected {
    pub found: bool,
    pub bin: Option<PathBuf>,
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub found: bool,
    pub registered: bool,
    pub mcp: bool,
    pub has_hook: bool,
    pub mcp_connected: bool,
    pub hook_connected: bool,
}

#[must_use]
pub fn probe_of(harness: &str) -> Option<Probe> {
    Some(match harness {
        "claude-code" => Probe {
            apps: &[],
            bins: &["claude"],
        },
        "openclaw" => Probe {
            apps: &["OpenClaw.app"],
            bins: &["openclaw"],
        },
        "codex" => Probe {
            apps: &["Codex.app"],
            bins: &["codex"],
        },
        "cursor" => Probe {
            apps: &["Cursor.app"],
            bins: &["cursor-agent", "cursor"],
        },
        "opencode" => Probe {
            apps: &[],
            bins: &["opencode"],
        },
        "gemini-cli" => Probe {
            apps: &[],
            bins: &["gemini"],
        },
        "plasma" => Probe {
            apps: &[],
            bins: &["plasma"],
        },
        "antigravity" => Probe {
            apps: &[],
            bins: &["agy"],
        },
        "droid" => Probe {
            apps: &[],
            bins: &["droid"],
        },
        "goose" => Probe {
            apps: &["Goose.app"],
            bins: &["goose"],
        },
        "cline-cli" => Probe {
            apps: &[],
            bins: &["cline"],
        },
        "roo-code" => Probe {
            apps: &[],
            bins: &["roo"],
        },
        "windsurf" => Probe {
            apps: &["Windsurf.app"],
            bins: &["windsurf"],
        },
        "zed" => Probe {
            apps: &["Zed.app"],
            bins: &["zed"],
        },
        "copilot-cli" => Probe {
            apps: &[],
            bins: &["copilot"],
        },
        "openhands" => Probe {
            apps: &[],
            bins: &["openhands"],
        },
        "moltis" => Probe {
            apps: &[],
            bins: &["moltis"],
        },
        "continue" => Probe {
            apps: &[],
            bins: &["cn", "continue"],
        },
        "zeroclaw" => Probe {
            apps: &[],
            bins: &["zeroclaw"],
        },
        "picoclaw" => Probe {
            apps: &[],
            bins: &["picoclaw"],
        },
        "hermes" => Probe {
            apps: &[],
            bins: &["hermes"],
        },
        "amp" => Probe {
            apps: &[],
            bins: &["amp"],
        },
        "kiro-cli" => Probe {
            apps: &[],
            bins: &["kiro-cli", "kiro"],
        },
        "devin-cli" => Probe {
            apps: &[],
            bins: &["devin"],
        },
        "qwen-code" => Probe {
            apps: &[],
            bins: &["qwen"],
        },
        "omp" => Probe {
            apps: &[],
            bins: &["omp"],
        },
        "pi" => Probe {
            apps: &[],
            bins: &["pi"],
        },
        "auggie" => Probe {
            apps: &[],
            bins: &["auggie"],
        },
        "crush" => Probe {
            apps: &[],
            bins: &["crush"],
        },
        "claude-desktop" => Probe {
            apps: &["Claude.app"],
            bins: &[],
        },
        "chatgpt-desktop" => Probe {
            apps: &["ChatGPT.app"],
            bins: &[],
        },
        _ => return None,
    })
}

#[must_use]
pub fn display_name(harness: &str) -> Option<&'static str> {
    Some(match harness {
        "claude-code" => "Claude Code",
        "openclaw" => "OpenClaw",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        "gemini-cli" => "Gemini CLI",
        "plasma" => "Plasma",
        "antigravity" => "Antigravity",
        "droid" => "Factory Droid",
        "goose" => "Goose",
        "cline-cli" => "Cline CLI",
        "roo-code" => "Roo Code",
        "windsurf" => "Windsurf",
        "zed" => "Zed",
        "copilot-cli" => "GitHub Copilot CLI",
        "openhands" => "OpenHands",
        "moltis" => "Moltis",
        "continue" => "Continue",
        "zeroclaw" => "ZeroClaw",
        "picoclaw" => "PicoClaw",
        "pi" => "Pi",
        "omp" => "OMP",
        "hermes" => "Hermes Agent",
        "kiro-cli" => "Kiro CLI",
        "amp" => "Amp",
        "devin-cli" => "Devin CLI",
        "qwen-code" => "Qwen Code",
        "auggie" => "Auggie CLI",
        "crush" => "Crush",
        "claude-desktop" => "Claude Desktop",
        "chatgpt-desktop" => "ChatGPT Desktop",
        _ => return None,
    })
}

fn run_with_timeout(mut cmd: Command, wait: Duration) -> Option<(Option<i32>, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code(),
            Err(_) => return None,
            Ok(None) if started.elapsed() >= wait => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
        }
    };
    Some((code, reader.join().ok()?))
}

#[must_use]
pub fn parse_version(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let tok = line
        .split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        .find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()));
    Some(tok.unwrap_or(line).chars().take(40).collect())
}

fn version_of(bin: &Path) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version");
    let (code, out) = run_with_timeout(cmd, VERSION_WAIT)?;
    if code != Some(0) {
        return None;
    }
    parse_version(&out)
}

fn probe_presence(probe: &Probe, apps: &[PathBuf], path: &str) -> (bool, Option<PathBuf>) {
    let bin = probe.bins.iter().find_map(|b| platform::find_bin(b, path));
    let app = probe
        .apps
        .iter()
        .any(|a| apps.iter().any(|d| d.join(a).is_dir()));
    (bin.is_some() || app, bin)
}

#[must_use]
pub fn detect_harness(harness: &str, apps: &[PathBuf], path: &str, with_version: bool) -> Detected {
    let Some(probe) = probe_of(harness) else {
        return Detected::default();
    };
    let (found, bin) = probe_presence(&probe, apps, path);
    let version = if with_version {
        bin.as_deref().and_then(version_of)
    } else {
        None
    };
    Detected {
        found,
        bin,
        version,
    }
}

#[must_use]
pub fn detect_all(
    apps: &[PathBuf],
    path: &str,
    with_versions: bool,
) -> BTreeMap<&'static str, Detected> {
    let mut base: BTreeMap<&'static str, Detected> = all_connectable_harnesses()
        .into_iter()
        .filter_map(|id| {
            let probe = probe_of(id)?;
            let (found, bin) = probe_presence(&probe, apps, path);
            Some((
                id,
                Detected {
                    found,
                    bin,
                    version: None,
                },
            ))
        })
        .collect();
    if with_versions {
        let jobs: Vec<_> = base
            .iter()
            .filter_map(|(&id, d)| d.bin.clone().map(|b| (id, b)))
            .map(|(id, bin)| thread::spawn(move || (id, version_of(&bin))))
            .collect();
        for job in jobs {
            if let Ok((id, version)) = job.join()
                && let Some(entry) = base.get_mut(id)
            {
                entry.version = version;
            }
        }
    }
    base
}

#[must_use]
pub fn status_all(home: &str, env: &Env, apps: &[PathBuf], path: &str) -> Vec<HarnessStatus> {
    let mut detected = detect_all(apps, path, false);
    let sys = Sys {
        home: home.to_owned(),
        cwd: home.to_owned(),
        env: env.clone(),
    };
    let hook_env = hook_env_from_sys(&sys);
    let aclp_found = aclp_hooks::detect_all(&hook_env);
    all_connectable_harnesses()
        .into_iter()
        .map(|id| {
            let d = detected.remove(id).unwrap_or_default();
            let aclp_hid = HarnessId::parse(id);
            let support = aclp_hid.map(|h| adapter_for(h).support());
            let has_native_mcp = is_harness_id(id);
            let has_aclp_mcp = support == Some(Support::Mcp);
            let mcp = has_native_mcp || has_aclp_mcp;
            let has_hook = matches!(support, Some(Support::Lifecycle | Support::Observe));
            let found = d.found || aclp_hid.is_some_and(|h| aclp_found.contains(&h));
            let native_mcp_connected = has_native_mcp && {
                let config_path = mcp_config_path_in(id, home, env);
                std::fs::read_to_string(&config_path)
                    .ok()
                    .is_some_and(|raw| is_registered_in_raw(id, &raw))
            };
            let aclp_installed = aclp_hid.is_some_and(|h| is_hook_installed(h, &sys));
            let mcp_connected = native_mcp_connected || (has_aclp_mcp && aclp_installed);
            let hook_connected = has_hook && aclp_installed;
            let registered = mcp_connected || hook_connected;
            HarnessStatus {
                id,
                name: display_name(id).unwrap_or(id),
                found,
                registered,
                mcp,
                has_hook,
                mcp_connected,
                hook_connected,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use crate::harness::install::connect;
    #[cfg(unix)]
    use crate::harness::plan::InstallOpts;

    #[cfg(unix)]
    struct Tmp(PathBuf);

    #[cfg(unix)]
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    impl Tmp {
        fn new() -> Self {
            let p =
                std::env::temp_dir().join(format!("superaligned-detect-{}", uuid::Uuid::new_v4()));
            let _ = fs::create_dir_all(&p);
            Self(p)
        }
    }

    #[cfg(unix)]
    fn stub_bin(dir: &Path, name: &str, body: &str, exec: bool) {
        let p = dir.join(name);
        let _ = fs::create_dir_all(dir);
        let _ = fs::write(&p, body);
        let _ = fs::set_permissions(
            &p,
            fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_config_folder_alone_never_counts_as_installed() {
        let t = Tmp::new();
        let home = t.0.join("home");
        let bin = t.0.join("bin");
        let apps = t.0.join("apps");
        for d in [
            ".claude",
            "Library/Application Support/Claude",
            ".openclaw",
            ".codex",
            ".cursor",
            ".config/opencode",
            ".gemini",
        ] {
            let _ = fs::create_dir_all(home.join(d));
        }
        let _ = fs::write(home.join(".claude.json"), "{}\n");
        let _ = fs::write(home.join(".openclaw/openclaw.json"), "{}\n");
        stub_bin(&bin, "claude", "#!/bin/sh\necho 9.9.9\n", false);

        let all = detect_all(&[apps], &bin.to_string_lossy(), true);
        assert_eq!(all.len(), all_connectable_harnesses().len());
        assert_eq!(all.len(), 31);
        assert!(all.values().all(|d| !d.found && d.version.is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn app_bundle_or_executable_and_failing_version_probe_work() {
        let t = Tmp::new();
        let bin = t.0.join("bin");
        let apps = t.0.join("apps");
        let _ = fs::create_dir_all(apps.join("OpenClaw.app"));
        stub_bin(
            &bin,
            "claude",
            "#!/bin/sh\necho 'claude version v2.1.0 (Claude Code)'\n",
            true,
        );
        stub_bin(&bin, "codex", "#!/bin/sh\nexit 3\n", true);
        stub_bin(&bin, "agy", "#!/bin/sh\necho 'agy 1.0.0'\n", true);

        let all = detect_all(&[apps], &bin.to_string_lossy(), true);
        assert!(all["openclaw"].found);
        assert!(all["claude-code"].found);
        assert_eq!(all["claude-code"].version.as_deref(), Some("2.1.0"));
        assert!(all["codex"].found);
        assert_eq!(all["codex"].version, None);
        assert!(all["antigravity"].found);
        assert_eq!(all["antigravity"].version.as_deref(), Some("1.0.0"));
        assert!(!all["cursor"].found);
    }

    #[cfg(unix)]
    #[test]
    fn status_all_reports_all_harnesses_and_registration() {
        let t = Tmp::new();
        let home = t.0.join("home");
        let bin = t.0.join("bin");
        let apps = t.0.join("apps");
        let _ = fs::create_dir_all(&home);
        let _ = fs::create_dir_all(apps.join("OpenClaw.app"));
        stub_bin(&bin, "openclaw", "#!/bin/sh\necho '2026.1.0'\n", true);
        stub_bin(&bin, "plasma", "#!/bin/sh\necho '0.2.0'\n", true);

        let env = Env::default();
        connect(
            &InstallOpts {
                harness: "openclaw".to_owned(),
                url: "http://127.0.0.1:8787".to_owned(),
                token: None,
                home: home.to_string_lossy().into_owned(),
            },
            &env,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let statuses = status_all(
            &home.to_string_lossy(),
            &env,
            &[apps],
            &bin.to_string_lossy(),
        );
        assert_eq!(statuses.len(), all_connectable_harnesses().len());
        assert_eq!(statuses.len(), 31);
        let plasma = statuses
            .iter()
            .find(|s| s.id == "plasma")
            .unwrap_or_else(|| panic!("missing plasma"));
        assert_eq!(plasma.name, "Plasma");
        assert!(plasma.found);
        assert!(!plasma.registered);
        let claw = statuses
            .iter()
            .find(|s| s.id == "openclaw")
            .unwrap_or_else(|| panic!("missing openclaw"));
        assert_eq!(claw.name, "OpenClaw");
        assert!(claw.found);
        assert!(claw.registered);
    }
}
