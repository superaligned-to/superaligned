use std::path::{Path, PathBuf};

use crate::commands::{service, systemd};
use crate::server_guard::{locked, serve_lock_path};
use crate::sys::Sys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagedService {
    Launchd {
        domain: String,
        label: String,
        state: Option<String>,
        pid: Option<u64>,
    },
    Systemd {
        unit: String,
        active: String,
        pid: Option<u64>,
    },
}

pub fn normalize_path(path: &str, cwd: &str) -> PathBuf {
    let p = Path::new(path);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    };
    std::fs::canonicalize(&abs).unwrap_or_else(|_| std::path::absolute(&abs).unwrap_or(abs))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn plist_program_args(body: &str) -> Vec<String> {
    let Some(after_key) = body.split("<key>ProgramArguments</key>").nth(1) else {
        return Vec::new();
    };
    let Some(after_open) = after_key.split("<array>").nth(1) else {
        return Vec::new();
    };
    let Some(inside) = after_open.split("</array>").next() else {
        return Vec::new();
    };
    let mut args = Vec::new();
    let mut rest = inside;
    while let Some((_, tail)) = rest.split_once("<string>") {
        let Some((val, after)) = tail.split_once("</string>") else {
            break;
        };
        args.push(unescape_xml(val));
        rest = after;
    }
    args
}

fn config_from_args(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--config" {
            return iter.next().cloned();
        }
        if let Some(val) = arg.strip_prefix("--config=") {
            return Some(val.to_owned());
        }
    }
    None
}

fn plist_home(body: &str) -> Option<String> {
    let after_key = body.split("<key>HOME</key>").nth(1)?;
    let trimmed = after_key.trim_start();
    let after_open = trimmed.strip_prefix("<string>")?;
    let (val, _) = after_open.split_once("</string>")?;
    Some(unescape_xml(val))
}

pub(crate) fn plist_matches(body: &str, home: &str, config_path: &str, cwd: &str) -> bool {
    let args = plist_program_args(body);
    let Some(cfg) = config_from_args(&args) else {
        return false;
    };
    if normalize_path(&cfg, cwd) != normalize_path(config_path, cwd) {
        return false;
    }
    if let Some(plist_home) = plist_home(body)
        && normalize_path(&plist_home, "/") != normalize_path(home, "/")
    {
        return false;
    }
    true
}

fn systemd_exec_start_args(body: &str, home: &str) -> Vec<String> {
    let Some(line) = body
        .lines()
        .filter_map(|l| {
            let trimmed = l.trim_start();
            let (key, val) = trimmed.split_once('=')?;
            (key.trim_end() == "ExecStart").then_some(val.trim_start())
        })
        .next_back()
    else {
        return Vec::new();
    };
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                '%' => match chars.peek().copied() {
                    Some('%') => {
                        let _ = chars.next();
                        cur.push('%');
                    }
                    Some('h') => {
                        let _ = chars.next();
                        cur.push_str(home);
                    }
                    _ => cur.push('%'),
                },
                other => cur.push(other),
            }
            continue;
        }
        match c {
            '"' => {
                in_quotes = true;
                in_token = true;
            }
            '%' => match chars.peek().copied() {
                Some('%') => {
                    let _ = chars.next();
                    cur.push('%');
                    in_token = true;
                }
                Some('h') => {
                    let _ = chars.next();
                    cur.push_str(home);
                    in_token = true;
                }
                _ => {
                    cur.push('%');
                    in_token = true;
                }
            },
            ch if ch.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            other => {
                cur.push(other);
                in_token = true;
            }
        }
    }
    if in_token {
        args.push(cur);
    }
    if let Some(first) = args.first_mut() {
        let stripped = first.trim_start_matches(['-', '@', '+', '!', ':']);
        if stripped.len() != first.len() {
            *first = stripped.to_owned();
        }
    }
    if args.first().is_some_and(String::is_empty) {
        args.remove(0);
    }
    args
}

pub(crate) fn unit_matches(body: &str, home: &str, config_path: &str, cwd: &str) -> bool {
    let args = systemd_exec_start_args(body, home);
    if args.is_empty() {
        return false;
    }
    let Some(cfg) = config_from_args(&args) else {
        let default_cfg = Path::new(home).join(".bfm").join("bfm.toml");
        return normalize_path(&default_cfg.to_string_lossy(), cwd)
            == normalize_path(config_path, cwd);
    };
    normalize_path(&cfg, cwd) == normalize_path(config_path, cwd)
}

pub(crate) fn real_serve_locked(home: &str) -> bool {
    locked(&serve_lock_path(home))
}

pub(crate) fn real_service_state(sys: &Sys, config_path: &str) -> Option<ManagedService> {
    if cfg!(target_os = "macos") {
        let uid = service::sudo_target(&sys.env)
            .ok()
            .flatten()
            .map_or_else(service::current_uid, |t| t.uid);
        let (domain, label) = service::locate(&uid, &service::launchctl)?;
        let plist = if domain == "system" {
            Path::new(service::DAEMONS)
                .join(format!("{label}.plist"))
                .to_string_lossy()
                .into_owned()
        } else {
            service::plist_of(&sys.home, label)
        };
        let body = std::fs::read_to_string(&plist).ok()?;
        if !plist_matches(&body, &sys.home, config_path, &sys.cwd) {
            return None;
        }
        let shown = service::launchctl(&["print".to_owned(), format!("{domain}/{label}")]);
        let (state, pid) = service::parse_print(&shown.stdout);
        Some(ManagedService::Launchd {
            domain,
            label: label.to_owned(),
            state,
            pid,
        })
    } else {
        let unit = if !Path::new(&systemd::unit_path(&sys.home)).exists()
            && Path::new(&systemd::old_unit_path(&sys.home)).exists()
        {
            systemd::OLD_UNIT
        } else {
            systemd::UNIT
        };
        let path = systemd::unit_of(&sys.home, unit);
        let body = std::fs::read_to_string(&path).ok()?;
        if !unit_matches(&body, &sys.home, config_path, &sys.cwd) {
            return None;
        }
        let active_out = systemd::exec("systemctl", &["--user", "is-active", unit]);
        let active_trimmed = active_out.stdout.trim();
        let active = if active_trimmed.is_empty() {
            "unknown".to_owned()
        } else {
            active_trimmed.to_owned()
        };
        let pid_out = systemd::exec(
            "systemctl",
            &["--user", "show", unit, "--property=MainPID", "--value"],
        );
        let pid = pid_out.stdout.trim().parse::<u64>().ok().filter(|p| *p > 0);
        Some(ManagedService::Systemd {
            unit: unit.to_owned(),
            active,
            pid,
        })
    }
}
