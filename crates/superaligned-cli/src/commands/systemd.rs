use std::path::{Path, PathBuf};

use superaligned_engine::core::compat::{Env, env_value};
use superaligned_engine::service::config::Config;

use super::init;
use super::service::{Exec, absolute, find_worker_binary, port_conflict, res};
use crate::daemon::{
    Health, Ops, RealOps, await_answer, format_startup_lines, server_log_path, worker_log_path,
};
use crate::harness::aclp::{
    read_worker_aclp_listen_address, read_worker_aclp_port, worker_config_path,
};
use crate::result::CommandResult;
use crate::sys::Sys;

pub const UNIT: &str = "superaligned.service";
pub const WORKER_UNIT: &str = "superaligned-worker.service";
pub const LEGACY_UNIT: &str = "bfm.service";
pub const LEGACY_WORKER_UNIT: &str = "bfm-worker.service";

const START_TIMEOUT_MS: f64 = 30_000.0;

pub struct Linux<'a, O: Ops> {
    pub home: String,
    pub xdg_config_home: Option<String>,
    pub user: String,
    pub exe: String,
    pub env_path: String,
    pub run: &'a (dyn Fn(&str, &[&str]) -> Exec + Sync),
    pub ops: &'a O,
}

impl<O: Ops> Linux<'_, O> {
    fn unit_path(&self) -> String {
        systemd_user_dir(&self.home, self.xdg_config_home.as_deref())
            .join(UNIT)
            .to_string_lossy()
            .into_owned()
    }

    fn worker_unit_path(&self) -> String {
        systemd_user_dir(&self.home, self.xdg_config_home.as_deref())
            .join(WORKER_UNIT)
            .to_string_lossy()
            .into_owned()
    }

    fn legacy_unit_path(&self) -> String {
        systemd_user_dir(&self.home, self.xdg_config_home.as_deref())
            .join(LEGACY_UNIT)
            .to_string_lossy()
            .into_owned()
    }

    fn legacy_worker_unit_path(&self) -> String {
        systemd_user_dir(&self.home, self.xdg_config_home.as_deref())
            .join(LEGACY_WORKER_UNIT)
            .to_string_lossy()
            .into_owned()
    }

    fn active_unit(&self) -> Option<(&'static str, String)> {
        let p = self.unit_path();
        if Path::new(&p).exists() {
            return Some((UNIT, p));
        }
        let legacy = self.legacy_unit_path();
        if Path::new(&legacy).exists() {
            return Some((LEGACY_UNIT, legacy));
        }
        None
    }

    fn active_worker_unit(&self) -> Option<(&'static str, String)> {
        let p = self.worker_unit_path();
        if Path::new(&p).exists() {
            return Some((WORKER_UNIT, p));
        }
        let legacy = self.legacy_worker_unit_path();
        if Path::new(&legacy).exists() {
            return Some((LEGACY_WORKER_UNIT, legacy));
        }
        None
    }
}

fn exec_start_args(val: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = val
        .trim_start()
        .trim_start_matches(['-', '@', '+', '!'])
        .chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur).replace("%%", "%"));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur.replace("%%", "%"));
    }
    out
}

fn parse_exec_start_binary(val: &str) -> Option<String> {
    exec_start_args(val)
        .into_iter()
        .next()
        .filter(|s| !s.is_empty())
}

fn exec_start_lines(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines().filter_map(|line| {
        line.trim_start()
            .strip_prefix("ExecStart")?
            .trim_start()
            .strip_prefix('=')
    })
}

pub(crate) fn unit_config_path(raw: &str) -> Option<String> {
    let line = exec_start_lines(raw).last()?;
    let args = exec_start_args(line);
    args.windows(2)
        .find(|w| w[0] == "--config")
        .map(|w| w[1].clone())
}

pub fn installed_config<O: Ops>(c: &Linux<'_, O>) -> Option<String> {
    let (_, p) = c.active_unit()?;
    unit_config_path(&std::fs::read_to_string(p).ok()?)
}

fn unit_exec_start_program(raw: &str) -> Option<String> {
    exec_start_lines(raw)
        .filter_map(parse_exec_start_binary)
        .last()
}

fn unit_uses_legacy_binary(path: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| unit_exec_start_program(&raw))
        .is_some_and(|p| super::service::is_legacy_binary_path(&p))
}

fn unit_uses_legacy_home_config(path: &str, home: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|raw| {
        super::service::unit_uses_legacy_home_config(&raw.replace("%%", "%"), home)
    })
}

pub fn needs_server_migration<O: Ops>(c: &Linux<'_, O>) -> bool {
    Path::new(&c.legacy_unit_path()).exists()
        || unit_uses_legacy_home_config(&c.unit_path(), &c.home)
        || c.active_unit()
            .is_some_and(|(u, p)| u == LEGACY_UNIT || unit_uses_legacy_binary(&p))
}

pub fn needs_worker_migration<O: Ops>(c: &Linux<'_, O>) -> bool {
    Path::new(&c.legacy_worker_unit_path()).exists()
        || c.active_worker_unit()
            .is_some_and(|(u, p)| u == LEGACY_WORKER_UNIT || unit_uses_legacy_binary(&p))
}

pub fn detect_loaded<O: Ops>(c: &Linux<'_, O>) -> (bool, bool, bool) {
    let unit = c.unit_path();
    let worker_unit = c.worker_unit_path();
    let is_active = |u: &str| {
        let active = systemctl(c, &["is-active", u]);
        active.status == Some(0) && active.stdout.trim() == "active"
    };
    let srv_new = Path::new(&unit).exists() && is_active(UNIT);
    let srv_legacy = is_active(LEGACY_UNIT) || (srv_new && unit_uses_legacy_binary(&unit));
    let worker_new = Path::new(&worker_unit).exists() && is_active(WORKER_UNIT);
    let worker_legacy =
        is_active(LEGACY_WORKER_UNIT) || (worker_new && unit_uses_legacy_binary(&worker_unit));
    (
        srv_new || srv_legacy,
        worker_new || worker_legacy,
        srv_legacy || worker_legacy,
    )
}

fn systemd_user_dir(home: &str, xdg_config_home: Option<&str>) -> PathBuf {
    match xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        Some(xdg) => Path::new(xdg).join("systemd/user"),
        None => Path::new(home).join(".config/systemd/user"),
    }
}

pub(crate) fn installed(home: &str, env: &Env) -> (bool, bool) {
    let dir = systemd_user_dir(home, env_value(env, "XDG_CONFIG_HOME").as_deref());
    let has = |unit: &str| dir.join(unit).exists();
    (
        has(UNIT) || has(LEGACY_UNIT),
        has(WORKER_UNIT) || has(LEGACY_WORKER_UNIT),
    )
}

pub fn unit_path_in(home: &str, env: &Env) -> String {
    let xdg = env_value(env, "XDG_CONFIG_HOME");
    systemd_user_dir(home, xdg.as_deref())
        .join(UNIT)
        .to_string_lossy()
        .into_owned()
}

pub fn unit_path(home: &str) -> String {
    systemd_user_dir(home, None)
        .join(UNIT)
        .to_string_lossy()
        .into_owned()
}

pub fn worker_unit_path(home: &str) -> String {
    systemd_user_dir(home, None)
        .join(WORKER_UNIT)
        .to_string_lossy()
        .into_owned()
}

fn quoted(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");

    format!("\"{escaped}\"")
}

fn bare(s: &str) -> String {
    s.replace('%', "%%")
}

pub fn render_unit(exe: &str, config_path: &str, log_path: &str, env_path: &str) -> String {
    let dir = Path::new(config_path)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());

    [
        "[Unit]".to_owned(),
        "Description=Superaligned memory server".to_owned(),
        String::new(),
        "[Service]".to_owned(),
        format!(
            "ExecStart={} serve --config {}",
            quoted(exe),
            quoted(config_path)
        ),
        format!("WorkingDirectory={}", bare(&dir)),
        format!("Environment={}", quoted(&format!("PATH={env_path}"))),
        "Restart=on-failure".to_owned(),
        "RestartSec=5".to_owned(),
        format!("StandardOutput=append:{}", bare(log_path)),
        format!("StandardError=append:{}", bare(log_path)),
        String::new(),
        "[Install]".to_owned(),
        "WantedBy=default.target".to_owned(),
        String::new(),
    ]
    .join("\n")
}

