use std::path::Path;

use bfm_service::config::Config;

use crate::args::{has, read_flag};
use crate::commands::service::{Exec, SvcCtx};
use crate::commands::systemd::Linux;
use crate::daemon::{Ops, RealOps};
use crate::harness::install::Run;
use crate::result::CommandResult;
use crate::server_guard::{Guard, busy, serve_lock_path};
use crate::sys::Sys;

mod agent;
mod data;
mod db;
mod desktop;
mod tools;

pub const USAGE: &str = "usage: bfm upgrade [--dry-run] [--no-backup] [--config <path>]";

pub struct Deps<'a, O: Ops> {
    pub ops: &'a O,
    pub launchctl: &'a (dyn Fn(&[String]) -> Exec + Sync),
    pub systemctl: &'a (dyn Fn(&str, &[&str]) -> Exec + Sync),
    pub aclp: Run<'a>,
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    pub exe: String,
    pub uid: String,
    pub user: String,
    pub mac: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plan,
    Apply,
}

pub struct Opts {
    pub dry: bool,
    pub no_backup: bool,
    pub config: Option<String>,
}

#[derive(Default)]
struct Report {
    out: Vec<String>,
    err: Vec<String>,
}

impl Report {
    fn take(&mut self, step: Result<Vec<String>, String>) {
        match step {
            Ok(lines) => self.out.extend(lines),
            Err(e) => self.err.push(e),
        }
    }
}

type Loaded = Option<(String, Config)>;

fn load(sys: &Sys, explicit: Option<&str>) -> Result<Loaded, String> {
    let try_path = |path: String, explicit: bool| match crate::dispatch::cli_config_for(
        &path, explicit, &sys.env, &sys.home,
    ) {
        Ok(cfg) => Ok(Some((path, cfg))),
        Err(e) if e.text().starts_with("config file not found") => Ok(None),
        Err(e) => Err(format!("config {path}: {}", e.text())),
    };
    if let Some(p) = explicit {
        return try_path(p.to_owned(), true);
    }
    let old = data::old_dir(&sys.home).to_string_lossy().into_owned();
    let old_path = format!("{old}/{}", bfm_core::compat::config_name_in(&old));
    let Ok(found) = bfm_service::config::read_config_path(&[], &sys.cwd, &sys.home) else {
        return try_path(old_path, false);
    };
    match try_path(found.clone(), false) {
        Ok(Some(c)) => Ok(Some(c)),
        Ok(None) => try_path(old_path, false),
        Err(e) if found != old_path && Path::new(&old_path).is_file() => {
            try_path(old_path, false).map_err(|_| e)
        }
        Err(e) => Err(e),
    }
}

fn guard_busy<O: Ops>(sys: &Sys, cfg: Option<&Config>, ops: &O) -> Option<String> {
    let none = || None;
    let dir = bfm_core::compat::state_dir(&sys.home);
    let g = Guard {
        locks: vec![serve_lock_path(&sys.home)],
        data_dirs: vec![cfg.map_or(dir, |c| c.data_dir.clone())],
        endpoints: cfg
            .map(|c| {
                vec![(
                    c.listen_address.clone(),
                    u16::try_from(c.listen_port).unwrap_or(0),
                )]
            })
            .unwrap_or_default(),
        launchd: &none,
    };
    busy(&g, ops).map(|b| b.message())
}

fn launchd_ctx<'a, O: Ops>(sys: &Sys, d: &'a Deps<'a, O>) -> SvcCtx<'a, O> {
    SvcCtx {
        home: sys.home.clone(),
        uid: d.uid.clone(),
        exe: d.exe.clone(),
        env_path: sys.env.get("PATH").cloned().unwrap_or_default(),
        run: d.launchctl,
        ops: d.ops,
    }
}

fn systemd_ctx<'a, O: Ops>(sys: &Sys, d: &'a Deps<'a, O>) -> Linux<'a, O> {
    Linux {
        home: sys.home.clone(),
        user: d.user.clone(),
        exe: d.exe.clone(),
        env_path: sys.env.get("PATH").cloned().unwrap_or_default(),
        run: d.systemctl,
        ops: d.ops,
    }
}

fn pending(home: &str) -> std::path::PathBuf {
    Path::new(home).join(".bfm-upgrade-agent")
}

fn describe_agent(home: &str, mac: bool) -> Vec<String> {
    if mac {
        agent::describe_launchd(home)
    } else {
        agent::describe_systemd(home)
    }
}

fn result(rep: Report) -> CommandResult {
    CommandResult {
        exit_code: u32::from(!rep.err.is_empty()),
        out: rep.out,
        err: rep.err,
        linger: false,
    }
}

fn db_opts<'a, O: Ops>(home: &'a str, o: &Opts, d: &Deps<'a, O>, apply: bool) -> db::Opts<'a> {
    db::Opts {
        home,
        apply,
        backup: !o.no_backup,
        free: d.free,
        now: crate::sys::now_ms(),
    }
}

pub async fn run_with<O: Ops>(sys: &Sys, o: &Opts, d: &Deps<'_, O>) -> CommandResult {
    let mut rep = Report::default();
    let loaded = match load(sys, o.config.as_deref()) {
        Ok(l) => l,
        Err(e) if o.dry => {
            rep.out.push(format!("db: {e}"));
            None
        }
        Err(e) => {
            rep.err.push(e);
            return result(rep);
        }
    };
    if o.dry {
        dry_run(sys, o, d, loaded, rep).await
    } else {
        apply(sys, o, d, loaded, rep).await
    }
}

