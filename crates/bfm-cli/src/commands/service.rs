use std::path::Path;

use bfm_core::compat::Env;
use bfm_service::config::Config;

use crate::daemon::{Health, Ops, RealOps, await_answer, daemon_running, server_log_path};
use crate::result::CommandResult;
use crate::sys::Sys;

pub const LABEL: &str = "com.superaligned.bfm.server";
pub const OLD_LABEL: &str = "com.superaligned.memory.server";
pub const DAEMONS: &str = "/Library/LaunchDaemons";
pub const BOOT_NOTE: &str = "BFM runs until the next reboot, then starts again when you log in to the desktop; run `sudo bfm service install --boot` to start it at boot";
const POLL_MS: u64 = 100;
const START_TIMEOUT_MS: f64 = 30_000.0;
const UNLOAD_TIMEOUT_MS: f64 = 10_000.0;

fn usage() -> Vec<String> {
    crate::args::strs(&[
        "usage: bfm service <install [--boot]|uninstall|restart|status>",
        "",
        "  install         run `bfm serve` at login and after crashes (launchd agent or systemd user unit)",
        "  install --boot  start it at boot, before anyone logs in (macOS: a launchd daemon, run with sudo; Linux: loginctl enable-linger)",
        "  uninstall       stop it and remove the agent, daemon or unit",
        "  restart         stop the server and start it again, so it rereads the config",
        "  status          is the service loaded, and is the server answering",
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
    pub gid: Option<u32>,
    pub user: String,
    pub group: String,
    pub root: bool,
    pub daemons: String,
    pub exe: String,
    pub env_path: String,
    pub run: &'a (dyn Fn(&[String]) -> Exec + Sync),
    pub ops: &'a O,
}

pub struct Target {
    pub user: String,
    pub uid: String,
    pub gid: u32,
    pub group: String,
    pub home: String,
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

fn id_of(args: &[&str]) -> Option<String> {
    let e = super::systemd::exec("id", args);
    (e.status == Some(0))
        .then(|| e.stdout.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub fn target_of(user: &str) -> Option<Target> {
    let plain = !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if !plain {
        return None;
    }
    let home = super::systemd::exec("sh", &["-c", &format!("printf %s ~{user}")])
        .stdout
        .trim()
        .to_owned();
    if !home.starts_with('/') {
        return None;
    }
    Some(Target {
        uid: id_of(&["-u", user])?,
        gid: id_of(&["-g", user])?.parse().ok()?,
        group: id_of(&["-gn", user])?,
        home,
        user: user.to_owned(),
    })
}

/// The account `sudo` was run from, when this process is root.
///
/// # Errors
///
/// Fails when `SUDO_USER` names an account that cannot be resolved.
pub fn sudo_target(env: &Env) -> Result<Option<Target>, String> {
    if current_uid() != "0" {
        return Ok(None);
    }
    match env.get("SUDO_USER").map(String::as_str) {
        Some(u) if !u.is_empty() && u != "root" => target_of(u)
            .map(Some)
            .ok_or_else(|| format!("cannot resolve the account {u} that ran sudo")),
        _ => Ok(None),
    }
}

/// The same process seen as the account that ran `sudo`, so the config, data
/// directory and log are that account's.
///
/// # Errors
///
/// Fails when the sudo account cannot be resolved.
pub fn sudo_sys(sys: &Sys) -> Result<Option<Sys>, String> {
    Ok(sudo_target(&sys.env)?.map(|t| {
        let mut env = sys.env.clone();
        env.insert("HOME".to_owned(), t.home.clone());
        env.insert("USER".to_owned(), t.user.clone());
        env.insert("LOGNAME".to_owned(), t.user.clone());
        Sys {
            home: t.home,
            cwd: sys.cwd.clone(),
            env,
        }
    }))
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

pub fn daemon_path(dir: &str) -> String {
    Path::new(dir)
        .join(format!("{LABEL}.plist"))
        .to_string_lossy()
        .into_owned()
}

pub fn installed(home: &str) -> bool {
    [plist_path(home), daemon_path(DAEMONS)]
        .iter()
        .any(|p| Path::new(p).exists())
}

pub fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub struct Unit<'a> {
    pub exe: &'a str,
    pub config: &'a str,
    pub log: &'a str,
    pub path: &'a str,
    pub home: &'a str,
    pub owner: Option<(&'a str, &'a str)>,
}

pub fn render_plist(u: &Unit<'_>) -> String {
    let args = [u.exe, "serve", "--config", u.config];
    let dir = Path::new(u.config)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());
    let mut v: Vec<String> = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_owned(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_owned(),
        r#"<plist version="1.0">"#.to_owned(),
        "<dict>".to_owned(),
        format!("  <key>Label</key><string>{LABEL}</string>"),
    ];
    match u.owner {
        Some((user, group)) => v.extend([
            format!("  <key>UserName</key><string>{}</string>", xml(user)),
            format!("  <key>GroupName</key><string>{}</string>", xml(group)),
        ]),
        None => v.extend([
            "  <key>LimitLoadToSessionType</key>".to_owned(),
            "  <array>".to_owned(),
            "    <string>Aqua</string>".to_owned(),
            "    <string>Background</string>".to_owned(),
            "  </array>".to_owned(),
        ]),
    }
    v.extend([
        "  <key>ProgramArguments</key>".to_owned(),
        "  <array>".to_owned(),
    ]);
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
        format!("    <key>HOME</key><string>{}</string>", xml(u.home)),
        format!("    <key>PATH</key><string>{}</string>", xml(u.path)),
        "  </dict>".to_owned(),
        "  <key>RunAtLoad</key><true/>".to_owned(),
        "  <key>KeepAlive</key>".to_owned(),
        "  <dict>".to_owned(),
        "    <key>SuccessfulExit</key><false/>".to_owned(),
        "  </dict>".to_owned(),
        "  <key>ThrottleInterval</key><integer>5</integer>".to_owned(),
        format!(
            "  <key>StandardOutPath</key><string>{}</string>",
            xml(u.log)
        ),
        format!(
            "  <key>StandardErrorPath</key><string>{}</string>",
            xml(u.log)
        ),
        "</dict>".to_owned(),
        "</plist>".to_owned(),
        String::new(),
    ]);
    v.join("\n")
}

pub fn agent_env_path(home: &str) -> Option<String> {
    let body = std::fs::read_to_string(plist_path(home)).ok()?;
    let rest = body.split("<key>PATH</key><string>").nth(1)?;
    let raw = rest.split("</string>").next()?;
    Some(
        raw.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

fn res(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
        linger: false,
    }
}

fn ok(e: &Exec) -> bool {
    e.status == Some(0)
}

fn printed(run: &(dyn Fn(&[String]) -> Exec + Sync), target: &str) -> Exec {
    run(&["print".to_owned(), target.to_owned()])
}

fn gui(uid: &str) -> String {
    format!("gui/{uid}")
}

fn user_domain(uid: &str) -> String {
    format!("user/{uid}")
}

/// The first launchd domain holding a BFM job: the system daemon, the desktop
/// session's agent, or the agent in the per-user background domain.
pub fn locate(
    uid: &str,
    run: &(dyn Fn(&[String]) -> Exec + Sync),
) -> Option<(String, &'static str)> {
    ["system".to_owned(), gui(uid), user_domain(uid)]
        .into_iter()
        .find_map(|d| {
            [LABEL, OLD_LABEL]
                .into_iter()
                .find(|l| ok(&printed(run, &format!("{d}/{l}"))))
                .map(|l| (d.clone(), l))
        })
}

pub fn find<O: Ops>(c: &SvcCtx<'_, O>) -> Option<(String, &'static str)> {
    locate(&c.uid, c.run)
}

pub fn agent_domain<O: Ops>(c: &SvcCtx<'_, O>) -> String {
    if ok(&printed(c.run, &gui(&c.uid))) {
        gui(&c.uid)
    } else {
        user_domain(&c.uid)
    }
}

pub fn loaded<O: Ops>(c: &SvcCtx<'_, O>, domain: &str, label: &str) -> bool {
    ok(&printed(c.run, &format!("{domain}/{label}")))
}

pub async fn bootout_label<O: Ops>(c: &SvcCtx<'_, O>, domain: &str, label: &str) -> bool {
    (c.run)(&["bootout".to_owned(), format!("{domain}/{label}")]);
    let deadline = c.ops.now() + UNLOAD_TIMEOUT_MS;
    while loaded(c, domain, label) {
        if c.ops.now() >= deadline {
            return false;
        }
        c.ops.wait(POLL_MS).await;
    }
    true
}

async fn bootout_agents<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    let mut gone = true;
    for d in [gui(&c.uid), user_domain(&c.uid)] {
        for l in [LABEL, OLD_LABEL] {
            if loaded(c, &d, l) {
                gone &= bootout_label(c, &d, l).await;
            }
        }
    }
    gone
}

fn absolute(config_path: &str) -> String {
    std::path::absolute(config_path)
        .unwrap_or_else(|_| config_path.into())
        .to_string_lossy()
        .into_owned()
}

async fn answered<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>, mut out: Vec<String>) -> CommandResult {
    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await == Health::Answering {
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
            "the service is loaded but nothing answered on {}:{}; check the log",
            cfg.listen_address, cfg.listen_port
        )],
    )
}