pub fn render_standalone_worker_unit(
    exe: &str,
    config_path: &str,
    log_path: &str,
    env_path: &str,
) -> String {
    let dir = Path::new(config_path)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());

    [
        "[Unit]".to_owned(),
        "Description=Superaligned ACLP memory worker".to_owned(),
        String::new(),
        "[Service]".to_owned(),
        format!("ExecStart={} --config {}", quoted(exe), quoted(config_path)),
        format!("WorkingDirectory={}", bare(&dir)),
        format!("Environment={}", quoted(&format!("PATH={env_path}"))),
        "Restart=on-failure".to_owned(),
        "RestartSec=5".to_owned(),
        format!("StandardOutput=append:{}", bare(log_path)),
        format!("StandardError=append:{}", bare(log_path)),
        String::new(),
        "[Install]".to_owned(),
        "WantedBy=default.target".to_owned(),
        String::new(),
    ]
    .join("\n")
}

pub fn render_worker_unit(exe: &str, config_path: &str, log_path: &str, env_path: &str) -> String {
    let dir = Path::new(config_path)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());

    [
        "[Unit]".to_owned(),
        "Description=Superaligned ACLP memory worker".to_owned(),
        format!("After={UNIT}"),
        String::new(),
        "[Service]".to_owned(),
        format!("ExecStart={} --config {}", quoted(exe), quoted(config_path)),
        format!("WorkingDirectory={}", bare(&dir)),
        format!("Environment={}", quoted(&format!("PATH={env_path}"))),
        "Restart=on-failure".to_owned(),
        "RestartSec=5".to_owned(),
        format!("StandardOutput=append:{}", bare(log_path)),
        format!("StandardError=append:{}", bare(log_path)),
        String::new(),
        "[Install]".to_owned(),
        "WantedBy=default.target".to_owned(),
        String::new(),
    ]
    .join("\n")
}

fn systemctl<O: Ops>(c: &Linux<'_, O>, args: &[&str]) -> Exec {
    let mut full = vec!["--user"];

    full.extend_from_slice(args);
    (c.run)("systemctl", &full)
}

fn failed(what: &str, e: &Exec) -> String {
    format!("systemctl --user {what} failed: {}", e.stderr.trim())
}

fn linger_note<O: Ops>(c: &Linux<'_, O>) -> Option<String> {
    let shown = (c.run)(
        "loginctl",
        &["show-user", &c.user, "--property=Linger", "--value"],
    );
    if shown.status != Some(0) {
        return None;
    }
    (shown.stdout.trim() != "yes").then(|| {
        format!(
            "Superaligned starts when you log in; run `loginctl enable-linger {}` to start it at boot",
            c.user
        )
    })
}

fn listening(cfg: &Config) -> String {
    format!(
        "Superaligned listening on {}:{}",
        cfg.listen_address, cfg.listen_port
    )
}

async fn install<O: Ops>(cfg: &Config, config_path: &str, c: &Linux<'_, O>) -> CommandResult {
    let probe = systemctl(c, &["show-environment"]);
    if probe.status != Some(0) {
        return res(
            1,
            Vec::new(),
            vec![
                failed("show-environment", &probe),
                "no systemd user session here; keep `superaligned serve` and `superaligned-worker` running instead, then run `superaligned connect --all`"
                    .to_owned(),
            ],
        );
    }

    let target = absolute(config_path);
    let log_path = server_log_path(&c.home);
    let unit = c.unit_path();
    let unit_existed = Path::new(&unit).exists();

    for p in [&log_path, &unit] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }

    let legacy_unit = c.legacy_unit_path();
    if Path::new(&legacy_unit).exists() {
        let _ = systemctl(c, &["disable", "--now", LEGACY_UNIT]);
        let _ = std::fs::remove_file(&legacy_unit);
    }

    let body = render_unit(&c.exe, &target, &log_path, &c.env_path);

    if let Err(e) = crate::private_file::write_private(&unit, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }

    let wrote = vec![format!("wrote {unit}")];

    for step in [
        &["daemon-reload"][..],
        &["enable", UNIT],
        &["restart", UNIT],
    ] {
        let done = systemctl(c, step);

        if done.status != Some(0) {
            if !unit_existed {
                let _ = std::fs::remove_file(&unit);
            }
            return res(
                1,
                if unit_existed { wrote } else { Vec::new() },
                vec![failed(&step.join(" "), &done)],
            );
        }
    }

    let health = await_answer(cfg, c.ops, START_TIMEOUT_MS).await;

    let mut out = vec![
        format!("installed {UNIT}"),
        format!("unit: {unit}"),
        format!("log: {log_path}"),
    ];

    out.extend(linger_note(c));

    if health == Health::Answering {
        out.push(listening(cfg));
        if let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) {
            if let Err(e) = install_worker(cfg, &worker_exe, c, &mut out) {
                return res(
                    1,
                    out,
                    vec![format!(
                        "server is listening on {}:{}, but worker ({WORKER_UNIT}) failed to start: {e}; check {}",
                        cfg.listen_address,
                        cfg.listen_port,
                        worker_log_path(&c.home)
                    )],
                );
            }
        } else {
            let legacy_worker = c.legacy_worker_unit_path();
            if Path::new(&legacy_worker).exists() {
                let _ = systemctl(c, &["disable", "--now", LEGACY_WORKER_UNIT]);
                let _ = std::fs::remove_file(&legacy_worker);
                let _ = systemctl(c, &["daemon-reload"]);
            }
        }
        return res(0, out, Vec::new());
    }

    let msg = format!(
        "server ({UNIT}) is running but nothing answered on {}:{}; check {}",
        cfg.listen_address,
        cfg.listen_port,
        server_log_path(&c.home)
    );

    res(1, out, vec![msg])
}

fn install_worker<O: Ops>(
    cfg: &Config,
    worker_exe: &str,
    c: &Linux<'_, O>,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    let _ = init::ensure_worker_config(&c.home, listen_port, false)?;
    let worker_cfg = absolute(&worker_config_path(&c.home).to_string_lossy());
    let worker_log = worker_log_path(&c.home);
    let worker_unit = c.worker_unit_path();
    let worker_existed = Path::new(&worker_unit).exists();
    for p in [&worker_log, &worker_unit] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let legacy_worker = c.legacy_worker_unit_path();
    if Path::new(&legacy_worker).exists() {
        let _ = systemctl(c, &["disable", "--now", LEGACY_WORKER_UNIT]);
        let _ = std::fs::remove_file(&legacy_worker);
    }
    let body = render_worker_unit(worker_exe, &worker_cfg, &worker_log, &c.env_path);
    crate::private_file::write_private(&worker_unit, &body).map_err(|e| e.to_string())?;
    for step in [
        &["daemon-reload"][..],
        &["enable", WORKER_UNIT],
        &["restart", WORKER_UNIT],
    ] {
        let done = systemctl(c, step);
        if done.status != Some(0) {
            if !worker_existed {
                let _ = std::fs::remove_file(&worker_unit);
            }
            return Err(failed(&step.join(" "), &done));
        }
    }
    let aclp_port = read_worker_aclp_port(&c.home);
    out.push(format!("installed {WORKER_UNIT}"));
    out.push(format!("worker unit: {worker_unit}"));
    out.push(format!("worker config: {worker_cfg}"));
    out.push(format!("worker log: {worker_log}"));
    out.push(format!("worker port: {aclp_port}"));
    Ok(())
}

fn is_unit_missing_or_unloaded(exec: &Exec) -> bool {
    let combined = format!(
        "{}\n{}",
        exec.stderr.to_ascii_lowercase(),
        exec.stdout.to_ascii_lowercase()
    );
    (combined.contains("unit file") && combined.contains("does not exist"))
        || combined.contains("not loaded")
        || combined.contains("could not be found")
        || combined.contains("no such file")
}