async fn dry_run<O: Ops>(
    sys: &Sys,
    o: &Opts,
    d: &Deps<'_, O>,
    loaded: Loaded,
    mut rep: Report,
) -> CommandResult {
    let home = sys.home.as_str();
    rep.out
        .push("bfm upgrade (dry run, nothing is changed)".to_owned());
    rep.out.extend(data::describe(home));
    rep.out.extend(describe_agent(home, d.mac));
    match &loaded {
        Some((_, cfg)) => rep.take(db::run(cfg, &db_opts(home, o, d, false)).await),
        None => rep
            .out
            .push("db: no config found, the store is not inspected".to_owned()),
    }
    rep.take(tools::aclp(&sys.env, Mode::Plan, d.aclp));
    rep.take(tools::mcp(home, &d.exe, Mode::Plan));
    rep.out.extend(desktop::describe(home, d.mac));
    result(rep)
}

async fn apply<O: Ops>(
    sys: &Sys,
    o: &Opts,
    d: &Deps<'_, O>,
    loaded: Loaded,
    mut rep: Report,
) -> CommandResult {
    let home = sys.home.as_str();
    rep.out.push("bfm upgrade".to_owned());
    let dump = loaded
        .as_ref()
        .map_or(0, |(_, c)| data::dump_estimate(c, home, !o.no_backup));
    if let Err(e) = data::check_dump_space(home, dump, d.free) {
        rep.err.push(e);
        return result(rep);
    }
    let (lctx, sctx) = (launchd_ctx(sys, d), systemd_ctx(sys, d));
    let quiet = if d.mac {
        agent::quiesce(&lctx).await
    } else {
        agent::quiesce_unit(&sctx)
    };
    let was_running = match quiet {
        Ok(w) => w || pending(home).exists(),
        Err(e) => {
            rep.err.push(e);
            return result(rep);
        }
    };
    if was_running {
        let _ = std::fs::write(pending(home), "");
    }
    let resume = || {
        let _ = std::fs::remove_file(pending(home));
        if d.mac {
            agent::resume_launchd(&lctx);
        } else {
            agent::resume_unit(&sctx);
        }
    };
    if let Some(m) = guard_busy(sys, loaded.as_ref().map(|(_, c)| c), d.ops) {
        resume();
        rep.err.push(format!("the server is still running: {m}"));
        return result(rep);
    }
    let moved = match data::plan(home) {
        data::Plan::Refuse(e) => {
            rep.err.push(format!("data: refused: {e}"));
            false
        }
        _ => {
            let step = data::apply(home);
            let ok = step.is_ok();
            rep.take(step);
            ok
        }
    };
    let cfg = if moved {
        load(sys, o.config.as_deref()).ok().flatten().or(loaded)
    } else {
        loaded
    };
    match &cfg {
        Some((_, c)) => {
            let step = db::run(c, &db_opts(home, o, d, true)).await;
            let failed = step.is_err();
            rep.take(step);
            if failed {
                resume();
                return result(rep);
            }
        }
        None => rep
            .out
            .push("db: no config found, no store to migrate".to_owned()),
    }
    let old = data::old_dir(home).to_string_lossy().into_owned();
    let new = if data::plan(home) == data::Plan::Done {
        data::new_dir(home).to_string_lossy().into_owned()
    } else {
        old.clone()
    };
    let dirs = agent::Dirs {
        old: &old,
        new: &new,
        exe: &d.exe,
    };
    let finished = if d.mac {
        agent::finish(&lctx, &dirs, was_running).await
    } else {
        agent::finish_unit(&sctx, &dirs, was_running)
    };
    if finished.is_err() {
        resume();
    } else {
        let _ = std::fs::remove_file(pending(home));
    }
    rep.take(finished);
    rep.take(tools::aclp(&sys.env, Mode::Apply, d.aclp));
    rep.take(tools::mcp(home, &d.exe, Mode::Apply));
    let refused = desktop::refusals(home, d.mac);
    if refused.is_empty() {
        rep.take(desktop::apply(home, d.mac));
    } else {
        rep.err.extend(refused);
    }
    result(rep)
}

pub fn bfm_exe() -> String {
    agent::exe_for(
        &crate::install_paths::hook_binary_path(),
        &crate::install_paths::hook_binary_path(),
        &|p| Path::new(p).is_file(),
    )
}

pub async fn run_upgrade(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(vec![USAGE.to_owned()]);
    }
    let config = match read_flag(argv, "config") {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e, USAGE.to_owned()]),
    };
    if let Some(bad) = argv.iter().find(|a| {
        a.starts_with("--") && !matches!(a.as_str(), "--dry-run" | "--no-backup" | "--config")
    }) {
        return CommandResult::fail(vec![
            format!("unknown upgrade option: {bad}"),
            USAGE.to_owned(),
        ]);
    }
    let o = Opts {
        dry: has(argv, "--dry-run"),
        no_backup: has(argv, "--no-backup"),
        config,
    };
    let path = sys.env.get("PATH").cloned().unwrap_or_default();
    let aclp = |a: &[String]| crate::harness::install::run_command(a, &sys.home, &path);
    let user = sys
        .env
        .get("USER")
        .cloned()
        .filter(|u| !u.is_empty())
        .unwrap_or_default();
    let forced = sys
        .env
        .get("BFM_UPGRADE_FREE_BYTES")
        .and_then(|v| v.parse::<u64>().ok());
    let free = move |p: &Path| forced.or_else(|| data::free_bytes(p));
    let d = Deps {
        ops: &RealOps,
        launchctl: &crate::commands::service::launchctl,
        systemctl: &crate::commands::systemd::exec,
        aclp: &aclp,
        free: &free,
        exe: bfm_exe(),
        uid: crate::commands::service::current_uid(),
        user,
        mac: cfg!(target_os = "macos"),
    };
    run_with(sys, &o, &d).await
}

#[cfg(test)]
pub(crate) mod tests;