async fn install<O: Ops>(
    cfg: &Config,
    config_path: &str,
    boot: bool,
    c: &SvcCtx<'_, O>,
) -> CommandResult {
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
    if boot {
        return install_boot(cfg, config_path, c).await;
    }
    if c.root {
        return res(
            1,
            Vec::new(),
            vec!["run `bfm service install` without sudo, or `sudo bfm service install --boot` to start BFM at boot".to_owned()],
        );
    }
    if loaded(c, "system", LABEL) {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "BFM already starts at boot as the system daemon {LABEL}; `sudo bfm service restart` restarts it and `sudo bfm service uninstall` removes it"
            )],
        );
    }
    let target = absolute(config_path);
    let log_path = server_log_path(&cfg.data_dir);
    let plist = plist_path(&c.home);
    for p in [&log_path, &plist] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let body = render_plist(&Unit {
        exe: &c.exe,
        config: &target,
        log: &log_path,
        path: &c.env_path,
        home: &c.home,
        owner: None,
    });
    if let Err(e) = write_mode(&plist, &body, 0o600) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }
    if !bootout_agents(c).await {
        return res(
            1,
            vec![format!("wrote {plist}")],
            vec![format!("the previous {LABEL} did not unload in time")],
        );
    }
    let _ = std::fs::remove_file(old_plist_path(&c.home));
    let domain = agent_domain(c);
    let boot = (c.run)(&["bootstrap".to_owned(), domain.clone(), plist.clone()]);
    if !ok(&boot) {
        return res(
            1,
            vec![format!("wrote {plist}")],
            vec![format!(
                "launchctl bootstrap {domain} failed: {}",
                boot.stderr.trim()
            )],
        );
    }
    let mut out = vec![
        format!("installed {LABEL}"),
        format!("agent: {plist}"),
        format!("domain: {domain}"),
        format!("log: {log_path}"),
    ];
    if domain.starts_with("user/") {
        out.push(BOOT_NOTE.to_owned());
    }
    answered(cfg, c, out).await
}