fn uninstall<O: Ops>(c: &Linux<'_, O>) -> CommandResult {
    let legacy_unit = c.legacy_unit_path();
    let had_legacy = Path::new(&legacy_unit).exists();
    if had_legacy {
        let _ = systemctl(c, &["disable", "--now", LEGACY_UNIT]);
        let _ = std::fs::remove_file(&legacy_unit);
    }
    let unit = c.unit_path();
    let has_unit = Path::new(&unit).exists();
    let disabled = if has_unit {
        let d = systemctl(c, &["disable", "--now", UNIT]);
        let _ = std::fs::remove_file(&unit);
        Some(d)
    } else {
        None
    };

    let legacy_worker = c.legacy_worker_unit_path();
    let had_legacy_worker = Path::new(&legacy_worker).exists();
    if had_legacy_worker {
        let _ = systemctl(c, &["disable", "--now", LEGACY_WORKER_UNIT]);
        let _ = std::fs::remove_file(&legacy_worker);
    }
    let worker_unit = c.worker_unit_path();
    let has_worker = Path::new(&worker_unit).exists();
    let worker_disabled = if has_worker {
        let d = systemctl(c, &["disable", "--now", WORKER_UNIT]);
        let _ = std::fs::remove_file(&worker_unit);
        Some(d)
    } else {
        None
    };

    if has_unit || had_legacy || has_worker || had_legacy_worker {
        let _ = systemctl(c, &["daemon-reload"]);
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    if had_legacy {
        out.push(format!("removed {LEGACY_UNIT}"));
    }
    if let Some(d) = disabled {
        if d.status == Some(0) || is_unit_missing_or_unloaded(&d) {
            out.push(format!("removed {UNIT}"));
        } else {
            err.push(failed("disable", &d));
        }
        out.push(format!("unit: {unit} (deleted)"));
    }
    if had_legacy_worker {
        out.push(format!("removed {LEGACY_WORKER_UNIT}"));
    }
    if let Some(wd) = worker_disabled {
        if wd.status == Some(0) || is_unit_missing_or_unloaded(&wd) {
            out.push(format!("removed {WORKER_UNIT}"));
        } else {
            err.push(failed("disable", &wd));
        }
        out.push(format!("worker unit: {worker_unit} (deleted)"));
    }
    if out.is_empty() && err.is_empty() {
        out.push(format!("{UNIT} is not installed"));
    }
    res(u32::from(!err.is_empty()), out, err)
}

async fn start_or_restart<O: Ops>(
    cfg: &Config,
    config_path: &str,
    c: &Linux<'_, O>,
    action: &str,
    past: &str,
) -> CommandResult {
    if needs_server_migration(c) || needs_worker_migration(c) {
        return install(cfg, config_path, c).await;
    }
    let Some((unit_name, _)) = c.active_unit() else {
        let msg = format!("{UNIT} is not installed. Run `superaligned service install` first.");
        return res(1, Vec::new(), vec![msg]);
    };

    let done = systemctl(c, &[action, unit_name]);
    if done.status != Some(0) {
        return res(1, Vec::new(), vec![failed(action, &done)]);
    }

    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await != Health::Answering {
        let msg = format!(
            "server ({unit_name}) {past} but nothing answered on {}:{}; check {}",
            cfg.listen_address,
            cfg.listen_port,
            server_log_path(&c.home)
        );
        return res(1, vec![format!("{past} {unit_name}")], vec![msg]);
    }

    let mut out = vec![format!("{past} {unit_name}"), listening(cfg)];
    if let Some((w_unit, _)) = c.active_worker_unit() {
        let w_done = systemctl(c, &[action, w_unit]);
        if w_done.status != Some(0) {
            return res(
                1,
                out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({w_unit}) failed to {action}: {}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    failed(action, &w_done),
                    worker_log_path(&c.home)
                )],
            );
        }
        out.push(format!("{past} {w_unit}"));
    }
    res(0, out, Vec::new())
}

fn stop<O: Ops>(c: &Linux<'_, O>) -> CommandResult {
    let active_srv = c.active_unit();
    let active_wk = c.active_worker_unit();
    if active_srv.is_none() && active_wk.is_none() {
        let msg = format!("{UNIT} is not installed. Run `superaligned service install` first.");
        return res(1, Vec::new(), vec![msg]);
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    if let Some((w_unit, _)) = active_wk {
        let w_done = systemctl(c, &["stop", w_unit]);
        if w_done.status == Some(0) || is_unit_missing_or_unloaded(&w_done) {
            out.push(format!("stopped {w_unit}"));
        } else {
            err.push(failed("stop", &w_done));
        }
    }
    if let Some((unit_name, _)) = active_srv {
        let done = systemctl(c, &["stop", unit_name]);
        if done.status == Some(0) || is_unit_missing_or_unloaded(&done) {
            out.push(format!("stopped {unit_name}"));
        } else {
            err.push(failed("stop", &done));
        }
    }
    res(u32::from(!err.is_empty()), out, err)
}

pub fn restart_worker_only<O: Ops>(c: &Linux<'_, O>) -> Result<(), String> {
    if needs_worker_migration(c) {
        return Err(
            "legacy worker service requires migration; run `superaligned service install`"
                .to_owned(),
        );
    }
    let w_unit = c.active_worker_unit().map_or(WORKER_UNIT, |(u, _)| u);
    let w_done = systemctl(c, &["restart", w_unit]);
    if w_done.status == Some(0) {
        Ok(())
    } else {
        Err(failed("restart", &w_done))
    }
}

pub fn restart_server_only<O: Ops>(c: &Linux<'_, O>) -> Result<(), String> {
    if needs_server_migration(c) {
        return Err(
            "legacy server service requires migration; run `superaligned service install`"
                .to_owned(),
        );
    }
    let unit_name = c.active_unit().map_or(UNIT, |(u, _)| u);
    let done = systemctl(c, &["restart", unit_name]);
    if done.status == Some(0) {
        Ok(())
    } else {
        Err(failed("restart", &done))
    }
}

async fn append_worker_status<O: Ops>(c: &Linux<'_, O>, out: &mut Vec<String>) -> Option<bool> {
    let (w_unit, _) = c.active_worker_unit()?;
    let port = read_worker_aclp_port(&c.home);
    let addr = read_worker_aclp_listen_address(&c.home);
    let active = systemctl(c, &["is-active", w_unit]);
    let state = active.stdout.trim().to_owned();
    let pid = systemctl(c, &["show", w_unit, "--property=MainPID", "--value"]);
    let pid = pid.stdout.trim().parse::<u64>().ok().filter(|p| *p > 0);
    let running = state == "active" || !c.ops.free(&addr, port).await;
    out.push(if running {
        format!("worker: {w_unit} is running (port {port})")
    } else {
        format!("worker: {w_unit} is not running (port {port})")
    });
    out.push(format!("worker state: {state}"));
    out.push(format!(
        "worker pid: {}",
        pid.map_or("none".to_owned(), |p| p.to_string())
    ));
    out.push(format!("worker log: {}", worker_log_path(&c.home)));
    Some(running)
}

async fn status<O: Ops>(cfg: &Config, c: &Linux<'_, O>) -> CommandResult {
    let Some((unit_name, _)) = c.active_unit() else {
        let unit = c.unit_path();
        let mut out = vec![format!("{UNIT} is not installed"), format!("unit: {unit}")];
        let _ = append_worker_status(c, &mut out).await;
        return res(1, out, Vec::new());
    };

    let active = systemctl(c, &["is-active", unit_name]);
    let state = active.stdout.trim().to_owned();

    let pid = systemctl(c, &["show", unit_name, "--property=MainPID", "--value"]);
    let pid = pid.stdout.trim().parse::<u64>().ok().filter(|p| *p > 0);
    let up = u16::try_from(cfg.listen_port).is_ok_and(|p| p > 0)
        && c.ops
            .probe(
                &cfg.listen_address,
                u16::try_from(cfg.listen_port).unwrap_or(0),
            )
            .await
            == Health::Answering;
    let headline = if up {
        format!("{unit_name} is running and answering")
    } else {
        format!("{unit_name} is not answering")
    };

    let mut out = vec![
        headline,
        format!("state: {state}"),
        format!("pid: {}", pid.map_or("none".to_owned(), |p| p.to_string())),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("log: {}", server_log_path(&c.home)),
    ];
    if up
        && let Ok(port) = u16::try_from(cfg.listen_port)
        && let Some(info) = c.ops.startup(&cfg.listen_address, port).await
    {
        out.extend(format_startup_lines(&info));
    }

    out.extend(linger_note(c));
    let worker_ok = append_worker_status(c, &mut out).await.unwrap_or(true);
    res(u32::from(!up || !worker_ok), out, Vec::new())
}

pub async fn doctor_report<O: Ops>(cfg: &Config, c: &Linux<'_, O>) -> (Vec<String>, Vec<String>) {
    let Some((unit_name, _)) = c.active_unit() else {
        return (Vec::new(), Vec::new());
    };
    let active = systemctl(c, &["is-active", unit_name]);
    let state = active.stdout.trim();
    if active.status != Some(0) || state != "active" {
        let detail = if state.is_empty() {
            format!(
                "service: {unit_name} is installed but not active, so agents get no memory; run `superaligned service install`"
            )
        } else {
            format!(
                "service: {unit_name} is installed but not active (state: {state}), so agents get no memory; run `superaligned service restart` and check {}",
                server_log_path(&c.home)
            )
        };
        return (Vec::new(), vec![detail]);
    }
    let Ok(port) = u16::try_from(cfg.listen_port) else {
        let mut out = vec![format!("service: {unit_name} is active")];
        if let Some(note) = linger_note(c) {
            out.push(format!("service: {note}"));
        }
        return (out, Vec::new());
    };
    let listening = !c.ops.free(&cfg.listen_address, port).await;
    let mut out = Vec::new();
    let mut err = Vec::new();
    if listening {
        out.push(format!(
            "service: {unit_name} is active and listening for agents on {}:{port}",
            cfg.listen_address
        ));
    } else {
        err.push(format!(
            "service: {unit_name} is active but nothing listens for agents on {}:{port}; run `superaligned service restart` and check {}",
            cfg.listen_address,
            server_log_path(&c.home)
        ));
    }
    if let Some(note) = linger_note(c) {
        out.push(format!("service: {note}"));
    }
    (out, err)
}

fn current_user(sys: &Sys) -> String {
    sys.env
        .get("USER")
        .cloned()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| exec("id", &["-un"]).stdout.trim().to_owned())
}

