use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use bfm_engine::core::compat::{Env, env_value};

use super::install::is_registered_in_raw;
use super::plan::{HARNESS_IDS, mcp_config_path_in};
use crate::platform;

const VERSION_WAIT: Duration = Duration::from_secs(2);
const SHELL_WAIT: Duration = Duration::from_secs(3);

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
    pub version: Option<String>,
    pub registered: bool,
    pub config_path: String,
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

fn shell_path(env: &Env) -> Option<String> {
    let cmd = platform::login_shell_path(env)?;
    let (code, out) = run_with_timeout(cmd, SHELL_WAIT)?;
    if code != Some(0) {
        return None;
    }
    let last = out.lines().last()?.trim().to_owned();
    last.contains('/').then_some(last)
}

pub(crate) fn path_with(cur: &str, extra: &[&str]) -> String {
    platform::join_path(std::env::split_paths(cur).chain(extra.iter().map(PathBuf::from)))
}

#[must_use]
pub fn login_path(env: &Env) -> String {
    shell_path(env).unwrap_or_else(|| {
        let cur = env_value(env, "PATH").unwrap_or_default();
        path_with(&cur, platform::EXTRA_BIN_DIRS)
    })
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
    let mut base: BTreeMap<&'static str, Detected> = HARNESS_IDS
        .iter()
        .filter_map(|&id| {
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
pub fn status_all(
    home: &str,
    env: &Env,
    apps: &[PathBuf],
    path: &str,
    with_versions: bool,
) -> Vec<HarnessStatus> {
    let mut detected = detect_all(apps, path, with_versions);
    HARNESS_IDS
        .iter()
        .map(|&id| {
            let d = detected.remove(id).unwrap_or_default();
            let config_path = mcp_config_path_in(id, home, env);
            let registered = std::fs::read_to_string(&config_path)
                .ok()
                .is_some_and(|raw| is_registered_in_raw(id, &raw));
            HarnessStatus {
                id,
                name: display_name(id).unwrap_or(id),
                found: d.found,
                version: d.version,
                registered,
                config_path,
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
            let p = std::env::temp_dir().join(format!("bfm-detect-{}", uuid::Uuid::new_v4()));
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
            true,
        );
        assert_eq!(statuses.len(), 20);
        let plasma = statuses
            .iter()
            .find(|s| s.id == "plasma")
            .unwrap_or_else(|| panic!("missing plasma"));
        assert_eq!(plasma.name, "Plasma");
        assert!(plasma.found);
        assert_eq!(plasma.version.as_deref(), Some("0.2.0"));
        assert!(!plasma.registered);
        let claw = statuses
            .iter()
            .find(|s| s.id == "openclaw")
            .unwrap_or_else(|| panic!("missing openclaw"));
        assert_eq!(claw.name, "OpenClaw");
        assert!(claw.found);
        assert!(claw.registered);
        assert_eq!(claw.version.as_deref(), Some("2026.1.0"));
    }
}
