use std::path::Path;

use bfm_service::config::Config;

use crate::daemon::{Health, Ops, RealOps, await_answer, daemon_running, server_log_path};
use crate::result::CommandResult;
use crate::sys::Sys;

pub const LABEL: &str = "com.superaligned.bfm.server";
pub const OLD_LABEL: &str = "com.superaligned.memory.server";
const POLL_MS: u64 = 100;
const START_TIMEOUT_MS: f64 = 30_000.0;
const UNLOAD_TIMEOUT_MS: f64 = 10_000.0;

fn usage() -> Vec<String> {
    crate::args::strs(&[
        "usage: bfm service <install|uninstall|restart|status>",
        "",
        "  install     run `bfm serve` at login and after crashes (launchd agent or systemd user unit)",
        "  uninstall   stop it and remove the agent or unit",
        "  restart     stop the server and start it again, so it rereads the config",
        "  status      is the service loaded, and is the server answering",
    ])
}

pub struct Exec {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub struct SvcCtx<'a, O: Ops> {
    pub home: String,
    pub uid: String,
    pub exe: String,
    pub env_path: String,
    pub run: &'a (dyn Fn(&[String]) -> Exec + Sync),
    pub ops: &'a O,
}

pub fn launchctl(args: &[String]) -> Exec {
    match std::process::Command::new("launchctl").args(args).output() {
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

pub fn current_uid() -> String {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0".to_owned())
}

pub fn plist_of(home: &str, label: &str) -> String {
    Path::new(home)
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist"))
        .to_string_lossy()
        .into_owned()
}

pub fn plist_path(home: &str) -> String {
    plist_of(home, LABEL)
}

pub fn old_plist_path(home: &str) -> String {
    plist_of(home, OLD_LABEL)
}

pub fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn render_plist(exe: &str, config_path: &str, log_path: &str, env_path: &str) -> String {
    let args = [exe, "serve", "--config", config_path];
    let dir = Path::new(config_path)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());
    let mut v: Vec<String> = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_owned(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_owned(),
        r#"<plist version="1.0">"#.to_owned(),
        "<dict>".to_owned(),
        format!("  <key>Label</key><string>{LABEL}</string>"),
        "  <key>ProgramArguments</key>".to_owned(),
        "  <array>".to_owned(),
    ];
    v.extend(
        args.iter()
            .map(|a| format!("    <string>{}</string>", xml(a))),
    );
    v.extend([
        "  </array>".to_owned(),
        format!(
            "  <key>WorkingDirectory</key><string>{}</string>",
            xml(&dir)
        ),
        "  <key>EnvironmentVariables</key>".to_owned(),
        "  <dict>".to_owned(),
        format!("    <key>PATH</key><string>{}</string>", xml(env_path)),
        "  </dict>".to_owned(),
        "  <key>RunAtLoad</key><true/>".to_owned(),
        "  <key>KeepAlive</key>".to_owned(),
        "  <dict>".to_owned(),
        "    <key>SuccessfulExit</key><false/>".to_owned(),
        "  </dict>".to_owned(),
        "  <key>ThrottleInterval</key><integer>5</integer>".to_owned(),
        format!(
            "  <key>StandardOutPath</key><string>{}</string>",
            xml(log_path)
        ),
        format!(
            "  <key>StandardErrorPath</key><string>{}</string>",
            xml(log_path)
        ),
        "</dict>".to_owned(),
        "</plist>".to_owned(),
        String::new(),
    ]);
    v.join("\n")
}

fn res(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
        linger: false,
    }
}

pub fn domain<O: Ops>(c: &SvcCtx<'_, O>) -> String {
    format!("gui/{}", c.uid)
}

pub fn loaded_as<O: Ops>(c: &SvcCtx<'_, O>, label: &str) -> bool {
    (c.run)(&["print".to_owned(), format!("{}/{label}", domain(c))]).status == Some(0)
}