pub fn real_ctx(sys: &Sys) -> Linux<'static, RealOps> {
    real_ctx_for(sys, crate::install_paths::hook_binary_path())
}

pub fn real_ctx_for(sys: &Sys, exe: String) -> Linux<'static, RealOps> {
    let env_path = crate::platform::service_path(&sys.home, &exe, &sys.env);
    Linux {
        home: sys.home.clone(),
        xdg_config_home: env_value(&sys.env, "XDG_CONFIG_HOME"),
        user: current_user(sys),
        exe,
        env_path,
        run: &exec,
        ops: &RealOps,
    }
}

async fn install_cloud_worker<O: Ops>(server_url: &str, c: &Linux<'_, O>) -> CommandResult {
    let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) else {
        return res(
            1,
            Vec::new(),
            vec!["could not find superaligned-worker binary on PATH".to_owned()],
        );
    };
    let probe = systemctl(c, &["show-environment"]);
    if probe.status != Some(0) {
        return res(
            1,
            Vec::new(),
            vec![
                failed("show-environment", &probe),
                "no systemd user session here; keep `superaligned-worker` running instead"
                    .to_owned(),
            ],
        );
    }
    if let Some(conflict) = port_conflict(&c.home, detect_loaded(c).1, c.ops).await {
        return conflict;
    }
    if let Err(e) = init::ensure_cloud_worker_config_with(
        &c.home,
        server_url,
        &init::WorkerProviderChoice::Passthrough,
        false,
    ) {
        return res(1, Vec::new(), vec![e]);
    }
    let worker_cfg = absolute(&worker_config_path(&c.home).to_string_lossy());
    let worker_log = worker_log_path(&c.home);
    let worker_unit = c.worker_unit_path();
    let worker_existed = Path::new(&worker_unit).exists();
    for p in [&worker_log, &worker_unit] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let legacy_worker = c.legacy_worker_unit_path();
    if Path::new(&legacy_worker).exists() {
        let _ = systemctl(c, &["disable", "--now", LEGACY_WORKER_UNIT]);
        let _ = std::fs::remove_file(&legacy_worker);
    }
    let body = render_standalone_worker_unit(&worker_exe, &worker_cfg, &worker_log, &c.env_path);
    if let Err(e) = crate::private_file::write_private(&worker_unit, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }
    for step in [
        &["daemon-reload"][..],
        &["enable", WORKER_UNIT],
        &["restart", WORKER_UNIT],
    ] {
        let done = systemctl(c, step);
        if done.status != Some(0) {
            if !worker_existed {
                let _ = std::fs::remove_file(&worker_unit);
            }
            return res(1, Vec::new(), vec![failed(&step.join(" "), &done)]);
        }
    }
    let aclp_port = read_worker_aclp_port(&c.home);
    let mut out = vec![
        format!("installed {WORKER_UNIT}"),
        format!("worker unit: {worker_unit}"),
        format!("worker config: {worker_cfg}"),
        format!("worker log: {worker_log}"),
        format!("worker port: {aclp_port}"),
    ];
    out.extend(linger_note(c));
    res(0, out, Vec::new())
}

async fn start_or_restart_cloud_worker<O: Ops>(
    server_url: &str,
    c: &Linux<'_, O>,
    action: &str,
    past: &str,
) -> CommandResult {
    if needs_worker_migration(c) {
        return install_cloud_worker(server_url, c).await;
    }
    let Some((w_unit, _)) = c.active_worker_unit() else {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{WORKER_UNIT} is not installed. Run `superaligned service install` first."
            )],
        );
    };
    let done = systemctl(c, &[action, w_unit]);
    if done.status != Some(0) {
        return res(
            1,
            Vec::new(),
            vec![failed(&format!("{action} {w_unit}"), &done)],
        );
    }
    res(0, vec![format!("{past} {w_unit}")], Vec::new())
}

pub async fn run_cloud_worker<O: Ops>(
    sub: Option<&str>,
    server_url: &str,
    c: &Linux<'_, O>,
) -> CommandResult {
    match sub {
        Some("install") => install_cloud_worker(server_url, c).await,
        Some("uninstall") => {
            let legacy_worker = c.legacy_worker_unit_path();
            let had_legacy_worker = Path::new(&legacy_worker).exists();
            if had_legacy_worker {
                let _ = systemctl(c, &["disable", "--now", LEGACY_WORKER_UNIT]);
                let _ = std::fs::remove_file(&legacy_worker);
            }
            let worker_unit = c.worker_unit_path();
            let has_worker = Path::new(&worker_unit).exists();
            let disabled = if has_worker {
                let d = systemctl(c, &["disable", "--now", WORKER_UNIT]);
                let _ = std::fs::remove_file(&worker_unit);
                Some(d)
            } else {
                None
            };
            if has_worker || had_legacy_worker {
                let _ = systemctl(c, &["daemon-reload"]);
            }
            let mut out = Vec::new();
            let mut err = Vec::new();
            if had_legacy_worker {
                out.push(format!("removed {LEGACY_WORKER_UNIT}"));
            }
            if let Some(d) = disabled {
                if d.status == Some(0) || is_unit_missing_or_unloaded(&d) {
                    out.push(format!("removed {WORKER_UNIT}"));
                } else {
                    err.push(failed(&format!("disable --now {WORKER_UNIT}"), &d));
                }
                out.push(format!("worker unit: {worker_unit} (deleted)"));
            }
            if out.is_empty() && err.is_empty() {
                out.push(format!("{WORKER_UNIT} is not installed"));
            }
            res(u32::from(!err.is_empty()), out, err)
        }
        Some("start") => start_or_restart_cloud_worker(server_url, c, "start", "started").await,
        Some("stop") => {
            let Some((w_unit, _)) = c.active_worker_unit() else {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "{WORKER_UNIT} is not installed. Run `superaligned service install` first."
                    )],
                );
            };
            let done = systemctl(c, &["stop", w_unit]);
            if done.status != Some(0) && !is_unit_missing_or_unloaded(&done) {
                return res(
                    1,
                    Vec::new(),
                    vec![failed(&format!("stop {w_unit}"), &done)],
                );
            }
            res(0, vec![format!("stopped {w_unit}")], Vec::new())
        }
        Some("restart") => {
            start_or_restart_cloud_worker(server_url, c, "restart", "restarted").await
        }
        Some("status") => {
            let mut out = Vec::new();
            let worker_ok = append_worker_status(c, &mut out).await.unwrap_or_else(|| {
                out.push(format!(
                    "worker: {WORKER_UNIT} is not installed (run `superaligned service install`)"
                ));
                false
            });
            res(u32::from(!worker_ok), out, Vec::new())
        }
        _ => res(
            1,
            Vec::new(),
            vec![format!("unknown service command: {}", sub.unwrap_or(""))],
        ),
    }
}

