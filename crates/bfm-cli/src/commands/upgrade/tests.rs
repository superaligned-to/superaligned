use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Mutex;

use super::*;
use crate::commands::service::{LABEL, OLD_LABEL, plist_path, render_plist};
use crate::commands::systemd::{OLD_UNIT, UNIT, old_unit_path, unit_path};
use crate::daemon::Health;

pub struct NoOps;

impl Ops for NoOps {
    fn identify(&self, _pid: u32) -> Option<String> {
        None
    }
    fn signal(&self, _pid: u32, _sig: &str) {}
    fn launch(&self, _args: &[String], _log: &str, _cwd: &str) -> Option<u32> {
        None
    }
    async fn probe(&self, _a: &str, _p: u16) -> Health {
        Health::Silent
    }
    async fn free(&self, _a: &str, _p: u16) -> bool {
        true
    }
    fn log_tail(&self, _l: &str) -> Vec<String> {
        Vec::new()
    }
    fn now(&self) -> f64 {
        static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        CLOCK.fetch_add(5_000, std::sync::atomic::Ordering::SeqCst) as f64
    }
    async fn wait(&self, _ms: u64) {}
}

fn home() -> String {
    let p = std::env::temp_dir().join(format!("bfm-up-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
    p.to_string_lossy().into_owned()
}

fn sys(h: &str) -> Sys {
    Sys {
        home: h.to_owned(),
        cwd: h.to_owned(),
        env: bfm_core::compat::env_of([("PATH", "/usr/bin:/bin")]),
    }
}

fn put(path: &str, body: &str) {
    if let Some(d) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(path, body).unwrap_or_else(|e| panic!("{e}"));
}

fn old_install(h: &str) {
    let cfg = format!("{h}/.memory/memory.toml");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(0, |a| a.port());
    put(
        &cfg,
        &format!("storage_driver = \"sqlite\"\nembedding_api_key = \"sk\"\nlisten_port = {port}\n"),
    );
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600))
        .unwrap_or_else(|e| panic!("{e}"));
    put(&format!("{h}/.memory/state/a.json"), "{}");
}

fn old_plist(h: &str) -> String {
    render_plist(
        "/opt/bin/memory",
        &format!("{h}/.memory/memory.toml"),
        &format!("{h}/.memory/logs/server.log"),
        "/usr/bin:/bin",
    )
    .replace(LABEL, OLD_LABEL)
}

struct Launchctl {
    loaded: Mutex<BTreeSet<String>>,
    calls: Mutex<Vec<String>>,
    fail_boot: bool,
}

impl Launchctl {
    fn with(labels: &[&str]) -> Self {
        Self {
            loaded: Mutex::new(labels.iter().map(|l| (*l).to_owned()).collect()),
            calls: Mutex::new(Vec::new()),
            fail_boot: false,
        }
    }

