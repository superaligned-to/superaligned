use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bfm_core::compat::Env;
use bfm_core::temporal::parse_instant;
use bfm_service::config::Config;
use serde_json::Value;

use super::inspect::{plist_matches, unit_matches};
use super::*;
use crate::commands::service::{BOOT_NOTE, LABEL, OLD_LABEL, Unit, render_plist};
use crate::commands::systemd::render_unit;

struct Fake {
    alive: Mutex<Option<String>>,
    health: Mutex<Health>,
    signals: Mutex<Vec<String>>,
    clock: Mutex<f64>,
    launched: Mutex<u32>,
    serve_locked: Mutex<bool>,
    service: Mutex<Option<ManagedService>>,
    restart_result: Mutex<Option<CommandResult>>,
    restarted_services: Mutex<u32>,
}

impl Fake {
    fn new() -> Self {
        Self {
            alive: Mutex::new(None),
            health: Mutex::new(Health::Silent),
            signals: Mutex::new(Vec::new()),
            clock: Mutex::new(1_000_000.0),
            launched: Mutex::new(0),
            serve_locked: Mutex::new(false),
            service: Mutex::new(None),
            restart_result: Mutex::new(None),
            restarted_services: Mutex::new(0),
        }
    }

    fn with_health(&self, h: Health) {
        if let Ok(mut guard) = self.health.lock() {
            *guard = h;
        }
    }

    fn with_serve_locked(&self, locked: bool) {
        if let Ok(mut guard) = self.serve_locked.lock() {
            *guard = locked;
        }
    }

    fn with_service(&self, svc: Option<ManagedService>) {
        if let Ok(mut guard) = self.service.lock() {
            *guard = svc;
        }
    }

    fn with_restart_result(&self, res: CommandResult) {
        if let Ok(mut guard) = self.restart_result.lock() {
            *guard = Some(res);
        }
    }

    fn launch_count(&self) -> u32 {
        self.launched.lock().map_or(0, |l| *l)
    }

    fn service_restart_count(&self) -> u32 {
        self.restarted_services.lock().map_or(0, |r| *r)
    }
}

impl Ops for Fake {
    fn identify(&self, _pid: u32) -> Option<String> {
        self.alive.lock().map(|a| a.clone()).unwrap_or(None)
    }

    fn signal(&self, _pid: u32, sig: &str) {
        if let Ok(mut s) = self.signals.lock() {
            s.push(sig.to_owned());
        }
        if sig == "TERM"
            && let Ok(mut a) = self.alive.lock()
        {
            *a = None;
        }
    }

    fn launch(&self, _args: &[String], _log: &str, _cwd: &str) -> Option<u32> {
        if let Ok(mut a) = self.alive.lock() {
            *a = Some("Mon Oct 19 memory serve".to_owned());
        }
        if let Ok(mut h) = self.health.lock() {
            *h = Health::Answering;
        }
        if let Ok(mut l) = self.launched.lock() {
            *l += 1;
        }
        Some(4242)
    }

    fn probe(&self, _a: &str, _p: u16) -> impl Future<Output = Health> + Send {
        let h = self.health.lock().map(|h| *h).unwrap_or(Health::Silent);
        async move { h }
    }

    async fn free(&self, _a: &str, _p: u16) -> bool {
        true
    }

    fn log_tail(&self, _l: &str) -> Vec<String> {
        Vec::new()
    }

    fn now(&self) -> f64 {
        self.clock.lock().map_or(0.0, |mut c| {
            *c += 50.0;
            *c
        })
    }

    async fn wait(&self, _ms: u64) {}

    fn serve_locked(&self, _home: &str) -> bool {
        self.serve_locked.lock().is_ok_and(|l| *l)
    }

    fn service_state(&self, _sys: &Sys, _config_path: &str) -> Option<ManagedService> {
        self.service.lock().map(|s| s.clone()).unwrap_or(None)
    }