pub async fn run<O: Ops>(
    cfg: &Config,
    sub: Option<&str>,
    config_path: &str,
    c: &Linux<'_, O>,
) -> Option<CommandResult> {
    Some(match sub {
        Some("install") => install(cfg, config_path, c).await,
        Some("uninstall") => uninstall(c),
        Some("start") => start_or_restart(cfg, config_path, c, "start", "started").await,
        Some("stop") => stop(c),
        Some("restart") => start_or_restart(cfg, config_path, c, "restart", "restarted").await,
        Some("status") => status(cfg, c).await,
        _ => return None,
    })
}

pub fn exec(program: &str, args: &[&str]) -> Exec {
    if cfg!(test) {
        return Exec {
            status: None,
            stdout: String::new(),
            stderr: super::service::DISABLED_IN_TESTS.to_owned(),
        };
    }
    match crate::platform::command(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) => Exec {
            status: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        },
        Err(e) => Exec {
            status: None,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_serve_with_restart_and_escapes_systemd_syntax() {
        let unit = render_unit(
            "/opt/my memory/memory",
            "/etc/a\"b/100%.json",
            "/var/log/m.log",
            "/usr/bin:/bin",
        );

        assert!(unit.contains(
            r#"ExecStart="/opt/my memory/memory" serve --config "/etc/a\"b/100%%.json""#
        ));
        assert!(unit.contains("WorkingDirectory=/etc/a\"b"));
        assert!(unit.contains(r#"Environment="PATH=/usr/bin:/bin""#));
        assert!(unit.contains("Restart=on-failure\nRestartSec=5"));
        assert!(unit.contains("StandardOutput=append:/var/log/m.log"));
        assert!(unit.contains("[Install]\nWantedBy=default.target"));
        assert_eq!(
            unit_path("/home/x").replace('\\', "/"),
            "/home/x/.config/systemd/user/superaligned.service"
        );
    }

    struct Quiet;

    impl Ops for Quiet {
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            Health::Answering
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            true
        }
        fn now(&self) -> f64 {
            0.0
        }
        async fn wait(&self, _ms: u64) {}
    }

    #[test]
    fn the_config_path_is_read_back_from_the_unit() {
        let unit = render_unit(
            "/opt/my bin/superaligned",
            "/etc/a\"b/100% x.toml",
            "/tmp/s.log",
            "/usr/bin",
        );
        assert_eq!(
            unit_config_path(&unit).as_deref(),
            Some("/etc/a\"b/100% x.toml")
        );
        assert_eq!(
            unit_config_path("[Service]\nExecStart=/opt/bin/superaligned serve\n"),
            None
        );
        assert_eq!(
            unit_config_path("[Service]\nExecStart=/x serve --config /a.toml\nExecStart=/x serve --config /b.toml\n").as_deref(),
            Some("/b.toml")
        );
    }

    #[tokio::test]
    async fn install_without_linger_says_the_service_starts_at_login() {
        let home = std::env::temp_dir().join(format!("superaligned-unit-{}", uuid::Uuid::new_v4()));
        let home = home.to_string_lossy().into_owned();
        let raw = superaligned_engine::core::toml_json::parse(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let cfg = superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()));
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            Exec {
                status: Some(0),
                stdout: "no".to_owned(),
                stderr: String::new(),
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };
        let r = super::run(&cfg, Some("install"), "/x.toml", &c).await;
        let r = r.unwrap_or_else(|| panic!("install is a known command"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user enable superaligned.service"),
            "{calls:?}"
        );
        assert!(
            r.out
                .iter()
                .any(|l| l.contains("starts when you log in") && l.contains("enable-linger rob")),
            "{:?}",
            r.out
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn worker_unit_runs_superaligned_worker_after_superaligned_service() {
        let unit = render_worker_unit(
            "/opt/bin/superaligned-worker",
            "/home/x/.superaligned/worker.toml",
            "/home/x/.superaligned/logs/worker.log",
            "/usr/bin:/bin",
        );
        assert!(unit.contains("After=superaligned.service"));
        assert!(unit.contains(
            r#"ExecStart="/opt/bin/superaligned-worker" --config "/home/x/.superaligned/worker.toml""#
        ));
        assert!(unit.contains("StandardOutput=append:/home/x/.superaligned/logs/worker.log"));
        assert_eq!(
            worker_unit_path("/home/x").replace('\\', "/"),
            "/home/x/.config/systemd/user/superaligned-worker.service"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unified_systemd_manages_worker_install_status_restart_and_uninstall() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("superaligned-unit-w-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let home = root.to_string_lossy().into_owned();
        let raw = superaligned_engine::core::toml_json::parse(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let cfg = superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()));
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            let stdout = if p == "systemctl" && a.get(1) == Some(&"is-active") {
                "active\n".to_owned()
            } else if p == "systemctl" && a.get(1) == Some(&"show") {
                "4321\n".to_owned()
            } else {
                "yes\n".to_owned()
            };
            Exec {
                status: Some(0),
                stdout,
                stderr: String::new(),
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };

        let inst = super::run(&cfg, Some("install"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(Path::new(&unit_path(&home)).exists());
        assert!(Path::new(&worker_unit_path(&home)).exists());
        assert!(worker_config_path(&home).exists());
        assert!(
            inst.out
                .iter()
                .any(|l| l == &format!("installed {WORKER_UNIT}"))
        );

        let st = super::run(&cfg, Some("status"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("status"));
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        let st_text = st.out.join("\n");
        assert!(
            st_text.contains("worker: superaligned-worker.service is running (port 8788)"),
            "{st_text}"
        );

        let rst = super::run(&cfg, Some("restart"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("restart"));
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(
            rst.out
                .iter()
                .any(|l| l == &format!("restarted {WORKER_UNIT}"))
        );

        let uninst = super::run(&cfg, Some("uninstall"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("uninstall"));
        assert_eq!(uninst.exit_code, 0, "{:?}", uninst.err);
        assert!(!Path::new(&unit_path(&home)).exists());
        assert!(!Path::new(&worker_unit_path(&home)).exists());
        assert!(
            uninst
                .out
                .iter()
                .any(|l| l == &format!("removed {WORKER_UNIT}"))
        );

        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user enable superaligned-worker.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user restart superaligned-worker.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user disable --now superaligned-worker.service")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    struct PortOps {
        listening: bool,
    }

    impl Ops for PortOps {
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            if self.listening {
                Health::Answering
            } else {
                Health::Silent
            }
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            !self.listening
        }
        fn now(&self) -> f64 {
            0.0
        }
        async fn wait(&self, _ms: u64) {}
    }

    fn test_cfg() -> Config {
        let raw = superaligned_engine::core::toml_json::parse(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[tokio::test]
    async fn doctor_is_silent_when_systemd_unit_is_not_installed() {
        let home =
            std::env::temp_dir().join(format!("superaligned-doc-none-{}", uuid::Uuid::new_v4()));
        let home_str = home.to_string_lossy().into_owned();
        let called = std::sync::atomic::AtomicBool::new(false);
        let fake = |_p: &str, _a: &[&str]| {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            Exec {
                status: Some(0),
                stdout: "active\n".to_owned(),
                stderr: String::new(),
            }
        };
        let ops = PortOps { listening: false };
        let c = Linux {
            home: home_str,
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &ops,
        };
        let (out, err) = doctor_report(&test_cfg(), &c).await;
        assert!(out.is_empty(), "{out:?}");
        assert!(err.is_empty(), "{err:?}");
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn doctor_reports_inactive_not_listening_and_active_systemd_unit() {
        let home =
            std::env::temp_dir().join(format!("superaligned-doc-unit-{}", uuid::Uuid::new_v4()));
        let home_str = home.to_string_lossy().into_owned();
        let unit = unit_path(&home_str);
        if let Some(parent) = Path::new(&unit).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&unit, "[Unit]\n").unwrap_or_else(|e| panic!("{e}"));
        let cfg = test_cfg();

        let inactive_run = |p: &str, a: &[&str]| {
            if p == "systemctl" && a == ["--user", "is-active", UNIT] {
                Exec {
                    status: Some(3),
                    stdout: "inactive\n".to_owned(),
                    stderr: String::new(),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: "yes\n".to_owned(),
                    stderr: String::new(),
                }
            }
        };
        let silent = PortOps { listening: false };
        let (out, err) = doctor_report(
            &cfg,
            &Linux {
                home: home_str.clone(),
                xdg_config_home: None,
                user: "rob".to_owned(),
                exe: "/opt/superaligned".to_owned(),
                env_path: "/usr/bin".to_owned(),
                run: &inactive_run,
                ops: &silent,
            },
        )
        .await;
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(err.len(), 1, "{err:?}");
        assert!(
            err[0].contains("installed but not active (state: inactive)"),
            "{err:?}"
        );

        let active_no_linger = |p: &str, a: &[&str]| {
            if p == "systemctl" && a == ["--user", "is-active", UNIT] {
                Exec {
                    status: Some(0),
                    stdout: "active\n".to_owned(),
                    stderr: String::new(),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: "no\n".to_owned(),
                    stderr: String::new(),
                }
            }
        };
        let (out, err) = doctor_report(
            &cfg,
            &Linux {
                home: home_str.clone(),
                xdg_config_home: None,
                user: "rob".to_owned(),
                exe: "/opt/superaligned".to_owned(),
                env_path: "/usr/bin".to_owned(),
                run: &active_no_linger,
                ops: &silent,
            },
        )
        .await;
        assert_eq!(err.len(), 1, "{err:?}");
        assert!(err[0].contains("nothing listens for agents"), "{err:?}");
        assert!(err[0].contains("superaligned service restart"), "{err:?}");
        assert!(
            out.iter().any(|l| l.contains("enable-linger rob")),
            "{out:?}"
        );

        let live = PortOps { listening: true };
        let (out, err) = doctor_report(
            &cfg,
            &Linux {
                home: home_str.clone(),
                xdg_config_home: None,
                user: "rob".to_owned(),
                exe: "/opt/superaligned".to_owned(),
                env_path: "/usr/bin".to_owned(),
                run: &active_no_linger,
                ops: &live,
            },
        )
        .await;
        assert!(err.is_empty(), "{err:?}");
        assert!(
            out[0].contains("superaligned.service is active and listening for agents"),
            "{out:?}"
        );
        assert!(
            out.iter().any(|l| l.contains("enable-linger rob")),
            "{out:?}"
        );

        let active_with_linger = |p: &str, a: &[&str]| {
            if p == "systemctl" && a == ["--user", "is-active", UNIT] {
                Exec {
                    status: Some(0),
                    stdout: "active\n".to_owned(),
                    stderr: String::new(),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: "yes\n".to_owned(),
                    stderr: String::new(),
                }
            }
        };
        let (out, err) = doctor_report(
            &cfg,
            &Linux {
                home: home_str.clone(),
                xdg_config_home: None,
                user: "rob".to_owned(),
                exe: "/opt/superaligned".to_owned(),
                env_path: "/usr/bin".to_owned(),
                run: &active_with_linger,
                ops: &live,
            },
        )
        .await;
        assert!(err.is_empty(), "{err:?}");
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(
            out[0].contains("superaligned.service is active and listening for agents"),
            "{out:?}"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn install_probes_systemctl_before_writing_and_honors_xdg_and_missing_loginctl() {
        let root =
            std::env::temp_dir().join(format!("superaligned-unit-probe-{}", uuid::Uuid::new_v4()));
        let home = root.join("home").to_string_lossy().into_owned();
        let xdg = root.join("xdg").to_string_lossy().into_owned();
        let mut env = Env::new();
        env.insert("XDG_CONFIG_HOME".to_owned(), xdg.clone());
        assert_eq!(
            unit_path_in(&home, &env),
            Path::new(&xdg)
                .join("systemd/user")
                .join(UNIT)
                .to_string_lossy()
        );

        let no_systemd = |_p: &str, _a: &[&str]| Exec {
            status: None,
            stdout: String::new(),
            stderr: "No such file or directory".to_owned(),
        };
        let c_missing = Linux {
            home: home.clone(),
            xdg_config_home: Some(xdg.clone()),
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &no_systemd,
            ops: &Quiet,
        };
        let failed = super::run(&test_cfg(), Some("install"), "/x.toml", &c_missing)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(failed.exit_code, 1);
        let hint = failed.err.join("\n");
        assert!(hint.contains("`superaligned serve` and `superaligned-worker`"));
        assert!(!Path::new(&unit_path_in(&home, &env)).exists());

        let fail_enable = |p: &str, a: &[&str]| {
            if p == "systemctl" && a.get(1) == Some(&"enable") {
                Exec {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "failed to enable".to_owned(),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                }
            }
        };
        let c_rollback = Linux {
            home: home.clone(),
            xdg_config_home: Some(xdg.clone()),
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fail_enable,
            ops: &Quiet,
        };
        let rolled = super::run(&test_cfg(), Some("install"), "/x.toml", &c_rollback)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(rolled.exit_code, 1);
        assert!(!Path::new(&unit_path_in(&home, &env)).exists());

        let no_loginctl = |p: &str, _a: &[&str]| {
            if p == "loginctl" {
                Exec {
                    status: None,
                    stdout: String::new(),
                    stderr: "not found".to_owned(),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                }
            }
        };
        let c_ok = Linux {
            home: home.clone(),
            xdg_config_home: Some(xdg.clone()),
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &no_loginctl,
            ops: &Quiet,
        };
        let ok = super::run(&test_cfg(), Some("install"), "/x.toml", &c_ok)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(ok.exit_code, 0, "{:?}", ok.err);
        assert!(Path::new(&unit_path_in(&home, &env)).exists());
        assert!(
            !ok.out.iter().any(|l| l.contains("enable-linger")),
            "{:?}",
            ok.out
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn uninstall_cleans_legacy_unit_without_failing_when_current_unit_is_absent() {
        let root =
            std::env::temp_dir().join(format!("superaligned-unit-legacy-{}", uuid::Uuid::new_v4()));
        let home = root.join("home").to_string_lossy().into_owned();
        let legacy = systemd_user_dir(&home, None)
            .join(LEGACY_UNIT)
            .to_string_lossy()
            .into_owned();
        if let Some(parent) = Path::new(&legacy).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&legacy, "[Unit]\n").unwrap_or_else(|e| panic!("{e}"));

        let fake = |_p: &str, a: &[&str]| {
            if a.contains(&UNIT) {
                Exec {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: format!("Unit file {UNIT} does not exist."),
                }
            } else {
                Exec {
                    status: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                }
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: "/opt/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };

        let res = super::run(&test_cfg(), Some("uninstall"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("uninstall"));
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(!Path::new(&legacy).exists());
        assert!(
            res.out.iter().any(|l| l.contains(LEGACY_UNIT)),
            "{:?}",
            res.out
        );

        let missing_unit = unit_path(&home);
        std::fs::write(&missing_unit, "[Unit]\n").unwrap_or_else(|e| panic!("{e}"));
        let unloaded = super::run(&test_cfg(), Some("uninstall"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("uninstall"));
        assert_eq!(unloaded.exit_code, 0, "{:?}", unloaded.err);
        assert!(!Path::new(&missing_unit).exists());

        let cloud_missing = run_cloud_worker(Some("uninstall"), "https://app.example", &c).await;
        assert_eq!(cloud_missing.exit_code, 0, "{:?}", cloud_missing.err);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn systemd_restart_migrates_legacy_units_and_legacy_binary_execstart() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("superaligned-unit-mig-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let home = root.to_string_lossy().into_owned();
        let unit_dir = systemd_user_dir(&home, None);
        std::fs::create_dir_all(&unit_dir).unwrap_or_else(|e| panic!("{e}"));
        let legacy_srv = unit_dir.join(LEGACY_UNIT);
        let legacy_worker = unit_dir.join(LEGACY_WORKER_UNIT);
        std::fs::write(
            &legacy_srv,
            "[Unit]\n[Service]\nExecStart=\"/old/bin/bfm\" serve --config \"/x.toml\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &legacy_worker,
            "[Unit]\n[Service]\nExecStart=/old/bin/bfm-worker --config /tmp/w.toml\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            Exec {
                status: Some(0),
                stdout: "yes\n".to_owned(),
                stderr: String::new(),
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };

        assert!(needs_server_migration(&c));
        assert!(needs_worker_migration(&c));
        assert!(restart_server_only(&c).is_err());
        assert!(restart_worker_only(&c).is_err());

        let rst = super::run(&test_cfg(), Some("restart"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("restart"));
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(!legacy_srv.exists());
        assert!(!legacy_worker.exists());
        assert!(Path::new(&unit_path(&home)).exists());
        assert!(Path::new(&worker_unit_path(&home)).exists());
        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user disable --now bfm.service"),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user disable --now bfm-worker.service"),
            "{calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|l| l == "systemctl --user restart bfm.service"),
            "{calls:?}"
        );

        let legacy_exec = render_unit(
            "/old/bin/bfm",
            "/x.toml",
            "/tmp/s.log",
            &format!("{home}/bin"),
        );
        std::fs::write(unit_path(&home), legacy_exec).unwrap_or_else(|e| panic!("{e}"));
        assert!(needs_server_migration(&c));

        let rst2 = super::run(&test_cfg(), Some("restart"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("restart"));
        assert_eq!(rst2.exit_code, 0, "{:?}", rst2.err);
        assert!(!needs_server_migration(&c));
        let updated_unit = std::fs::read_to_string(unit_path(&home)).unwrap_or_default();
        assert!(
            updated_unit.contains(&sa_exe.to_string_lossy().into_owned()),
            "{updated_unit}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cloud_worker_systemd_install_restart_and_detect_loaded_migrate_legacy_worker() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("superaligned-unit-cw-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let home = root.to_string_lossy().into_owned();
        let unit_dir = systemd_user_dir(&home, None);
        std::fs::create_dir_all(&unit_dir).unwrap_or_else(|e| panic!("{e}"));
        let legacy_worker = unit_dir.join(LEGACY_WORKER_UNIT);
        std::fs::write(
            &legacy_worker,
            "[Unit]\n[Service]\nExecStart=/old/bin/bfm-worker\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            if p == "systemctl" && a.get(1) == Some(&"is-active") {
                let unit_name = a.get(2).copied().unwrap_or("");
                let active = (unit_name == LEGACY_WORKER_UNIT && legacy_worker.exists())
                    || (unit_name == WORKER_UNIT && Path::new(&worker_unit_path(&home)).exists());
                return Exec {
                    status: Some(if active { 0 } else { 3 }),
                    stdout: if active {
                        "active\n".to_owned()
                    } else {
                        "inactive\n".to_owned()
                    },
                    stderr: String::new(),
                };
            }
            Exec {
                status: Some(0),
                stdout: "yes\n".to_owned(),
                stderr: String::new(),
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };

        assert_eq!(detect_loaded(&c), (false, true, true));

        let rst = run_cloud_worker(Some("restart"), "https://app.example", &c).await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(!legacy_worker.exists());
        assert!(Path::new(&worker_unit_path(&home)).exists());
        assert!(!Path::new(&unit_path(&home)).exists());
        assert_eq!(detect_loaded(&c), (false, true, false));

        std::fs::write(
            &legacy_worker,
            "[Unit]\n[Service]\nExecStart=/old/bin/bfm-worker\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let inst = run_cloud_worker(Some("install"), "https://app.example", &c).await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(!legacy_worker.exists());
        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user disable --now bfm-worker.service"),
            "{calls:?}"
        );
        assert!(
            !calls
                .iter()
                .any(|l| l == "systemctl --user restart bfm-worker.service"),
            "{calls:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cloud_worker_leaves_the_local_server_alone_and_never_fights_for_the_port() {
        const URL: &str = "https://app.example";
        let root =
            std::env::temp_dir().join(format!("superaligned-unit-cp-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        crate::platform::set_mode(&worker_exe, 0o755).unwrap_or_else(|e| panic!("{e}"));
        let home = root.to_string_lossy().into_owned();
        let server_unit = systemd_user_dir(&home, None).join(UNIT);
        let worker_unit = systemd_user_dir(&home, None).join(WORKER_UNIT);
        std::fs::create_dir_all(systemd_user_dir(&home, None)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &server_unit,
            "[Service]\nExecStart=/opt/superaligned serve\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            let is_down = a.get(1) == Some(&"is-active")
                && (a.get(2) != Some(&WORKER_UNIT) || !worker_unit.exists());
            Exec {
                status: Some(if is_down { 3 } else { 0 }),
                stdout: if is_down { "inactive\n" } else { "active\n" }.to_owned(),
                stderr: String::new(),
            }
        };
        let busy = PortOps { listening: true };
        let quiet = PortOps { listening: false };
        let ctx = |ops| Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: bin.join("superaligned").to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops,
        };

        let refused = run_cloud_worker(Some("install"), URL, &ctx(&busy)).await;
        assert_eq!(refused.exit_code, 1);
        assert!(refused.err[0].contains("127.0.0.1:8788"), "{refused:?}");
        assert!(refused.err[1].contains("desktop app"), "{refused:?}");
        assert!(!worker_unit.exists());
        let missing = run_cloud_worker(Some("status"), URL, &ctx(&quiet)).await;
        assert_eq!(missing.exit_code, 1);
        assert!(missing.out[0].contains("superaligned service install"));

        for (sub, ops) in [
            ("install", &quiet),
            ("install", &busy),
            ("status", &busy),
            ("restart", &busy),
            ("stop", &busy),
            ("start", &quiet),
        ] {
            let done = run_cloud_worker(Some(sub), URL, &ctx(ops)).await;
            assert_eq!(done.exit_code, 0, "{sub}: {done:?}");
            let unit = std::fs::read_to_string(&worker_unit).unwrap_or_default();
            assert!(!unit.contains(UNIT), "{unit}");
        }
        let cfg = std::fs::read_to_string(worker_config_path(&home)).unwrap_or_default();
        assert!(cfg.contains(URL), "{cfg}");
        let removed = run_cloud_worker(Some("uninstall"), URL, &ctx(&quiet)).await;
        assert_eq!(removed.exit_code, 0, "{removed:?}");
        assert!(!worker_unit.exists());

        assert_eq!(
            std::fs::read_to_string(&server_unit).ok().as_deref(),
            Some("[Service]\nExecStart=/opt/superaligned serve\n")
        );
        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        let touched = |l: &&String| l.ends_with(&format!(" {UNIT}")) && !l.contains("is-active");
        assert_eq!(calls.iter().find(touched), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn server_unit_pointing_at_legacy_home_config_needs_migration() {
        let root =
            std::env::temp_dir().join(format!("superaligned-unit-cfg-{}", uuid::Uuid::new_v4()));
        let home = root.to_string_lossy().into_owned();
        let state = superaligned_engine::core::compat::state_dir(&home);
        std::fs::create_dir_all(&state).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(systemd_user_dir(&home, None)).unwrap_or_else(|e| panic!("{e}"));
        let legacy = superaligned_engine::core::compat::legacy_home_config(&home);
        let unit = render_unit("/opt/bin/superaligned", &legacy, "/tmp/s.log", "/usr/bin");
        std::fs::write(unit_path(&home), unit).unwrap_or_else(|e| panic!("{e}"));
        let fake = |_: &str, _: &[&str]| Exec {
            status: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: "/opt/bin/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };

        assert!(needs_server_migration(&c));
        assert!(!needs_worker_migration(&c));
        assert!(restart_server_only(&c).is_err());

        std::fs::write(&legacy, "").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(superaligned_engine::core::compat::home_config(&home), "")
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!needs_server_migration(&c));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn systemd_install_and_restart_report_server_and_worker_failures_with_log_paths() {
        use std::os::unix::fs::PermissionsExt as _;

        struct SilentOps {
            clock: std::sync::atomic::AtomicU64,
        }
        impl Ops for SilentOps {
            async fn probe(&self, _a: &str, _p: u16) -> Health {
                Health::Silent
            }
            async fn free(&self, _a: &str, _p: u16) -> bool {
                true
            }
            fn now(&self) -> f64 {
                self.clock
                    .fetch_add(5_000, std::sync::atomic::Ordering::SeqCst) as f64
            }
            async fn wait(&self, _ms: u64) {}
        }

        let root = std::env::temp_dir().join(format!(
            "superaligned-systemd-decouple-{}",
            uuid::Uuid::new_v4()
        ));
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        let sa_exe = bin_dir.join("superaligned");
        let worker_exe = bin_dir.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let home = root.to_string_lossy().into_owned();
        let config_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(parent) = Path::new(&config_path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(
            &config_path,
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let raw = superaligned_engine::core::toml_json::parse(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = 8787\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let c_cfg = superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()));

        let ok_sys = |_: &str, _: &[&str]| Exec {
            status: Some(0),
            stdout: "yes\n".to_owned(),
            stderr: String::new(),
        };
        let silent = SilentOps {
            clock: std::sync::atomic::AtomicU64::new(0),
        };
        let silent_ctx = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &ok_sys,
            ops: &silent,
        };
        let srv_fail = install(&c_cfg, &config_path, &silent_ctx).await;
        assert_eq!(srv_fail.exit_code, 1);
        let srv_err = srv_fail.err.join("\n");
        assert!(srv_err.contains(UNIT), "{srv_err}");
        assert!(srv_err.contains(&server_log_path(&home)), "{srv_err}");

        let fail_worker = |p: &str, a: &[&str]| {
            if p == "systemctl" && a.contains(&WORKER_UNIT) && a.contains(&"restart") {
                return Exec {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "worker unit failed".to_owned(),
                };
            }
            Exec {
                status: Some(0),
                stdout: "yes\n".to_owned(),
                stderr: String::new(),
            }
        };
        let wk_ctx = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &fail_worker,
            ops: &Quiet,
        };
        let wk_fail = install(&c_cfg, &config_path, &wk_ctx).await;
        assert_eq!(wk_fail.exit_code, 1);
        assert!(
            wk_fail
                .out
                .iter()
                .any(|l| l.contains("Superaligned listening on")),
            "{:?}",
            wk_fail.out
        );
        let wk_err = wk_fail.err.join("\n");
        assert!(wk_err.contains("server is listening"), "{wk_err}");
        assert!(wk_err.contains(WORKER_UNIT), "{wk_err}");
        assert!(wk_err.contains(&worker_log_path(&home)), "{wk_err}");

        std::fs::write(
            worker_unit_path(&home),
            render_worker_unit(
                &worker_exe.to_string_lossy(),
                "/tmp/worker.toml",
                &worker_log_path(&home),
                "/usr/bin",
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let rst_fail =
            start_or_restart(&c_cfg, &config_path, &wk_ctx, "restart", "restarted").await;
        assert_eq!(rst_fail.exit_code, 1);
        let rst_err = rst_fail.err.join("\n");
        assert!(rst_err.contains("server is listening"), "{rst_err}");
        assert!(rst_err.contains(WORKER_UNIT), "{rst_err}");
        assert!(rst_err.contains(&worker_log_path(&home)), "{rst_err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn systemd_stop_and_start_manage_local_and_cloud_units() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("superaligned-unit-ss-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let home = root.to_string_lossy().into_owned();
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let fake = |p: &str, a: &[&str]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(format!("{p} {}", a.join(" ")));
            Exec {
                status: Some(0),
                stdout: "yes\n".to_owned(),
                stderr: String::new(),
            }
        };
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "rob".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin.to_string_lossy().into_owned(),
            run: &fake,
            ops: &Quiet,
        };
        let cfg = test_cfg();

        let inst = super::run(&cfg, Some("install"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);

        let stopped = super::run(&cfg, Some("stop"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("stop"));
        assert_eq!(stopped.exit_code, 0, "{:?}", stopped.err);
        assert!(Path::new(&unit_path(&home)).exists());
        assert!(Path::new(&worker_unit_path(&home)).exists());

        let started = super::run(&cfg, Some("start"), "/x.toml", &c)
            .await
            .unwrap_or_else(|| panic!("start"));
        assert_eq!(started.exit_code, 0, "{:?}", started.err);

        let cw_stop = run_cloud_worker(Some("stop"), "https://app.example", &c).await;
        assert_eq!(cw_stop.exit_code, 0, "{:?}", cw_stop.err);
        let cw_start = run_cloud_worker(Some("start"), "https://app.example", &c).await;
        assert_eq!(cw_start.exit_code, 0, "{:?}", cw_start.err);
        let cw_restart = run_cloud_worker(Some("restart"), "https://app.example", &c).await;
        assert_eq!(cw_restart.exit_code, 0, "{:?}", cw_restart.err);
        let cw_uninst = run_cloud_worker(Some("uninstall"), "https://app.example", &c).await;
        assert_eq!(cw_uninst.exit_code, 0, "{:?}", cw_uninst.err);
        let cw_restart_missing = run_cloud_worker(Some("restart"), "https://app.example", &c).await;
        assert_eq!(cw_restart_missing.exit_code, 1);
        assert!(
            cw_restart_missing
                .err
                .join("\n")
                .contains("is not installed"),
            "{:?}",
            cw_restart_missing.err
        );

        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user stop superaligned.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user stop superaligned-worker.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user start superaligned.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user start superaligned-worker.service")
        );
        assert!(
            calls
                .iter()
                .any(|l| l == "systemctl --user restart superaligned-worker.service")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exec_runs_nothing_under_test() {
        let marker =
            std::env::temp_dir().join(format!("superaligned-exec-{}", uuid::Uuid::new_v4()));
        let script = format!("touch '{}'", marker.display());

        let done = exec("sh", &["-c", &script]);

        assert_eq!(done.status, None);
        assert_eq!(done.stderr, super::super::service::DISABLED_IN_TESTS);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn status_prints_startup_state_and_phase_timings() {
        use crate::daemon::{StartupInfo, StartupPhase};

        struct StartupOps;
        impl Ops for StartupOps {
            async fn probe(&self, _: &str, _: u16) -> Health {
                Health::Answering
            }
            async fn free(&self, _: &str, _: u16) -> bool {
                false
            }
            fn now(&self) -> f64 {
                0.0
            }
            async fn wait(&self, _: u64) {}
            async fn startup(&self, _: &str, _: u16) -> Option<StartupInfo> {
                Some(StartupInfo {
                    state: "starting".to_owned(),
                    phases: vec![
                        StartupPhase {
                            name: "store open".to_owned(),
                            ms: 1200.0,
                        },
                        StartupPhase {
                            name: "listen".to_owned(),
                            ms: 50.0,
                        },
                        StartupPhase {
                            name: "ontology".to_owned(),
                            ms: 300.0,
                        },
                    ],
                    warming: vec!["default".to_owned()],
                    error: None,
                })
            }
        }

        let root =
            std::env::temp_dir().join(format!("superaligned-systemd-st-{}", uuid::Uuid::new_v4()));
        let home = root.to_string_lossy().into_owned();
        let unit = unit_path(&home);
        if let Some(parent) = Path::new(&unit).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&unit, "[Unit]\n");
        let run = |cmd: &str, args: &[&str]| {
            if cmd == "systemctl" && args.contains(&"is-active") {
                return Exec {
                    status: Some(0),
                    stdout: "active\n".to_owned(),
                    stderr: String::new(),
                };
            }
            if cmd == "systemctl" && args.contains(&"--property=MainPID") {
                return Exec {
                    status: Some(0),
                    stdout: "4242\n".to_owned(),
                    stderr: String::new(),
                };
            }
            Exec {
                status: Some(0),
                stdout: "yes\n".to_owned(),
                stderr: String::new(),
            }
        };
        let ops = StartupOps;
        let c = Linux {
            home: home.clone(),
            xdg_config_home: None,
            user: "alice".to_owned(),
            exe: "/usr/local/bin/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &run,
            ops: &ops,
        };
        let cfg =
            superaligned_engine::service::config::parse_config(&serde_json::json!({}), &Env::new())
                .unwrap_or_else(|e| panic!("{e:?}"));
        let st = super::status(&cfg, &c).await;
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        assert!(
            st.out.iter().any(|l| l == "startup: starting"),
            "{:?}",
            st.out
        );
        assert!(
            st.out.iter().any(|l| l == "  warming: default"),
            "{:?}",
            st.out
        );
        assert!(
            st.out.iter().any(|l| l == "  store open: 1.2s"),
            "{:?}",
            st.out
        );
        assert!(st.out.iter().any(|l| l == "  schema: 0.3s"), "{:?}", st.out);
        let _ = std::fs::remove_dir_all(&root);
    }
}