fn own_dir(dir: &Path, uid: Option<u32>, gid: Option<u32>) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    std::os::unix::fs::chown(dir, uid, gid)
}

async fn install_boot<O: Ops>(cfg: &Config, config_path: &str, c: &SvcCtx<'_, O>) -> CommandResult {
    if !c.root {
        return res(
            1,
            Vec::new(),
            vec![
                "`--boot` installs a system daemon: run `sudo bfm service install --boot`"
                    .to_owned(),
            ],
        );
    }
    if c.user.is_empty() {
        return res(
            1,
            Vec::new(),
            vec!["run `sudo bfm service install --boot` from the account that owns the BFM config, not as root".to_owned()],
        );
    }
    let target = absolute(config_path);
    let log_path = server_log_path(&cfg.data_dir);
    if let Some(d) = Path::new(&log_path).parent()
        && let Err(e) = own_dir(d, c.uid.parse().ok(), c.gid)
    {
        return res(1, Vec::new(), vec![format!("{}: {e}", d.display())]);
    }
    let path = agent_env_path(&c.home).unwrap_or_else(|| c.env_path.clone());
    let daemon = daemon_path(&c.daemons);
    let body = render_plist(&Unit {
        exe: &c.exe,
        config: &target,
        log: &log_path,
        path: &path,
        home: &c.home,
        owner: Some((&c.user, &c.group)),
    });
    if let Err(e) = write_mode(&daemon, &body, 0o644) {
        return res(1, Vec::new(), vec![format!("{daemon}: {e}")]);
    }
    if !bootout_agents(c).await {
        return res(
            1,
            vec![format!("wrote {daemon}")],
            vec![format!("the agent {LABEL} did not unload in time")],
        );
    }
    for p in [plist_path(&c.home), old_plist_path(&c.home)] {
        let _ = std::fs::remove_file(p);
    }
    if loaded(c, "system", LABEL) && !bootout_label(c, "system", LABEL).await {
        return res(
            1,
            vec![format!("wrote {daemon}")],
            vec![format!(
                "the previous system daemon {LABEL} did not unload in time"
            )],
        );
    }
    let boot = (c.run)(&["bootstrap".to_owned(), "system".to_owned(), daemon.clone()]);
    if !ok(&boot) {
        return res(
            1,
            vec![format!("wrote {daemon}")],
            vec![format!(
                "launchctl bootstrap system failed: {}",
                boot.stderr.trim()
            )],
        );
    }
    let out = vec![
        format!("installed {LABEL} as a system daemon"),
        format!("daemon: {daemon}"),
        format!("runs as: {}", c.user),
        format!("log: {log_path}"),
        "BFM now starts at boot, before anyone logs in".to_owned(),
    ];
    answered(cfg, c, out).await
}