    fn restart_service(
        &self,
        _cfg: &Config,
        _config_path: &str,
        _sys: &Sys,
        _svc: &ManagedService,
    ) -> impl Future<Output = Option<CommandResult>> + Send {
        if let Ok(mut count) = self.restarted_services.lock() {
            *count += 1;
        }
        let res = self
            .restart_result
            .lock()
            .map(|r| r.clone())
            .unwrap_or(None);
        async move { res }
    }
}

fn cfg(dir: &Path) -> Config {
    let raw = Value::Object(
        vec![
            (
                "data_dir".to_owned(),
                Value::String(dir.to_string_lossy().into_owned()),
            ),
            (
                "embedding_api_key".to_owned(),
                Value::String("sk".to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    );
    match bfm_service::config::parse_config(&raw, &Env::new(), "/h") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    }
}

fn sys_in(dir: &Path) -> Sys {
    Sys {
        home: dir.to_string_lossy().into_owned(),
        cwd: dir.to_string_lossy().into_owned(),
        env: Env::new(),
    }
}

fn tmp() -> PathBuf {
    let p = std::env::temp_dir().join(format!("nm-daemon-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&p);
    p
}

fn stale_record(pid: u32) -> ServerRecord {
    ServerRecord {
        pid,
        identity: "old".to_owned(),
        address: "127.0.0.1".to_owned(),
        port: 8787,
        log_path: "/tmp/x.log".to_owned(),
        config_path: "/tmp/c.json".to_owned(),
        started_at: "2026-01-01T00:00:00.000Z".to_owned(),
    }
}

#[tokio::test]
async fn start_records_the_process_and_stop_clears_it() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();
    let started = run_daemon_with(&c, "start", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(started.exit_code, 0, "{:?}", started.err);
    assert!(started.out[0].contains("(pid 4242)"));
    assert_eq!(read_server_record(&c.data_dir).map(|r| r.pid), Some(4242));
    let again = run_daemon_with(&c, "start", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(again.exit_code, 1);
    assert!(again.err[0].contains("already running (pid 4242)"));
    let status = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(status.exit_code, 0);
    assert!(status.out[0].contains("running and answering"));
    let stopped = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stopped.out, vec!["stopped BFM (pid 4242)".to_owned()]);
    assert!(read_server_record(&c.data_dir).is_none());
    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn a_stale_record_is_reported_and_replaced_on_start() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();
    let stale = stale_record(99);
    assert!(write_server_record(&c.data_dir, &stale).is_ok());
    let status = run_daemon_with(&c, "status", "/tmp/c.json", &sys, &ops).await;
    assert_eq!(status.exit_code, 1);
    assert!(status.out[0].contains("no such process exists"));
    let started = run_daemon_with(&c, "start", "/tmp/c.json", &sys, &ops).await;
    assert_eq!(started.exit_code, 0);
    assert!(started.out[0].contains("no such process exists"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn uptime_shows_the_two_largest_units() {
    let at = "2026-01-01T00:00:00.000Z";
    let t0 = parse_instant(at).unwrap_or(0.0);
    assert_eq!(uptime_of(at, t0 + 93_784_000.0), "1d 2h");
    assert_eq!(uptime_of(at, t0 + 400.0), "0s");
    assert_eq!(uptime_of(at, t0 - 1.0), "unknown");
    assert_eq!(uptime_of("junk", t0), "unknown");
}

#[tokio::test]
async fn status_reports_launchd_service_across_domains_and_health() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();

    ops.with_service(Some(ManagedService::Launchd {
        domain: "gui/501".to_owned(),
        label: LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: Some(7123),
    }));
    ops.with_health(Health::Answering);
    let up = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(up.exit_code, 0);
    let joined = up.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(
        joined.contains("mode: service (launchd gui/501)"),
        "{joined}"
    );
    assert!(joined.contains(&format!("service: {LABEL}")), "{joined}");
    assert!(joined.contains("pid: 7123"), "{joined}");
    assert!(joined.contains("address: 127.0.0.1:8787"), "{joined}");
    assert!(!joined.contains(BOOT_NOTE), "{joined}");

    ops.with_health(Health::Silent);
    let down = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(down.exit_code, 1);
    assert!(down.out[0].contains("loaded as a service but not answering"));

    ops.with_service(Some(ManagedService::Launchd {
        domain: "user/501".to_owned(),
        label: OLD_LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: None,
    }));
    ops.with_health(Health::Answering);
    let user_up = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(user_up.exit_code, 0);
    let joined = user_up.out.join("\n");
    assert!(joined.contains(OLD_LABEL), "{joined}");
    assert!(joined.contains("pid: none"), "{joined}");
    assert!(joined.contains(BOOT_NOTE), "{joined}");

    ops.with_service(Some(ManagedService::Launchd {
        domain: "system".to_owned(),
        label: LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: Some(88),
    }));
    let sys_up = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(sys_up.exit_code, 0);
    assert!(sys_up.out.join("\n").contains("launchd system"));

    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn status_reports_systemd_service_answering_and_silent() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();

    ops.with_service(Some(ManagedService::Systemd {
        unit: "bfm.service".to_owned(),
        active: "active".to_owned(),
        pid: Some(4321),
    }));
    ops.with_health(Health::Answering);
    let up = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(up.exit_code, 0);
    let joined = up.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(joined.contains("mode: service (systemd user)"), "{joined}");
    assert!(joined.contains("service: bfm.service"), "{joined}");
    assert!(joined.contains("state: active"), "{joined}");
    assert!(joined.contains("pid: 4321"), "{joined}");

    ops.with_health(Health::Silent);
    let down = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(down.exit_code, 1);
    assert!(down.out[0].contains("installed as a service but not answering"));

    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn status_reports_foreground_serve_external_and_foreign_listeners() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();

    ops.with_serve_locked(true);
    ops.with_health(Health::Answering);
    let fg = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(fg.exit_code, 0);
    let joined = fg.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(joined.contains("mode: foreground (serve)"), "{joined}");
    assert!(joined.contains("lock:"), "{joined}");

    ops.with_health(Health::Silent);
    let fg_silent = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(fg_silent.exit_code, 1);
    let joined = fg_silent.out.join("\n");
    assert!(joined.contains("BFM is not answering"), "{joined}");
    assert!(joined.contains("serve.lock held"), "{joined}");
    assert!(!joined.contains("foreground"), "{joined}");

    ops.with_health(Health::Foreign);
    let locked_foreign = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(locked_foreign.exit_code, 1);
    let joined = locked_foreign.out.join("\n");
    assert!(joined.contains("BFM is not running"), "{joined}");
    assert!(joined.contains("did not identify as BFM"), "{joined}");

    ops.with_serve_locked(false);
    ops.with_health(Health::Answering);
    let ext = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(ext.exit_code, 0);
    let joined = ext.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(joined.contains("mode: external"), "{joined}");

    ops.with_health(Health::Foreign);
    let foreign = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(foreign.exit_code, 1);
    let joined = foreign.out.join("\n");
    assert!(joined.contains("BFM is not running"), "{joined}");
    assert!(joined.contains("did not identify as BFM"), "{joined}");

    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn stale_record_with_live_service_or_serve_still_reports_running() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();

    assert!(write_server_record(&c.data_dir, &stale_record(99)).is_ok());
    ops.with_service(Some(ManagedService::Launchd {
        domain: "gui/501".to_owned(),
        label: LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: Some(500),
    }));
    ops.with_health(Health::Answering);
    let svc_status = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(svc_status.exit_code, 0);
    let joined = svc_status.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(joined.contains("no such process exists"), "{joined}");
    assert!(read_server_record(&c.data_dir).is_some());

    ops.with_service(None);
    ops.with_serve_locked(true);
    if let Ok(mut alive) = ops.alive.lock() {
        *alive = Some("other process".to_owned());
    }
    let fg_status = run_daemon_with(&c, "status", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(fg_status.exit_code, 0);
    let joined = fg_status.out.join("\n");
    assert!(joined.contains("BFM is running and answering"), "{joined}");
    assert!(joined.contains("pid was recycled"), "{joined}");

    let fg_stop = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(fg_stop.exit_code, 1);
    assert!(read_server_record(&c.data_dir).is_none());

    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn stop_restart_and_start_handle_service_foreground_external_and_foreign() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);
    let ops = Fake::new();

    ops.with_service(Some(ManagedService::Launchd {
        domain: "gui/501".to_owned(),
        label: LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: Some(777),
    }));
    ops.with_restart_result(CommandResult::ok(vec![format!("restarted {LABEL}")]));

    let stop_gui = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stop_gui.exit_code, 1);
    assert!(stop_gui.err.join("\n").contains("bfm service uninstall"));
    assert!(!stop_gui.err.join("\n").contains("sudo bfm service"));

    let restart_gui = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_gui.exit_code, 0);
    assert_eq!(ops.service_restart_count(), 1);
    assert!(restart_gui.out[0].contains("restarted"));

    let start_gui = run_daemon_with(&c, "start", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(start_gui.exit_code, 1);
    assert!(start_gui.err.join("\n").contains("bfm service restart"));
    assert_eq!(ops.launch_count(), 0);

    ops.with_service(Some(ManagedService::Launchd {
        domain: "system".to_owned(),
        label: LABEL.to_owned(),
        state: Some("running".to_owned()),
        pid: Some(778),
    }));
    ops.with_restart_result(CommandResult::fail(vec![format!(
        "{LABEL} runs as a system daemon; run `sudo bfm service restart`"
    )]));
    let stop_sys = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stop_sys.exit_code, 1);
    assert!(
        stop_sys
            .err
            .join("\n")
            .contains("sudo bfm service uninstall")
    );
    let restart_sys = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_sys.exit_code, 1);
    assert!(
        restart_sys
            .err
            .join("\n")
            .contains("sudo bfm service restart")
    );
    let start_sys = run_daemon_with(&c, "start", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(start_sys.exit_code, 1);
    assert!(
        start_sys
            .err
            .join("\n")
            .contains("sudo bfm service restart")
    );

    ops.with_service(Some(ManagedService::Systemd {
        unit: "bfm.service".to_owned(),
        active: "active".to_owned(),
        pid: Some(901),
    }));
    ops.with_restart_result(CommandResult::ok(vec!["restarted bfm.service".to_owned()]));
    let stop_sd = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stop_sd.exit_code, 1);
    assert!(stop_sd.err.join("\n").contains("systemd (bfm.service)"));
    let restart_sd = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_sd.exit_code, 0);
    assert_eq!(ops.service_restart_count(), 3);

    ops.with_service(None);
    ops.with_serve_locked(true);
    ops.with_health(Health::Answering);
    for cmd in ["stop", "restart", "start"] {
        let res = run_daemon_with(&c, cmd, "/tmp/bfm.toml", &sys, &ops).await;
        assert_eq!(res.exit_code, 1, "{cmd}");
        assert!(
            res.err.join("\n").contains("Ctrl-C"),
            "{cmd}: {:?}",
            res.err
        );
    }
    assert_eq!(ops.launch_count(), 0);

    ops.with_serve_locked(false);
    for cmd in ["stop", "restart", "start"] {
        let res = run_daemon_with(&c, cmd, "/tmp/bfm.toml", &sys, &ops).await;
        assert_eq!(res.exit_code, 1, "{cmd}");
        assert!(
            res.err.join("\n").contains("answering on 127.0.0.1:8787"),
            "{cmd}: {:?}",
            res.err
        );
    }
    assert_eq!(ops.launch_count(), 0);

    ops.with_health(Health::Foreign);
    let start_foreign = run_daemon_with(&c, "start", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(start_foreign.exit_code, 1);
    assert!(
        start_foreign
            .err
            .join("\n")
            .contains("did not identify as BFM")
    );
    let restart_foreign = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_foreign.exit_code, 1);
    assert!(
        restart_foreign
            .err
            .join("\n")
            .contains("did not identify as BFM")
    );
    assert_eq!(ops.launch_count(), 0);

    let _ = std::fs::remove_dir_all(&d);
}

#[tokio::test]
async fn stop_and_restart_succeed_when_another_config_holds_serve_lock() {
    let d = tmp();
    let c = cfg(&d);
    let sys = sys_in(&d);

    let ops = Fake::new();
    ops.with_serve_locked(true);
    ops.with_health(Health::Silent);
    let stopped = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stopped.exit_code, 0, "{:?}", stopped.err);
    assert_eq!(stopped.out, vec!["BFM is not running".to_owned()]);

    let restarted = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restarted.exit_code, 0, "{:?}", restarted.err);
    assert_eq!(ops.launch_count(), 1);
    assert_eq!(read_server_record(&c.data_dir).map(|r| r.pid), Some(4242));
    assert!(
        restarted.out.join("\n").contains("BFM listening"),
        "{:?}",
        restarted.out
    );
    clear_server_record(&c.data_dir);

    let ops = Fake::new();
    ops.with_serve_locked(true);
    ops.with_health(Health::Silent);
    assert!(write_server_record(&c.data_dir, &stale_record(99)).is_ok());
    let stop_gone = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stop_gone.exit_code, 0, "{:?}", stop_gone.err);
    let joined = stop_gone.out.join("\n");
    assert!(joined.contains("no such process exists"), "{joined}");
    assert!(joined.contains("nothing to stop"), "{joined}");
    assert!(read_server_record(&c.data_dir).is_none());

    assert!(write_server_record(&c.data_dir, &stale_record(99)).is_ok());
    let restart_gone = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_gone.exit_code, 0, "{:?}", restart_gone.err);
    let joined = restart_gone.out.join("\n");
    assert!(joined.contains("no such process exists"), "{joined}");
    assert!(joined.contains("BFM listening"), "{joined}");
    assert_eq!(ops.launch_count(), 1);
    assert_eq!(read_server_record(&c.data_dir).map(|r| r.pid), Some(4242));
    clear_server_record(&c.data_dir);

    let ops = Fake::new();
    ops.with_serve_locked(true);
    ops.with_health(Health::Silent);
    if let Ok(mut alive) = ops.alive.lock() {
        *alive = Some("other process".to_owned());
    }
    assert!(write_server_record(&c.data_dir, &stale_record(99)).is_ok());
    let stop_recycled = run_daemon_with(&c, "stop", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(stop_recycled.exit_code, 0, "{:?}", stop_recycled.err);
    let joined = stop_recycled.out.join("\n");
    assert!(joined.contains("pid was recycled"), "{joined}");
    assert!(joined.contains("nothing to stop"), "{joined}");
    assert!(read_server_record(&c.data_dir).is_none());

    assert!(write_server_record(&c.data_dir, &stale_record(99)).is_ok());
    let restart_recycled = run_daemon_with(&c, "restart", "/tmp/bfm.toml", &sys, &ops).await;
    assert_eq!(restart_recycled.exit_code, 0, "{:?}", restart_recycled.err);
    let joined = restart_recycled.out.join("\n");
    assert!(joined.contains("pid was recycled"), "{joined}");
    assert!(joined.contains("BFM listening"), "{joined}");
    assert_eq!(ops.launch_count(), 1);
    assert_eq!(read_server_record(&c.data_dir).map(|r| r.pid), Some(4242));

    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn plist_and_unit_matching_checks_config_and_home() {
    let d = tmp();
    let cfg_path = d.join("bfm.toml");
    let other_path = d.join("other.toml");
    let home_cfg_dir = d.join(".bfm");
    let home_cfg_path = home_cfg_dir.join("bfm.toml");
    let _ = std::fs::create_dir_all(&home_cfg_dir);
    let _ = std::fs::write(&cfg_path, "");
    let _ = std::fs::write(&other_path, "");
    let _ = std::fs::write(&home_cfg_path, "");

    let home = d.to_string_lossy().into_owned();
    let cfg_str = cfg_path.to_string_lossy().into_owned();
    let other_str = other_path.to_string_lossy().into_owned();
    let home_cfg_str = home_cfg_path.to_string_lossy().into_owned();
    let plist = render_plist(&Unit {
        exe: "/opt/bfm",
        config: &cfg_str,
        log: "/tmp/bfm.log",
        path: "/usr/bin",
        home: &home,
        owner: None,
    });

    assert!(plist_matches(&plist, &home, &cfg_str, "/"));
    assert!(plist_matches(&plist, &home, "bfm.toml", &home));
    assert!(!plist_matches(&plist, &home, &other_str, "/"));
    assert!(!plist_matches(&plist, "/tmp/different-home", &cfg_str, "/"));
    assert!(!plist_matches(
        "<plist><dict></dict></plist>",
        &home,
        &cfg_str,
        "/"
    ));

    let plist_no_cfg = "<plist><dict><key>ProgramArguments</key><array><string>/opt/bfm</string><string>serve</string></array></dict></plist>";
    assert!(!plist_matches(plist_no_cfg, &home, &home_cfg_str, "/"));

    let plist_no_home = format!(
        "<plist><dict><key>ProgramArguments</key><array><string>/opt/bfm</string><string>serve</string><string>--config</string><string>{cfg_str}</string></array></dict></plist>"
    );
    assert!(plist_matches(
        &plist_no_home,
        "/tmp/different-home",
        &cfg_str,
        "/"
    ));
    assert!(!plist_matches(
        &plist_no_home,
        "/tmp/different-home",
        &other_str,
        "/"
    ));

    let unit = render_unit("/opt/bfm", &cfg_str, "/tmp/bfm.log", "/usr/bin");
    assert!(unit_matches(&unit, &home, &cfg_str, "/"));
    assert!(unit_matches(&unit, &home, "bfm.toml", &home));
    assert!(!unit_matches(&unit, &home, &other_str, "/"));

    let home_unit = "[Service]\nExecStart=/opt/bfm serve --config %h/.bfm/bfm.toml\n";
    assert!(unit_matches(home_unit, &home, &home_cfg_str, "/"));
    assert!(!unit_matches(home_unit, &home, &other_str, "/"));

    let pct_path = d.join("100%.toml");
    let _ = std::fs::write(&pct_path, "");
    let pct_unit = "[Service]\nExecStart=/opt/bfm serve --config \"%h/100%%.toml\"\n";
    assert!(unit_matches(
        pct_unit,
        &home,
        &pct_path.to_string_lossy(),
        "/"
    ));

    let spaced_prefixed = format!(
        "[Service]\nExecStartPre=/bin/true\n  ExecStart = -@/opt/bfm serve --config {cfg_str}\n"
    );
    assert!(unit_matches(&spaced_prefixed, &home, &cfg_str, "/"));
    assert!(!unit_matches(&spaced_prefixed, &home, &other_str, "/"));

    let plus_prefixed = format!("[Service]\nExecStart=+\"/opt/bfm\" serve --config={cfg_str}\n");
    assert!(unit_matches(&plus_prefixed, &home, &cfg_str, "/"));

    let legacy_unit = "[Service]\nExecStart=/opt/bfm serve\n";
    assert!(unit_matches(legacy_unit, &home, &home_cfg_str, "/"));
    assert!(!unit_matches(legacy_unit, &home, &other_str, "/"));
    assert!(!unit_matches(legacy_unit, &home, &cfg_str, "/"));
    assert!(!unit_matches(
        "[Service]\nExecStart=-\n",
        &home,
        &home_cfg_str,
        "/"
    ));
    assert!(!unit_matches("[Service]\n", &home, &home_cfg_str, "/"));

    let _ = std::fs::remove_dir_all(&d);
}