fn live_label<O: Ops>(c: &SvcCtx<'_, O>) -> &'static str {
    if !loaded_as(c, LABEL) && loaded_as(c, OLD_LABEL) {
        OLD_LABEL
    } else {
        LABEL
    }
}

pub async fn bootout_label<O: Ops>(c: &SvcCtx<'_, O>, label: &str) -> bool {
    (c.run)(&["bootout".to_owned(), format!("{}/{label}", domain(c))]);
    let deadline = c.ops.now() + UNLOAD_TIMEOUT_MS;
    while loaded_as(c, label) {
        if c.ops.now() >= deadline {
            return false;
        }
        c.ops.wait(POLL_MS).await;
    }
    true
}

async fn bootout<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    let old = bootout_label(c, OLD_LABEL).await;
    bootout_label(c, LABEL).await && old
}

async fn install<O: Ops>(cfg: &Config, config_path: &str, c: &SvcCtx<'_, O>) -> CommandResult {
    if daemon_running(&cfg.data_dir, c.ops) {
        return res(
            1,
            Vec::new(),
            vec![
                "a `bfm start` daemon is running on the same port. Run `bfm stop` first."
                    .to_owned(),
            ],
        );
    }
    let target = std::path::absolute(config_path)
        .unwrap_or_else(|_| config_path.into())
        .to_string_lossy()
        .into_owned();
    let log_path = server_log_path(&cfg.data_dir);
    let plist = plist_path(&c.home);
    for p in [&log_path, &plist] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let body = render_plist(&c.exe, &target, &log_path, &c.env_path);
    if let Err(e) = write_mode(&plist, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }
    if !bootout(c).await {
        return res(
            1,
            vec![format!("wrote {plist}")],
            vec![format!("the previous {LABEL} did not unload in time")],
        );
    }
    let _ = std::fs::remove_file(old_plist_path(&c.home));
    let boot = (c.run)(&["bootstrap".to_owned(), domain(c), plist.clone()]);
    if boot.status != Some(0) {
        return res(
            1,
            vec![format!("wrote {plist}")],
            vec![format!(
                "launchctl bootstrap failed: {}",
                boot.stderr.trim()
            )],
        );
    }
    let health = await_answer(cfg, c.ops, START_TIMEOUT_MS).await;
    let mut out = vec![
        format!("installed {LABEL}"),
        format!("agent: {plist}"),
        format!("log: {log_path}"),
    ];
    if health == Health::Answering {
        out.push(format!(
            "BFM listening on {}:{}",
            cfg.listen_address, cfg.listen_port
        ));
        return res(0, out, Vec::new());
    }
    res(
        1,
        out,
        vec![format!(
            "the agent is loaded but nothing answered on {}:{}; check the log",
            cfg.listen_address, cfg.listen_port
        )],
    )
}

pub fn write_mode(path: &str, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(body.as_bytes())
}

async fn uninstall<O: Ops>(c: &SvcCtx<'_, O>) -> CommandResult {
    let gone = bootout(c).await;
    let plist = plist_path(&c.home);
    let _ = std::fs::remove_file(&plist);
    let _ = std::fs::remove_file(old_plist_path(&c.home));
    if !gone {
        return res(
            1,
            vec![format!("agent: {plist} (deleted)")],
            vec![format!(
                "{LABEL} is still loaded; it will not return after a reboot"
            )],
        );
    }
    res(
        0,
        vec![
            format!("removed {LABEL}"),
            format!("agent: {plist} (deleted)"),
        ],
        Vec::new(),
    )
}