    fn run(&self, a: &[String]) -> Exec {
        let line = a.join(" ");
        self.calls
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .push(line.clone());
        let mut set = self.loaded.lock().unwrap_or_else(|e| panic!("{e}"));
        let label = |s: &str| s.rsplit('/').next().unwrap_or(s).to_owned();
        let status = match a[0].as_str() {
            "print" => i32::from(!set.contains(&label(&a[1]))),
            "bootout" => {
                set.remove(&label(&a[1]));
                0
            }
            "bootstrap" => {
                let l = label(a[2].trim_end_matches(".plist"));
                if self.fail_boot && l == LABEL {
                    5
                } else {
                    set.insert(l);
                    0
                }
            }
            _ => 0,
        };
        Exec {
            status: Some(status),
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}

fn none(_: &std::path::Path) -> Option<u64> {
    Some(10 << 30)
}

fn drive(sys: &Sys, o: &Opts, lc: &Launchctl, aclp: Run) -> CommandResult {
    let launchctl = |a: &[String]| lc.run(a);
    let systemctl = |_: &str, _: &[&str]| Exec {
        status: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let d = Deps {
        ops: &NoOps,
        launchctl: &launchctl,
        systemctl: &systemctl,
        aclp,
        free: &none,
        exe: "/opt/bin/bfm".to_owned(),
        uid: "501".to_owned(),
        user: "me".to_owned(),
        mac: true,
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("{e}"))
        .block_on(run_with(sys, o, &d))
}

fn opts(dry: bool) -> Opts {
    Opts {
        dry,
        no_backup: true,
        config: None,
    }
}

fn no_aclp(_: &[String]) -> Result<String, String> {
    Ok(String::new())
}

#[test]
fn a_dry_run_describes_every_piece_and_changes_nothing() {
    let h = home();
    old_install(&h);
    put(&plist_path(&h).replace(LABEL, OLD_LABEL), &old_plist(&h));
    let lc = Launchctl::with(&[OLD_LABEL]);
    let r = drive(&sys(&h), &opts(true), &lc, &no_aclp);
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    for want in [
        "dry run",
        "data: move",
        "launchd: bootout com.superaligned.memory.server",
        "db: sqlite store, no change",
        "desktop:",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    assert!(std::path::Path::new(&format!("{h}/.memory/memory.toml")).is_file());
    assert!(!std::path::Path::new(&format!("{h}/.bfm")).exists());
    assert!(
        lc.calls.lock().map(|c| c.is_empty()).unwrap_or(false),
        "a dry run never calls launchctl"
    );
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn the_upgrade_moves_data_swaps_the_agent_and_a_second_run_does_nothing() {
    let h = home();
    old_install(&h);
    let old = old_plist_path_of(&h);
    put(&old, &old_plist(&h));
    let lc = Launchctl::with(&[OLD_LABEL]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 0, "{:?}\n{:?}", r.out, r.err);
    assert!(std::path::Path::new(&format!("{h}/.bfm/memory.toml")).is_file());
    assert!(std::path::Path::new(&format!("{h}/.bfm/state/a.json")).is_file());
    assert!(std::fs::symlink_metadata(format!("{h}/.memory")).is_ok_and(|m| m.is_symlink()));
    assert!(!std::path::Path::new(&old).exists());
    let new = std::fs::read_to_string(plist_path(&h)).unwrap_or_else(|e| panic!("{e}"));
    assert!(new.contains("<key>Label</key><string>com.superaligned.bfm.server</string>"));
    assert!(
        new.contains(&format!("<string>{h}/.bfm/memory.toml</string>")),
        "{new}"
    );
    assert!(new.contains(&format!("<string>{h}/.bfm/logs/server.log</string>")));
    assert!(new.contains("<string>/opt/bin/bfm</string>"));
    let loaded = lc.loaded.lock().map(|s| s.clone()).unwrap_or_default();
    assert_eq!(
        loaded.into_iter().collect::<Vec<_>>(),
        vec![LABEL.to_owned()]
    );
    let calls = lc.calls.lock().map(|c| c.clone()).unwrap_or_default();
    let boot_old = calls
        .iter()
        .position(|c| c == &format!("bootout gui/501/{OLD_LABEL}"));
    let boot_new = calls
        .iter()
        .position(|c| c.starts_with("bootstrap gui/501"));
    assert!(boot_old < boot_new, "{calls:?}");
    let before = calls.len();
    let again = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(again.exit_code, 0, "{:?}", again.err);
    let text = again.out.join("\n");
    assert!(text.contains("already points"), "{text}");
    assert!(text.contains("no earlier agent"), "{text}");
    let after = lc.calls.lock().map(|c| c.clone()).unwrap_or_default();
    assert!(
        after[before..].iter().all(|c| c.starts_with("print")),
        "{:?}",
        &after[before..]
    );
    let _ = std::fs::remove_dir_all(&h);
}

fn old_plist_path_of(h: &str) -> String {
    crate::commands::service::old_plist_path(h)
}

#[test]
fn a_non_empty_bfm_dir_refuses_the_move_but_the_rest_still_runs() {
    let h = home();
    old_install(&h);
    put(&format!("{h}/.bfm/keep"), "1");
    put(&old_plist_path_of(&h), &old_plist(&h));
    let lc = Launchctl::with(&[OLD_LABEL]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(r.err.iter().any(|e| e.contains("not empty")), "{:?}", r.err);
    assert!(std::path::Path::new(&format!("{h}/.memory/memory.toml")).is_file());
    assert!(std::path::Path::new(&format!("{h}/.bfm/keep")).is_file());
    let new = std::fs::read_to_string(plist_path(&h)).unwrap_or_default();
    assert!(
        new.contains(&format!("<string>{h}/.memory/memory.toml</string>")),
        "{new}"
    );
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn a_failed_bootstrap_keeps_the_old_plist_restores_the_old_agent_and_leaves_a_copy() {
    let h = home();
    old_install(&h);
    let old = old_plist_path_of(&h);
    put(&old, &old_plist(&h));
    let lc = Launchctl {
        fail_boot: true,
        ..Launchctl::with(&[OLD_LABEL])
    };
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(r.err.iter().any(|e| e.contains("bootstrap")), "{:?}", r.err);
    assert!(std::path::Path::new(&old).is_file());
    let loaded = lc.loaded.lock().map(|s| s.clone()).unwrap_or_default();
    assert!(loaded.contains(OLD_LABEL), "{loaded:?}");
    let ok = Launchctl::with(&[]);
    let again = drive(&sys(&h), &opts(false), &ok, &no_aclp);
    assert_eq!(again.exit_code, 0, "{:?}", again.err);
    assert!(!std::path::Path::new(&old).exists());
    assert!(std::path::Path::new(&format!("{h}/.bfm/upgrade-backup/{OLD_LABEL}.plist")).is_file());
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn a_failed_db_step_stops_before_the_agent_swap_and_restores_the_old_agent() {
    let h = home();
    old_install(&h);
    let cfg = format!("{h}/.memory/memory.toml");
    put(
        &cfg,
        "storage_driver = \"postgres\"\ndatabase_url = \"postgresql://u@127.0.0.1:1/x\"\nembedding_api_key = \"sk\"\nlisten_port = 1\n",
    );
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600))
        .unwrap_or_else(|e| panic!("{e}"));
    let old = old_plist_path_of(&h);
    put(&old, &old_plist(&h));
    let lc = Launchctl::with(&[OLD_LABEL]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(r.err.iter().any(|e| e.starts_with("db:")), "{:?}", r.err);
    assert!(std::path::Path::new(&old).is_file());
    assert!(!std::path::Path::new(&plist_path(&h)).exists());
    let loaded = lc.loaded.lock().map(|s| s.clone()).unwrap_or_default();
    assert_eq!(
        loaded.into_iter().collect::<Vec<_>>(),
        vec![OLD_LABEL.to_owned()]
    );
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn an_unreadable_config_stops_the_upgrade_before_anything_moves() {
    let h = home();
    old_install(&h);
    let cfg = format!("{h}/.memory/memory.toml");
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644))
        .unwrap_or_else(|e| panic!("{e}"));
    let lc = Launchctl::with(&[]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].contains("memory.toml"), "{:?}", r.err);
    assert!(!std::path::Path::new(&format!("{h}/.bfm")).exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn a_held_serve_lock_stops_everything_and_restarts_the_old_agent() {
    let h = home();
    old_install(&h);
    put(&old_plist_path_of(&h), &old_plist(&h));
    let lock = crate::server_guard::hold_serve_lock(&crate::server_guard::serve_lock_path(&h))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(lock.is_some());
    let lc = Launchctl::with(&[OLD_LABEL]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].contains("still running"), "{:?}", r.err);
    assert!(!std::path::Path::new(&format!("{h}/.bfm")).exists());
    let loaded = lc.loaded.lock().map(|s| s.clone()).unwrap_or_default();
    assert!(
        loaded.contains(OLD_LABEL),
        "the old agent is back: {loaded:?}"
    );
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn low_disk_space_stops_before_anything_moves() {
    let h = home();
    old_install(&h);
    let lc = Launchctl::with(&[]);
    let launchctl = |a: &[String]| lc.run(a);
    let systemctl = |_: &str, _: &[&str]| Exec {
        status: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let low = |_: &std::path::Path| Some(1u64 << 20);
    let d = Deps {
        ops: &NoOps,
        launchctl: &launchctl,
        systemctl: &systemctl,
        aclp: &no_aclp,
        free: &low,
        exe: "/opt/bin/bfm".to_owned(),
        uid: "501".to_owned(),
        user: "me".to_owned(),
        mac: true,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let r = rt.block_on(run_with(&sys(&h), &opts(false), &d));
    assert_eq!(r.exit_code, 1);
    assert!(r.err[0].contains("1 MB free"), "{:?}", r.err);
    assert!(!std::path::Path::new(&format!("{h}/.bfm")).exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn the_linux_unit_is_rewritten_and_the_old_one_removed() {
    let h = home();
    old_install(&h);
    let old = old_unit_path(&h);
    put(
        &old,
        &crate::commands::systemd::render_unit(
            "/opt/bin/memory",
            &format!("{h}/.memory/memory.toml"),
            &format!("{h}/.memory/logs/server.log"),
            "/usr/bin:/bin",
        ),
    );
    let calls = Mutex::new(Vec::<String>::new());
    let lc = Launchctl::with(&[]);
    let launchctl = |a: &[String]| lc.run(a);
    let systemctl = |p: &str, a: &[&str]| {
        calls
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .push(format!("{p} {}", a.join(" ")));
        Exec {
            status: Some(0),
            stdout: if a.contains(&"is-active") {
                "active\n".to_owned()
            } else {
                String::new()
            },
            stderr: String::new(),
        }
    };
    let d = Deps {
        ops: &NoOps,
        launchctl: &launchctl,
        systemctl: &systemctl,
        aclp: &no_aclp,
        free: &none,
        exe: "/opt/bin/bfm".to_owned(),
        uid: "501".to_owned(),
        user: "me".to_owned(),
        mac: false,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let r = rt.block_on(run_with(&sys(&h), &opts(false), &d));
    assert_eq!(r.exit_code, 0, "{:?}\n{:?}", r.out, r.err);
    assert!(!std::path::Path::new(&old).exists());
    let unit = std::fs::read_to_string(unit_path(&h)).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        unit.contains(&format!(
            "ExecStart=\"/opt/bin/bfm\" serve --config \"{h}/.bfm/memory.toml\""
        )),
        "{unit}"
    );
    assert!(unit.contains(&format!("StandardOutput=append:{h}/.bfm/logs/server.log")));
    let seen = calls.lock().map(|c| c.clone()).unwrap_or_default();
    assert_eq!(
        seen,
        vec![
            format!("systemctl --user is-active {OLD_UNIT}"),
            format!("systemctl --user disable --now {OLD_UNIT}"),
            "systemctl --user daemon-reload".to_owned(),
            format!("systemctl --user enable {UNIT}"),
            format!("systemctl --user restart {UNIT}"),
        ]
    );
    let again = rt.block_on(run_with(&sys(&h), &opts(false), &d));
    assert_eq!(again.exit_code, 0, "{:?}", again.err);
    assert!(again.out.iter().any(|l| l.contains("no earlier unit")));
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn plist_and_unit_text_round_trip_through_the_parsers() {
    let text = render_plist("/a b/bfm", "/c&d/x.toml", "/l/s.log", "/usr/bin:/bin");
    let p = agent::parse_plist(&text).unwrap_or_else(|| panic!("plist"));
    assert_eq!(
        (
            p.exe.as_str(),
            p.config.as_str(),
            p.log.as_str(),
            p.path.as_str()
        ),
        ("/a b/bfm", "/c&d/x.toml", "/l/s.log", "/usr/bin:/bin")
    );
    let unit = crate::commands::systemd::render_unit(
        "/a b/bfm",
        "/c\"d/100%.toml",
        "/l/s.log",
        "/usr/bin",
    );
    let u = agent::parse_unit(&unit).unwrap_or_else(|| panic!("unit"));
    assert_eq!(
        (
            u.exe.as_str(),
            u.config.as_str(),
            u.log.as_str(),
            u.path.as_str()
        ),
        ("/a b/bfm", "/c\"d/100%.toml", "/l/s.log", "/usr/bin")
    );
    assert_eq!(
        agent::moved("/h/.memory/x", "/h/.memory", "/h/.bfm"),
        "/h/.bfm/x"
    );
    assert_eq!(
        agent::moved("/h/.memory2/x", "/h/.memory", "/h/.bfm"),
        "/h/.memory2/x"
    );
}

#[test]
fn a_rerun_after_an_interruption_loads_the_new_agent() {
    let h = home();
    old_install(&h);
    put(&old_plist_path_of(&h), &old_plist(&h));
    put(&format!("{h}/.bfm-upgrade-agent"), "");
    let lc = Launchctl::with(&[]);
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 0, "{:?}\n{:?}", r.out, r.err);
    let loaded = lc.loaded.lock().map(|s| s.clone()).unwrap_or_default();
    assert_eq!(
        loaded.into_iter().collect::<Vec<_>>(),
        vec![LABEL.to_owned()]
    );
    assert!(!std::path::Path::new(&format!("{h}/.bfm-upgrade-agent")).exists());
    assert!(!std::path::Path::new(&old_plist_path_of(&h)).exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn an_upgrade_that_stopped_the_agent_leaves_a_marker_until_the_swap_finishes() {
    let h = home();
    old_install(&h);
    put(&old_plist_path_of(&h), &old_plist(&h));
    let mut lc = Launchctl::with(&[OLD_LABEL]);
    lc.fail_boot = true;
    let r = drive(&sys(&h), &opts(false), &lc, &no_aclp);
    assert_eq!(r.exit_code, 1);
    assert!(
        !std::path::Path::new(&format!("{h}/.bfm-upgrade-agent")).exists(),
        "a failed swap resumes the old agent and clears the marker"
    );
    let _ = std::fs::remove_dir_all(&h);
}