pub fn write_mode(path: &str, body: &str, mode: u32) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    f.write_all(body.as_bytes())?;
    f.set_permissions(std::fs::Permissions::from_mode(mode))
}

async fn uninstall<O: Ops>(c: &SvcCtx<'_, O>) -> CommandResult {
    let daemon = daemon_path(&c.daemons);
    let system = loaded(c, "system", LABEL);
    if (system || Path::new(&daemon).exists()) && !c.root {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{LABEL} runs as a system daemon; run `sudo bfm service uninstall`"
            )],
        );
    }
    let mut gone = bootout_agents(c).await;
    if system {
        gone &= bootout_label(c, "system", LABEL).await;
    }
    let plist = plist_path(&c.home);
    for p in [&plist, &old_plist_path(&c.home), &daemon] {
        let _ = std::fs::remove_file(p);
    }
    if !gone {
        return res(
            1,
            vec![format!("agent: {plist} (deleted)")],
            vec![format!(
                "{LABEL} is still loaded; it will not return after a reboot"
            )],
        );
    }
    let mut out = vec![
        format!("removed {LABEL}"),
        format!("agent: {plist} (deleted)"),
    ];
    if system {
        out.push(format!("daemon: {daemon} (deleted)"));
    }
    res(0, out, Vec::new())
}

async fn restart<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> CommandResult {
    let Some((domain, label)) = find(c) else {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{LABEL} is not loaded. Run `bfm service install` first."
            )],
        );
    };
    if domain == "system" && !c.root {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{label} runs as a system daemon; run `sudo bfm service restart`"
            )],
        );
    }
    let kicked = (c.run)(&[
        "kickstart".to_owned(),
        "-k".to_owned(),
        format!("{domain}/{label}"),
    ]);
    if !ok(&kicked) {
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
    let Some((domain, label)) = find(c) else {
        let mut out = vec![
            format!("{LABEL} is not loaded"),
            format!("agent: {}", plist_path(&c.home)),
        ];
        if Path::new(&plist_path(&c.home)).exists() || Path::new(&daemon_path(&c.daemons)).exists()
        {
            out.push("it is installed; run `bfm service install`, or `sudo bfm service install --boot` to start it at boot".to_owned());
        }
        return res(1, out, Vec::new());
    };
    let (state, pid) = parse_print(&printed(c.run, &format!("{domain}/{label}")).stdout);
    let up = c
        .ops
        .probe(&cfg.listen_address, cfg.listen_port as u16)
        .await
        == Health::Answering;
    let mut out = vec![
        if up {
            format!("{label} is loaded and answering")
        } else {
            format!("{label} is loaded but not answering")
        },
        format!("domain: {domain}"),
        format!("state: {}", state.unwrap_or_else(|| "unknown".to_owned())),
        format!("pid: {}", pid.map_or("none".to_owned(), |p| p.to_string())),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("log: {}", server_log_path(&cfg.data_dir)),
    ];
    if domain.starts_with("user/") {
        out.push(BOOT_NOTE.to_owned());
    }
    res(u32::from(!up), out, Vec::new())
}