async fn restart<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> CommandResult {
    let label = live_label(c);
    if !loaded_as(c, label) {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{LABEL} is not loaded. Run `bfm service install` first."
            )],
        );
    }
    let kicked = (c.run)(&[
        "kickstart".to_owned(),
        "-k".to_owned(),
        format!("{}/{label}", domain(c)),
    ]);
    if kicked.status != Some(0) {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "launchctl kickstart failed: {}",
                kicked.stderr.trim()
            )],
        );
    }
    let health = await_answer(cfg, c.ops, START_TIMEOUT_MS).await;
    if health == Health::Answering {
        return res(
            0,
            vec![
                format!("restarted {label}"),
                format!(
                    "BFM listening on {}:{}",
                    cfg.listen_address, cfg.listen_port
                ),
            ],
            Vec::new(),
        );
    }
    res(
        1,
        vec![format!("restarted {label}")],
        vec![format!(
            "nothing answered on {}:{}; check {}",
            cfg.listen_address,
            cfg.listen_port,
            server_log_path(&cfg.data_dir)
        )],
    )
}

pub fn parse_print(stdout: &str) -> (Option<String>, Option<u64>) {
    let field = |key: &str| {
        stdout.lines().find_map(|l| {
            l.trim_start()
                .strip_prefix(key)
                .and_then(|r| r.split_whitespace().next())
                .map(str::to_owned)
        })
    };
    (
        field("state = "),
        field("pid = ").and_then(|p| p.parse::<u64>().ok()),
    )
}

async fn status<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> CommandResult {
    let label = live_label(c);
    let printed = (c.run)(&["print".to_owned(), format!("{}/{label}", domain(c))]);
    if printed.status != Some(0) {
        return res(
            1,
            vec![
                format!("{LABEL} is not loaded"),
                format!("agent: {}", plist_path(&c.home)),
            ],
            Vec::new(),
        );
    }
    let (state, pid) = parse_print(&printed.stdout);
    let health = c
        .ops
        .probe(&cfg.listen_address, cfg.listen_port as u16)
        .await;
    let up = health == Health::Answering;
    res(
        u32::from(!up),
        vec![
            if up {
                format!("{label} is loaded and answering")
            } else {
                format!("{label} is loaded but not answering")
            },
            format!("state: {}", state.unwrap_or_else(|| "unknown".to_owned())),
            format!("pid: {}", pid.map_or("none".to_owned(), |p| p.to_string())),
            format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
            format!("log: {}", server_log_path(&cfg.data_dir)),
        ],
        Vec::new(),
    )
}

pub async fn run_service_with<O: Ops>(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    c: &SvcCtx<'_, O>,
) -> CommandResult {
    let sub = argv.first().map(String::as_str);
    if sub == Some("--help") || sub == Some("-h") {
        return CommandResult::ok(usage());
    }
    match sub {
        Some("install") => install(cfg, config_path, c).await,
        Some("uninstall") => uninstall(c).await,
        Some("restart") => restart(cfg, c).await,
        Some("status") => status(cfg, c).await,
        other => {
            let mut e = vec![format!("unknown service command: {}", other.unwrap_or(""))];
            e.extend(usage());
            CommandResult::fail(e)
        }
    }
}

fn current_user(sys: &Sys) -> String {
    sys.env
        .get("USER")
        .cloned()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            super::systemd::exec("id", &["-un"])
                .stdout
                .trim()
                .to_owned()
        })
}

pub async fn run_service(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    let env_path = sys.env.get("PATH").cloned().unwrap_or_default();
    if !cfg!(target_os = "macos") {
        let sub = argv.first().map(String::as_str);
        if sub == Some("--help") || sub == Some("-h") {
            return CommandResult::ok(usage());
        }
        let linux = super::systemd::Linux {
            home: sys.home.clone(),
            user: current_user(sys),
            exe: crate::install_paths::hook_binary_path(),
            env_path,
            run: &super::systemd::exec,
            ops: &RealOps,
        };
        return match super::systemd::run(cfg, sub, config_path, &linux).await {
            Some(done) => done,
            None => {
                let mut e = vec![format!("unknown service command: {}", sub.unwrap_or(""))];
                e.extend(usage());
                CommandResult::fail(e)
            }
        };
    }
    let ctx = SvcCtx {
        home: sys.home.clone(),
        uid: current_uid(),
        exe: crate::install_paths::hook_binary_path(),
        env_path,
        run: &launchctl,
        ops: &RealOps,
    };
    run_service_with(cfg, argv, config_path, &ctx).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Health, Ops};

    #[test]
    fn the_plist_names_the_binary_serve_and_escapes_xml() {
        let p = render_plist(
            "/opt/memory",
            "/etc/a&b/bfm.toml",
            "/var/log/s.log",
            "/usr/bin:/bin",
        );
        assert!(p.contains("<key>Label</key><string>com.superaligned.bfm.server</string>"));
        assert!(p.contains("    <string>/opt/memory</string>\n    <string>serve</string>\n    <string>--config</string>\n    <string>/etc/a&amp;b/bfm.toml</string>"));
        assert!(p.contains("<key>WorkingDirectory</key><string>/etc/a&amp;b</string>"));
        assert!(p.ends_with("</plist>\n"));
        assert_eq!(
            plist_path("/Users/x"),
            "/Users/x/Library/LaunchAgents/com.superaligned.bfm.server.plist"
        );
    }

    #[test]
    fn launchctl_print_output_yields_state_and_pid() {
        let out = "com.superaligned.bfm.server = {\n\tstate = running\n\tpid = 4711\n}";
        assert_eq!(parse_print(out), (Some("running".to_owned()), Some(4711)));
        assert_eq!(parse_print("nothing"), (None, None));
    }

    struct NoOps;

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

    fn ctx<'a>(
        h: &str,
        run: &'a (dyn Fn(&[String]) -> Exec + Sync),
        ops: &'a NoOps,
    ) -> SvcCtx<'a, NoOps> {
        SvcCtx {
            home: h.to_owned(),
            uid: "501".to_owned(),
            exe: "/opt/bin/bfm".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run,
            ops,
        }
    }

    fn cfg() -> Config {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_or(0, |a| a.port());
        let raw = bfm_core::toml_json::parse(&format!(
            "storage_driver = \"postgres\"\ndatabase_url = \"postgres://u@127.0.0.1:1/x\"\nembedding_api_key = \"sk\"\nlisten_port = {port}\n"
        ))
        .unwrap_or_else(|e| panic!("{e}"));
        bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/h")
            .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    fn exec(status: i32) -> Exec {
        Exec {
            status: Some(status),
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[tokio::test]
    async fn status_restart_and_uninstall_follow_an_agent_still_loaded_under_the_old_label() {
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let loaded = std::sync::Mutex::new(vec![OLD_LABEL.to_owned()]);
        let run = |a: &[String]| {
            seen.lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(a.join(" "));
            let mut set = loaded.lock().unwrap_or_else(|e| panic!("{e}"));
            let label = a[1].rsplit('/').next().unwrap_or_default().to_owned();
            match a[0].as_str() {
                "print" => exec(i32::from(!set.contains(&label))),
                "bootout" => {
                    set.retain(|l| *l != label);
                    exec(0)
                }
                _ => exec(0),
            }
        };
        let h = std::env::temp_dir()
            .join(format!("bfm-svc-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned();
        let _ = std::fs::create_dir_all(format!("{h}/Library/LaunchAgents"));
        let _ = std::fs::write(old_plist_path(&h), "x");
        let ops = NoOps;
        let c = ctx(&h, &run, &ops);
        let st = run_service_with(&cfg(), &["status".to_owned()], "/x.toml", &c).await;
        assert!(st.out[0].contains(OLD_LABEL), "{:?}", st.out);
        let rs = run_service_with(&cfg(), &["restart".to_owned()], "/x.toml", &c).await;
        assert!(rs.out[0].contains(OLD_LABEL), "{:?}", rs.out);
        let kicked = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(kicked.contains(&format!("kickstart -k gui/501/{OLD_LABEL}")));
        let un = run_service_with(&cfg(), &["uninstall".to_owned()], "/x.toml", &c).await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!std::path::Path::new(&old_plist_path(&h)).exists());
        assert!(loaded.lock().map(|l| l.is_empty()).unwrap_or(false));
        let _ = std::fs::remove_dir_all(&h);
    }
}