/// What `bfm doctor` says about the background service: loaded or not, in
/// which launchd domain, and whether the agent port answers.
pub async fn doctor_report<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> (Vec<String>, Vec<String>) {
    let installed =
        Path::new(&plist_path(&c.home)).exists() || Path::new(&daemon_path(&c.daemons)).exists();
    let Some((domain, label)) = find(c) else {
        if installed {
            return (
                Vec::new(),
                vec![format!(
                    "service: {LABEL} is installed but not loaded, so agents get no memory; run `bfm service install`, or `sudo bfm service install --boot` to start it at boot"
                )],
            );
        }
        return (Vec::new(), Vec::new());
    };
    let Some(port) = cfg.aclp_port() else {
        return (
            vec![format!("service: {label} is loaded in {domain}")],
            Vec::new(),
        );
    };
    let listening = !c.ops.free(&cfg.listen_address, port).await;
    let mut out = Vec::new();
    let mut err = Vec::new();
    if listening {
        out.push(format!(
            "service: {label} is loaded in {domain} and listening for agents on {}:{port}",
            cfg.listen_address
        ));
    } else {
        err.push(format!(
            "service: {label} is loaded in {domain} but nothing listens for agents on {}:{port}; run `bfm service restart` and check {}",
            cfg.listen_address,
            server_log_path(&cfg.data_dir)
        ));
    }
    if domain.starts_with("user/") {
        out.push(format!("service: {BOOT_NOTE}"));
    }
    (out, err)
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
    let boot = argv.iter().any(|a| a == "--boot");
    match sub {
        Some("install") => install(cfg, config_path, boot, c).await,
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

/// The launchd context for this process, seen as the account that ran `sudo`
/// when it runs as root.
///
/// # Errors
///
/// Fails when the sudo account cannot be resolved.
pub fn real_ctx(sys: &Sys) -> Result<SvcCtx<'static, RealOps>, String> {
    let root = current_uid() == "0";
    let target = sudo_target(&sys.env)?;
    let user = target.as_ref().map_or_else(
        || {
            if root {
                String::new()
            } else {
                current_user(sys)
            }
        },
        |t| t.user.clone(),
    );
    Ok(SvcCtx {
        home: sys.home.clone(),
        uid: target.as_ref().map_or_else(current_uid, |t| t.uid.clone()),
        gid: target.as_ref().map(|t| t.gid),
        group: target.as_ref().map(|t| t.group.clone()).unwrap_or_default(),
        user,
        root,
        daemons: DAEMONS.to_owned(),
        exe: crate::install_paths::hook_binary_path(),
        env_path: sys.env.get("PATH").cloned().unwrap_or_default(),
        run: &launchctl,
        ops: &RealOps,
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
        if current_uid() == "0" {
            return CommandResult::fail(vec![
                "run `bfm service` without sudo; it manages your own systemd user unit".to_owned(),
            ]);
        }
        let linux = super::systemd::Linux {
            home: sys.home.clone(),
            user: current_user(sys),
            exe: crate::install_paths::hook_binary_path(),
            env_path,
            run: &super::systemd::exec,
            ops: &RealOps,
        };
        let boot = argv.iter().any(|a| a == "--boot");
        return match super::systemd::run(cfg, sub, boot, config_path, &linux).await {
            Some(done) => done,
            None => {
                let mut e = vec![format!("unknown service command: {}", sub.unwrap_or(""))];
                e.extend(usage());
                CommandResult::fail(e)
            }
        };
    }
    match real_ctx(sys) {
        Ok(ctx) => run_service_with(cfg, argv, config_path, &ctx).await,
        Err(e) => CommandResult::fail(vec![e]),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::daemon::{Health, Ops};

    #[derive(Default)]
    struct NoOps {
        listening: bool,
        clock: AtomicU64,
    }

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
            !self.listening
        }
        fn log_tail(&self, _l: &str) -> Vec<String> {
            Vec::new()
        }
        fn now(&self) -> f64 {
            self.clock.fetch_add(5_000, Ordering::SeqCst) as f64
        }
        async fn wait(&self, _ms: u64) {}
    }

    struct Fake {
        gui: bool,
        loaded: Mutex<Vec<String>>,
        seen: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(gui: bool, loaded: &[String]) -> Self {
            Self {
                gui,
                loaded: Mutex::new(loaded.to_vec()),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn call(&self, a: &[String]) -> Exec {
            self.seen
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .push(a.join(" "));
            let mut set = self.loaded.lock().unwrap_or_else(|e| panic!("{e}"));
            let status = match a[0].as_str() {
                "print" => i32::from(!(set.contains(&a[1]) || (self.gui && a[1] == "gui/501"))),
                "bootout" => {
                    set.retain(|l| *l != a[1]);
                    0
                }
                "bootstrap" => {
                    let label = Path::new(&a[2])
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    set.push(format!("{}/{label}", a[1]));
                    0
                }
                _ => 0,
            };
            Exec {
                status: Some(status),
                stdout: String::new(),
                stderr: String::new(),
            }
        }

        fn saw(&self, line: &str) -> bool {
            self.seen
                .lock()
                .map(|s| s.iter().any(|l| l == line))
                .unwrap_or(false)
        }

        fn has(&self, target: &str) -> bool {
            self.loaded
                .lock()
                .map(|s| s.iter().any(|l| l == target))
                .unwrap_or(false)
        }
    }

    fn temp() -> String {
        let p = std::env::temp_dir().join(format!("bfm-svc-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(p.join("Library/LaunchAgents"));
        let _ = std::fs::create_dir_all(p.join("daemons"));
        let _ = std::fs::create_dir_all(p.join("data/logs"));
        p.to_string_lossy().into_owned()
    }

    fn ctx<'a>(
        home: &str,
        root: bool,
        user: &str,
        run: &'a (dyn Fn(&[String]) -> Exec + Sync),
        ops: &'a NoOps,
    ) -> SvcCtx<'a, NoOps> {
        SvcCtx {
            home: home.to_owned(),
            uid: "501".to_owned(),
            gid: Some(20),
            user: user.to_owned(),
            group: "staff".to_owned(),
            root,
            daemons: format!("{home}/daemons"),
            exe: "/opt/bin/bfm".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run,
            ops,
        }
    }

    fn cfg(home: &str) -> Config {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_or(0, |a| a.port());
        let raw = bfm_core::toml_json::parse(&format!(
            "storage_driver = \"postgres\"\ndatabase_url = \"postgres://u@127.0.0.1:1/x\"\nembedding_api_key = \"sk\"\nlisten_port = {port}\ndata_dir = \"{home}/data\"\n"
        ))
        .unwrap_or_else(|e| panic!("{e}"));
        bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), home)
            .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_agent_loads_in_desktop_and_background_sessions_and_the_daemon_names_its_user() {
        let unit = |owner| Unit {
            exe: "/opt/bfm",
            config: "/etc/a&b/bfm.toml",
            log: "/var/log/s.log",
            path: "/usr/bin:/bin",
            home: "/Users/x",
            owner,
        };
        let agent = render_plist(&unit(None));
        assert!(agent.contains("<key>Label</key><string>com.superaligned.bfm.server</string>"));
        assert!(agent.contains("<key>LimitLoadToSessionType</key>\n  <array>\n    <string>Aqua</string>\n    <string>Background</string>\n  </array>"));
        assert!(agent.contains("    <string>/opt/bfm</string>\n    <string>serve</string>\n    <string>--config</string>\n    <string>/etc/a&amp;b/bfm.toml</string>"));
        assert!(agent.contains("<key>WorkingDirectory</key><string>/etc/a&amp;b</string>"));
        assert!(agent.contains("<key>HOME</key><string>/Users/x</string>"));
        assert!(!agent.contains("UserName"));
        assert!(agent.ends_with("</plist>\n"));
        let daemon = render_plist(&unit(Some(("rob", "staff"))));
        assert!(daemon.contains("<key>UserName</key><string>rob</string>"));
        assert!(daemon.contains("<key>GroupName</key><string>staff</string>"));
        assert!(!daemon.contains("LimitLoadToSessionType"));
        assert_eq!(
            plist_path("/Users/x"),
            "/Users/x/Library/LaunchAgents/com.superaligned.bfm.server.plist"
        );
        assert_eq!(
            daemon_path(DAEMONS),
            "/Library/LaunchDaemons/com.superaligned.bfm.server.plist"
        );
    }

    #[test]
    fn launchctl_print_output_yields_state_and_pid() {
        let out = "com.superaligned.bfm.server = {\n\tstate = running\n\tpid = 4711\n}";
        assert_eq!(parse_print(out), (Some("running".to_owned()), Some(4711)));
        assert_eq!(parse_print("nothing"), (None, None));
    }

    #[test]
    fn only_plain_account_names_resolve() {
        assert!(target_of("").is_none());
        assert!(target_of("a b").is_none());
        assert!(target_of("x;rm").is_none());
        let me = super::super::systemd::exec("id", &["-un"])
            .stdout
            .trim()
            .to_owned();
        let t = target_of(&me).unwrap_or_else(|| panic!("{me} did not resolve"));
        assert!(t.home.starts_with('/'), "{}", t.home);
        assert_eq!(t.uid, current_uid());
    }

    #[tokio::test]
    async fn without_a_desktop_session_install_loads_the_agent_in_the_user_domain() {
        let h = temp();
        let fake = Fake::new(false, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, false, "rob", &run, &ops);
        let r = run_service_with(&cfg(&h), &argv(&["install"]), "/x.toml", &c).await;
        assert!(
            fake.saw(&format!("bootstrap user/501 {}", plist_path(&h))),
            "{:?}",
            r.err
        );
        assert!(r.out.iter().any(|l| l == "domain: user/501"), "{:?}", r.out);
        assert!(r.out.iter().any(|l| l == BOOT_NOTE), "{:?}", r.out);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn with_a_desktop_session_install_loads_the_agent_in_the_gui_domain() {
        let h = temp();
        let fake = Fake::new(true, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, false, "rob", &run, &ops);
        let r = run_service_with(&cfg(&h), &argv(&["install"]), "/x.toml", &c).await;
        assert!(fake.has(&format!("gui/501/{LABEL}")), "{:?}", r.err);
        assert!(!r.out.iter().any(|l| l == BOOT_NOTE), "{:?}", r.out);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn install_boot_needs_sudo_from_a_real_account() {
        let h = temp();
        let fake = Fake::new(false, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let plain = ctx(&h, false, "rob", &run, &ops);
        let r = run_service_with(&cfg(&h), &argv(&["install", "--boot"]), "/x.toml", &plain).await;
        assert!(
            r.err[0].contains("sudo bfm service install --boot"),
            "{:?}",
            r.err
        );
        let root = ctx(&h, true, "", &run, &ops);
        let r = run_service_with(&cfg(&h), &argv(&["install", "--boot"]), "/x.toml", &root).await;
        assert!(r.err[0].contains("not as root"), "{:?}", r.err);
        let r = run_service_with(&cfg(&h), &argv(&["install"]), "/x.toml", &root).await;
        assert!(r.err[0].contains("without sudo"), "{:?}", r.err);
        assert!(!fake.saw(&format!("bootstrap system {}", daemon_path(&root.daemons))));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn install_boot_replaces_the_agent_with_a_system_daemon() {
        let h = temp();
        let _ = std::fs::write(
            plist_path(&h),
            "<key>PATH</key><string>/Users/rob/.local/bin:/usr/bin</string>",
        );
        let fake = Fake::new(false, &[format!("user/501/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, true, "rob", &run, &ops);
        let r = run_service_with(&cfg(&h), &argv(&["install", "--boot"]), "/x.toml", &c).await;
        let daemon = daemon_path(&c.daemons);
        assert!(fake.has(&format!("system/{LABEL}")), "{:?}", r.err);
        assert!(!fake.has(&format!("user/501/{LABEL}")));
        assert!(!Path::new(&plist_path(&h)).exists());
        let body = std::fs::read_to_string(&daemon).unwrap_or_default();
        assert!(body.contains("<key>UserName</key><string>rob</string>"));
        assert!(body.contains("<key>PATH</key><string>/Users/rob/.local/bin:/usr/bin</string>"));
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&daemon).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode.ok(), Some(0o644));
        assert!(
            r.out.iter().any(|l| l.contains("starts at boot")),
            "{:?}",
            r.out
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn status_restart_and_uninstall_find_the_system_daemon_and_ask_for_sudo() {
        let h = temp();
        let fake = Fake::new(false, &[format!("system/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let user = ctx(&h, false, "rob", &run, &ops);
        let _ = std::fs::write(daemon_path(&user.daemons), "x");
        let st = run_service_with(&cfg(&h), &argv(&["status"]), "/x.toml", &user).await;
        assert!(st.out.iter().any(|l| l == "domain: system"), "{:?}", st.out);
        let rs = run_service_with(&cfg(&h), &argv(&["restart"]), "/x.toml", &user).await;
        assert!(
            rs.err[0].contains("sudo bfm service restart"),
            "{:?}",
            rs.err
        );
        let un = run_service_with(&cfg(&h), &argv(&["uninstall"]), "/x.toml", &user).await;
        assert!(
            un.err[0].contains("sudo bfm service uninstall"),
            "{:?}",
            un.err
        );
        let root = ctx(&h, true, "rob", &run, &ops);
        let un = run_service_with(&cfg(&h), &argv(&["uninstall"]), "/x.toml", &root).await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!fake.has(&format!("system/{LABEL}")));
        assert!(!Path::new(&daemon_path(&root.daemons)).exists());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn status_restart_and_uninstall_follow_an_agent_still_loaded_under_the_old_label() {
        let h = temp();
        let _ = std::fs::write(old_plist_path(&h), "x");
        let fake = Fake::new(true, &[format!("gui/501/{OLD_LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, false, "rob", &run, &ops);
        let st = run_service_with(&cfg(&h), &argv(&["status"]), "/x.toml", &c).await;
        assert!(st.out[0].contains(OLD_LABEL), "{:?}", st.out);
        let rs = run_service_with(&cfg(&h), &argv(&["restart"]), "/x.toml", &c).await;
        assert!(rs.out[0].contains(OLD_LABEL), "{:?}", rs.out);
        assert!(fake.saw(&format!("kickstart -k gui/501/{OLD_LABEL}")));
        let un = run_service_with(&cfg(&h), &argv(&["uninstall"]), "/x.toml", &c).await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!Path::new(&old_plist_path(&h)).exists());
        assert!(!fake.has(&format!("gui/501/{OLD_LABEL}")));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn status_in_the_user_domain_says_it_will_not_survive_a_reboot() {
        let h = temp();
        let fake = Fake::new(false, &[format!("user/501/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, false, "rob", &run, &ops);
        let st = run_service_with(&cfg(&h), &argv(&["status"]), "/x.toml", &c).await;
        assert!(
            st.out.iter().any(|l| l == "domain: user/501"),
            "{:?}",
            st.out
        );
        assert!(st.out.iter().any(|l| l == BOOT_NOTE), "{:?}", st.out);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn doctor_says_when_the_service_is_not_loaded_or_not_listening() {
        let h = temp();
        let _ = std::fs::write(plist_path(&h), "x");
        let quiet = NoOps::default();
        let none = Fake::new(false, &[]);
        let run = |a: &[String]| none.call(a);
        let (_, err) = doctor_report(&cfg(&h), &ctx(&h, false, "rob", &run, &quiet)).await;
        assert!(err[0].contains("installed but not loaded"), "{err:?}");
        assert!(
            err[0].contains("sudo bfm service install --boot"),
            "{err:?}"
        );
        let up = Fake::new(true, &[format!("gui/501/{LABEL}")]);
        let run = |a: &[String]| up.call(a);
        let (_, err) = doctor_report(&cfg(&h), &ctx(&h, false, "rob", &run, &quiet)).await;
        assert!(err[0].contains("nothing listens for agents"), "{err:?}");
        assert!(err[0].contains("bfm service restart"), "{err:?}");
        let live = NoOps {
            listening: true,
            ..NoOps::default()
        };
        let (out, err) = doctor_report(&cfg(&h), &ctx(&h, false, "rob", &run, &live)).await;
        assert!(err.is_empty(), "{err:?}");
        assert!(
            out[0].contains("loaded in gui/501 and listening"),
            "{out:?}"
        );
        let _ = std::fs::remove_dir_all(&h);
    }
}
