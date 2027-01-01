use std::path::Path;

use superaligned_engine::core::compat::{Env, home_config, legacy_home_config};
use superaligned_engine::service::config::Config;

use crate::commands::{init, worker};
use crate::daemon::{
    Health, Ops, RealOps, await_answer, format_startup_lines, server_log_path, worker_log_path,
};
use crate::harness::aclp::{
    read_worker_aclp_listen_address, read_worker_aclp_port, worker_config_path,
};
use crate::result::CommandResult;
use crate::sys::Sys;

pub const LABEL: &str = "com.superaligned.server";
pub const WORKER_LABEL: &str = "com.superaligned.worker";
pub const LEGACY_LABEL: &str = "com.superaligned.bfm.server";
pub const LEGACY_WORKER_LABEL: &str = "com.superaligned.bfm.worker";
pub const BOOT_NOTE: &str =
    "Superaligned runs until the next reboot, then starts again when you log in to the desktop";
const POLL_MS: u64 = 100;
const START_TIMEOUT_MS: f64 = 30_000.0;
const UNLOAD_TIMEOUT_MS: f64 = 10_000.0;

pub fn usage() -> Vec<String> {
    crate::help::for_topic("service")
}

pub fn check_args(argv: &[String]) -> Option<CommandResult> {
    if crate::args::has(argv, "--help") || crate::args::has(argv, "-h") {
        return Some(CommandResult::ok(usage()));
    }
    let Some(sub) = argv.first().map(String::as_str) else {
        return Some(CommandResult {
            exit_code: 1,
            out: usage(),
            err: Vec::new(),
        });
    };
    if !matches!(
        sub,
        "install" | "uninstall" | "start" | "stop" | "restart" | "status"
    ) {
        let mut e = vec![format!("unknown service command: {sub}")];
        e.extend(usage());
        return Some(CommandResult::fail(e));
    }
    if let Err(err) = crate::args::parse_long(&argv[1..], &[], &[]) {
        let mut e = vec![err];
        e.extend(usage());
        return Some(CommandResult::fail(e));
    }
    None
}

pub(crate) async fn status_lines(explicit_config: Option<&str>, sys: &Sys) -> Vec<String> {
    if services_installed(sys) == (false, false) {
        return Vec::new();
    }
    let argv = ["status".to_owned()];
    if explicit_config.is_none() && crate::cloud::active(&sys.home).is_some() {
        return run_cloud_worker_service(&argv, sys).await.out;
    }
    match load_server_cfg(explicit_config, sys) {
        Ok((path, cfg)) => run_service(&cfg, &argv, &path, sys).await.out,
        Err(e) => vec![e],
    }
}

pub(crate) fn check_start_args(command: &str, argv: &[String]) -> Option<CommandResult> {
    let usage = || crate::help::for_topic(command);
    if crate::args::has(argv, "--help") || crate::args::has(argv, "-h") {
        return Some(CommandResult::ok(usage()));
    }
    let flag = if command == "start" {
        "--again"
    } else {
        "--remove"
    };
    let e = crate::args::parse_long(argv, &[], &[flag]).err()?;
    let mut err = vec![e];
    err.extend(usage());
    Some(CommandResult::fail(err))
}

pub(crate) fn action_of(command: &str, argv: &[String], is_cloud: bool, sys: &Sys) -> &'static str {
    match (command, argv.is_empty()) {
        ("start", true) if is_installed(is_cloud, sys) => "start",
        ("start", true) => "install",
        ("start", false) => "restart",
        (_, true) => "stop",
        (_, false) => "uninstall",
    }
}

fn is_installed(is_cloud: bool, sys: &Sys) -> bool {
    let (server, worker) = services_installed(sys);
    let (old_server, old_worker) = migration_state(sys);
    worker && !old_worker && (is_cloud || (server && !old_server))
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

pub const DISABLED_IN_TESTS: &str = "service manager disabled in tests";

pub fn launchctl(args: &[String]) -> Exec {
    if cfg!(test) {
        return Exec {
            status: None,
            stdout: String::new(),
            stderr: DISABLED_IN_TESTS.to_owned(),
        };
    }
    match crate::platform::command("launchctl").args(args).output() {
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
    crate::platform::command("id")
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

pub fn worker_plist_path(home: &str) -> String {
    plist_of(home, WORKER_LABEL)
}

#[must_use]
pub fn find_worker_binary(exe: &str, env_path: &str) -> Option<String> {
    let name = if cfg!(windows) {
        "superaligned-worker.exe"
    } else {
        "superaligned-worker"
    };
    if let Some(parent) = Path::new(exe).parent()
        && !parent.as_os_str().is_empty()
    {
        let beside = parent.join(name);
        if crate::platform::is_executable(&beside) {
            return Some(beside.to_string_lossy().into_owned());
        }
    }
    crate::platform::find_bin("superaligned-worker", env_path)
        .map(|found| found.to_string_lossy().into_owned())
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
}

fn render_plist_for(label: &str, args: &[&str], u: &Unit<'_>) -> String {
    let dir = Path::new(u.config)
        .parent()
        .map_or_else(|| ".".to_owned(), |p| p.to_string_lossy().into_owned());
    let mut v: Vec<String> = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_owned(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_owned(),
        r#"<plist version="1.0">"#.to_owned(),
        "<dict>".to_owned(),
        format!("  <key>Label</key><string>{label}</string>"),
        "  <key>LimitLoadToSessionType</key>".to_owned(),
        "  <array>".to_owned(),
        "    <string>Aqua</string>".to_owned(),
        "    <string>Background</string>".to_owned(),
        "  </array>".to_owned(),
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

pub fn render_plist(u: &Unit<'_>) -> String {
    render_plist_for(LABEL, &[u.exe, "serve", "--config", u.config], u)
}

pub fn render_worker_plist(u: &Unit<'_>) -> String {
    render_plist_for(WORKER_LABEL, &[u.exe, "--config", u.config], u)
}

pub(crate) fn res(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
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

pub fn locate_label(
    uid: &str,
    label: &'static str,
    run: &(dyn Fn(&[String]) -> Exec + Sync),
) -> Option<(String, &'static str)> {
    [gui(uid), user_domain(uid)]
        .into_iter()
        .find(|d| ok(&printed(run, &format!("{d}/{label}"))))
        .map(|d| (d, label))
}

pub fn locate(
    uid: &str,
    run: &(dyn Fn(&[String]) -> Exec + Sync),
) -> Option<(String, &'static str)> {
    locate_label(uid, LABEL, run).or_else(|| locate_label(uid, LEGACY_LABEL, run))
}

pub fn locate_worker(
    uid: &str,
    run: &(dyn Fn(&[String]) -> Exec + Sync),
) -> Option<(String, &'static str)> {
    locate_label(uid, WORKER_LABEL, run).or_else(|| locate_label(uid, LEGACY_WORKER_LABEL, run))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn first_xml_string(after: &str) -> Option<String> {
    let start = after.find("<string>")? + "<string>".len();
    let rest = &after[start..];
    let end = rest.find("</string>")?;
    Some(unescape_xml(rest[..end].trim()))
}

fn plist_program(raw: &str) -> Option<String> {
    if let Some(pa) = raw.find("<key>ProgramArguments</key>") {
        let after_pa = &raw[pa + "<key>ProgramArguments</key>".len()..];
        if let Some(arr_start) = after_pa.find("<array>") {
            let inside = &after_pa[arr_start + "<array>".len()..];
            let block = inside.find("</array>").map_or(inside, |end| &inside[..end]);
            if let Some(prog) = first_xml_string(block) {
                return Some(prog);
            }
        }
    }
    let pk = raw.find("<key>Program</key>")?;
    let after_pk = &raw[pk + "<key>Program</key>".len()..];
    let block = after_pk
        .find("<key>")
        .map_or(after_pk, |end| &after_pk[..end]);
    first_xml_string(block)
}

fn plist_args(raw: &str) -> Vec<String> {
    let Some(pa) = raw.find("<key>ProgramArguments</key>") else {
        return Vec::new();
    };
    let after = &raw[pa + "<key>ProgramArguments</key>".len()..];
    let Some(start) = after.find("<array>") else {
        return Vec::new();
    };
    let inside = &after[start + "<array>".len()..];
    let block = inside.find("</array>").map_or(inside, |end| &inside[..end]);
    block
        .split("<string>")
        .skip(1)
        .filter_map(|s| s.split_once("</string>"))
        .map(|(v, _)| unescape_xml(v.trim()))
        .collect()
}

pub(crate) fn plist_config_path(raw: &str) -> Option<String> {
    plist_args(raw)
        .windows(2)
        .find(|w| w[0] == "--config")
        .map(|w| w[1].clone())
}

pub fn installed_config(home: &str) -> Option<String> {
    [plist_path(home), plist_of(home, LEGACY_LABEL)]
        .iter()
        .find_map(|p| plist_config_path(&std::fs::read_to_string(p).ok()?))
}

pub(crate) fn is_legacy_binary_path(bin: &str) -> bool {
    let name = bin
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .map(str::to_ascii_lowercase);
    matches!(
        name.as_deref(),
        Some("bfm" | "bfm.exe" | "bfm-worker" | "bfm-worker.exe")
    )
}

fn plist_uses_legacy_binary(path: &str) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| plist_program(&raw))
        .is_some_and(|p| is_legacy_binary_path(&p))
}

pub(crate) fn unit_uses_legacy_home_config(unit: &str, home: &str) -> bool {
    let legacy = legacy_home_config(home);
    unit.contains(&legacy)
        && !(Path::new(&legacy).exists() && Path::new(&home_config(home)).exists())
}

fn plist_uses_legacy_home_config(path: &str, home: &str) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|raw| unit_uses_legacy_home_config(&unescape_xml(&raw), home))
}

fn print_program(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|l| {
        l.trim_start()
            .strip_prefix("program = ")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
    })
}

fn loaded_agent_uses_legacy_binary<O: Ops>(c: &SvcCtx<'_, O>, domain: &str, label: &str) -> bool {
    if plist_uses_legacy_binary(&plist_of(&c.home, label)) {
        return true;
    }
    let info = printed(c.run, &format!("{domain}/{label}")).stdout;
    print_plist_path(&info).is_some_and(|p| plist_uses_legacy_binary(&p))
        || print_program(&info).is_some_and(|p| is_legacy_binary_path(&p))
}

pub fn needs_server_migration<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    locate_label(&c.uid, LEGACY_LABEL, c.run).is_some()
        || plist_uses_legacy_home_config(&plist_path(&c.home), &c.home)
        || locate(&c.uid, c.run)
            .is_some_and(|(d, l)| l == LEGACY_LABEL || loaded_agent_uses_legacy_binary(c, &d, l))
}

pub fn needs_worker_migration<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    locate_label(&c.uid, LEGACY_WORKER_LABEL, c.run).is_some()
        || locate_worker(&c.uid, c.run).is_some_and(|(d, l)| {
            l == LEGACY_WORKER_LABEL || loaded_agent_uses_legacy_binary(c, &d, l)
        })
}

pub fn detect_loaded<O: Ops>(c: &SvcCtx<'_, O>) -> (bool, bool, bool) {
    let plist = plist_path(&c.home);
    let legacy_plist = plist_of(&c.home, LEGACY_LABEL);
    let worker_plist = worker_plist_path(&c.home);
    let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
    let srv = find(c);
    let worker = locate_worker(&c.uid, c.run);
    let srv_loaded =
        (Path::new(&plist).exists() || Path::new(&legacy_plist).exists()) && srv.is_some();
    let worker_loaded = (Path::new(&worker_plist).exists()
        || Path::new(&legacy_worker_plist).exists())
        && worker.is_some();
    let legacy = needs_server_migration(c) || needs_worker_migration(c);
    (srv_loaded, worker_loaded, legacy)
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

async fn bootout_all_domains<O: Ops>(c: &SvcCtx<'_, O>, label: &str) -> bool {
    let mut gone = true;
    for d in [gui(&c.uid), user_domain(&c.uid)] {
        if loaded(c, &d, label) {
            gone &= bootout_label(c, &d, label).await;
        }
    }
    gone
}

async fn bootout_agents<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    let mut gone = bootout_all_domains(c, LABEL).await;
    gone &= bootout_all_domains(c, LEGACY_LABEL).await;
    gone
}

pub(crate) fn absolute(config_path: &str) -> String {
    std::path::absolute(config_path)
        .unwrap_or_else(|_| config_path.into())
        .to_string_lossy()
        .into_owned()
}

async fn answered<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>, mut out: Vec<String>) -> CommandResult {
    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await == Health::Answering {
        out.push(format!(
            "Superaligned listening on {}:{}",
            cfg.listen_address, cfg.listen_port
        ));
        return res(0, out, Vec::new());
    }
    res(
        1,
        out,
        vec![format!(
            "server ({LABEL}) is loaded but nothing answered on {}:{}; check {}",
            cfg.listen_address,
            cfg.listen_port,
            server_log_path(&c.home)
        )],
    )
}

async fn install<O: Ops>(cfg: &Config, config_path: &str, c: &SvcCtx<'_, O>) -> CommandResult {
    let target = absolute(config_path);
    let log_path = server_log_path(&c.home);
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
    });
    if let Err(e) = crate::private_file::write_private(&plist, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }
    if !bootout_agents(c).await {
        return res(
            1,
            vec![format!("wrote {plist}")],
            vec![format!("the previous {LABEL} did not unload in time")],
        );
    }
    let _ = std::fs::remove_file(plist_of(&c.home, LEGACY_LABEL));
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
    let mut result = answered(cfg, c, out).await;
    if result.exit_code != 0 {
        return result;
    }
    if let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) {
        if let Err(e) = install_worker(cfg, &worker_exe, &domain, c, &mut result.out).await {
            return res(
                1,
                result.out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({WORKER_LABEL}) failed to start: {e}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    worker_log_path(&c.home)
                )],
            );
        }
    } else {
        let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
        if locate_label(&c.uid, LEGACY_WORKER_LABEL, c.run).is_some()
            || Path::new(&legacy_worker_plist).exists()
        {
            if !bootout_all_domains(c, LEGACY_WORKER_LABEL).await {
                return res(
                    1,
                    result.out,
                    vec![format!(
                        "the previous {LEGACY_WORKER_LABEL} did not unload in time"
                    )],
                );
            }
            let _ = std::fs::remove_file(&legacy_worker_plist);
        }
    }
    result
}

async fn install_worker<O: Ops>(
    cfg: &Config,
    worker_exe: &str,
    domain: &str,
    c: &SvcCtx<'_, O>,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    let _ = init::ensure_worker_config(&c.home, listen_port, false)?;
    let worker_cfg = absolute(&worker_config_path(&c.home).to_string_lossy());
    let worker_log = worker_log_path(&c.home);
    let worker_plist = worker_plist_path(&c.home);
    for p in [&worker_log, &worker_plist] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let body = render_worker_plist(&Unit {
        exe: worker_exe,
        config: &worker_cfg,
        log: &worker_log,
        path: &c.env_path,
        home: &c.home,
    });
    crate::private_file::write_private(&worker_plist, &body).map_err(|e| e.to_string())?;
    if !bootout_all_domains(c, WORKER_LABEL).await
        || !bootout_all_domains(c, LEGACY_WORKER_LABEL).await
    {
        return Err(format!(
            "the previous {WORKER_LABEL} did not unload in time"
        ));
    }
    let _ = std::fs::remove_file(plist_of(&c.home, LEGACY_WORKER_LABEL));
    let boot = (c.run)(&[
        "bootstrap".to_owned(),
        domain.to_owned(),
        worker_plist.clone(),
    ]);
    if !ok(&boot) {
        return Err(format!(
            "launchctl bootstrap {domain} ({WORKER_LABEL}) failed: {}",
            boot.stderr.trim()
        ));
    }
    let aclp_port = read_worker_aclp_port(&c.home);
    out.push(format!("installed {WORKER_LABEL}"));
    out.push(format!("worker agent: {worker_plist}"));
    out.push(format!("worker config: {worker_cfg}"));
    out.push(format!("worker log: {worker_log}"));
    out.push(format!("worker port: {aclp_port}"));
    Ok(())
}

async fn uninstall<O: Ops>(c: &SvcCtx<'_, O>) -> CommandResult {
    let gone = bootout_agents(c).await;
    let plist = plist_path(&c.home);
    let _ = std::fs::remove_file(&plist);
    let _ = std::fs::remove_file(plist_of(&c.home, LEGACY_LABEL));

    let worker_plist = worker_plist_path(&c.home);
    let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
    let has_worker = Path::new(&worker_plist).exists()
        || Path::new(&legacy_worker_plist).exists()
        || locate_worker(&c.uid, c.run).is_some();
    let worker_gone = if has_worker {
        let mut g = bootout_all_domains(c, WORKER_LABEL).await;
        g &= bootout_all_domains(c, LEGACY_WORKER_LABEL).await;
        let _ = std::fs::remove_file(&worker_plist);
        let _ = std::fs::remove_file(&legacy_worker_plist);
        g
    } else {
        true
    };

    let mut out = Vec::new();
    let mut err = Vec::new();
    if gone {
        out.push(format!("removed {LABEL}"));
    } else {
        err.push(format!(
            "{LABEL} is still loaded; it will not return after a reboot"
        ));
    }
    out.push(format!("agent: {plist} (deleted)"));
    if has_worker {
        if worker_gone {
            out.push(format!("removed {WORKER_LABEL}"));
        } else {
            err.push(format!(
                "{WORKER_LABEL} is still loaded; it will not return after a reboot"
            ));
        }
        out.push(format!("worker agent: {worker_plist} (deleted)"));
    }
    res(u32::from(!err.is_empty()), out, err)
}

fn kickstart_args(target: String, kill_existing: bool) -> Vec<String> {
    if kill_existing {
        vec!["kickstart".to_owned(), "-k".to_owned(), target]
    } else {
        vec!["kickstart".to_owned(), target]
    }
}

async fn start_or_restart<O: Ops>(
    cfg: &Config,
    config_path: &str,
    c: &SvcCtx<'_, O>,
    kill_existing: bool,
) -> CommandResult {
    let srv = find(c);
    let worker = locate_worker(&c.uid, c.run);
    let worker_plist = worker_plist_path(&c.home);
    let pending_worker_legacy = srv.is_some()
        && worker.is_none()
        && Path::new(&worker_plist).exists()
        && plist_uses_legacy_binary(&worker_plist);
    if needs_server_migration(c) || needs_worker_migration(c) || pending_worker_legacy {
        return install(cfg, config_path, c).await;
    }
    let plist = plist_path(&c.home);
    let (action, past) = if kill_existing {
        ("restart", "restarted")
    } else {
        ("start", "started")
    };
    let (domain, label, srv_past) = match srv {
        Some((d, label)) => {
            let kicked = (c.run)(&kickstart_args(format!("{d}/{label}"), kill_existing));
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
            (d, label, past)
        }
        None if Path::new(&plist).exists() => {
            let d = agent_domain(c);
            let boot = (c.run)(&["bootstrap".to_owned(), d.clone(), plist]);
            if !ok(&boot) {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "launchctl bootstrap {d} failed: {}",
                        boot.stderr.trim()
                    )],
                );
            }
            (d, LABEL, "started")
        }
        None => {
            return res(
                1,
                Vec::new(),
                vec![format!(
                    "{LABEL} is not installed. Run `superaligned start` first."
                )],
            );
        }
    };
    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await != Health::Answering {
        return res(
            1,
            vec![format!("{srv_past} {label}")],
            vec![format!(
                "nothing answered on {}:{}; check {}",
                cfg.listen_address,
                cfg.listen_port,
                server_log_path(&c.home)
            )],
        );
    }
    let mut out = vec![
        format!("{srv_past} {label}"),
        format!(
            "Superaligned listening on {}:{}",
            cfg.listen_address, cfg.listen_port
        ),
    ];
    if let Some((w_domain, w_label)) = locate_worker(&c.uid, c.run) {
        let w_kicked = (c.run)(&kickstart_args(
            format!("{w_domain}/{w_label}"),
            kill_existing,
        ));
        if !ok(&w_kicked) {
            return res(
                1,
                out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({w_label}) failed to {action}: {}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    w_kicked.stderr.trim(),
                    worker_log_path(&c.home)
                )],
            );
        }
        out.push(format!("{past} {w_label}"));
    } else if Path::new(&worker_plist).exists() {
        let w_boot = (c.run)(&["bootstrap".to_owned(), domain, worker_plist]);
        if !ok(&w_boot) {
            return res(
                1,
                out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({WORKER_LABEL}) failed to start: {}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    w_boot.stderr.trim(),
                    worker_log_path(&c.home)
                )],
            );
        }
        out.push(format!("started {WORKER_LABEL}"));
    }
    res(0, out, Vec::new())
}

async fn stop<O: Ops>(c: &SvcCtx<'_, O>) -> CommandResult {
    let plist = plist_path(&c.home);
    let legacy_plist = plist_of(&c.home, LEGACY_LABEL);
    let worker_plist = worker_plist_path(&c.home);
    let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
    let has_server =
        Path::new(&plist).exists() || Path::new(&legacy_plist).exists() || find(c).is_some();
    let has_worker = Path::new(&worker_plist).exists()
        || Path::new(&legacy_worker_plist).exists()
        || locate_worker(&c.uid, c.run).is_some();
    if !has_server && !has_worker {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{LABEL} is not installed. Run `superaligned start` first."
            )],
        );
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    if has_worker {
        let mut worker_gone = bootout_all_domains(c, WORKER_LABEL).await;
        worker_gone &= bootout_all_domains(c, LEGACY_WORKER_LABEL).await;
        if worker_gone {
            out.push(format!("stopped {WORKER_LABEL}"));
        } else {
            err.push(format!("{WORKER_LABEL} did not stop in time"));
        }
    }
    if has_server {
        if bootout_agents(c).await {
            out.push(format!("stopped {LABEL}"));
        } else {
            err.push(format!("{LABEL} did not stop in time"));
        }
    }
    res(u32::from(!err.is_empty()), out, err)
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

async fn append_worker_status<O: Ops>(c: &SvcCtx<'_, O>, out: &mut Vec<String>) -> Option<bool> {
    let worker_plist = worker_plist_path(&c.home);
    let found = locate_worker(&c.uid, c.run);
    if found.is_none() && !Path::new(&worker_plist).exists() {
        return None;
    }
    let port = read_worker_aclp_port(&c.home);
    let addr = read_worker_aclp_listen_address(&c.home);
    let Some((domain, label)) = found else {
        out.push(format!(
            "worker: {WORKER_LABEL} is not running (port {port})"
        ));
        out.push(format!("worker agent: {worker_plist}"));
        return Some(false);
    };
    let (state, pid) = parse_print(&printed(c.run, &format!("{domain}/{label}")).stdout);
    let running = state.as_deref() == Some("running") || !c.ops.free(&addr, port).await;
    out.push(if running {
        format!("worker: {label} is running (port {port})")
    } else {
        format!("worker: {label} is not running (port {port})")
    });
    out.push(format!(
        "worker state: {}",
        state.unwrap_or_else(|| "unknown".to_owned())
    ));
    out.push(format!(
        "worker pid: {}",
        pid.map_or("none".to_owned(), |p| p.to_string())
    ));
    out.push(format!("worker log: {}", worker_log_path(&c.home)));
    Some(running)
}

fn has_gui_session<O: Ops>(c: &SvcCtx<'_, O>) -> bool {
    ok(&printed(c.run, &gui(&c.uid)))
}

fn missing_gui_session_lines(uid: &str) -> [String; 2] {
    [
        format!(
            "no macOS GUI login session for uid {uid} (gui/{uid} is unavailable, e.g. only SSH/tmux is left after logout); LaunchAgents stopped with it"
        ),
        format!(
            "run `superaligned start` to load them into user/{uid} now ({BOOT_NOTE}), or log in at the desktop and run it there"
        ),
    ]
}

async fn status<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> CommandResult {
    let Some((domain, label)) = find(c) else {
        let mut out = vec![
            format!("{LABEL} is not loaded"),
            format!("agent: {}", plist_path(&c.home)),
        ];
        let server_installed = Path::new(&plist_path(&c.home)).exists();
        let gui_missing = !has_gui_session(c);
        let mut gui_hint_printed = false;
        if server_installed {
            if gui_missing {
                out.extend(missing_gui_session_lines(&c.uid));
                gui_hint_printed = true;
            } else {
                out.push("it is installed; run `superaligned start`".to_owned());
            }
        }
        let worker_ok = append_worker_status(c, &mut out).await;
        if !gui_hint_printed
            && worker_ok == Some(false)
            && locate_worker(&c.uid, c.run).is_none()
            && gui_missing
        {
            out.extend(missing_gui_session_lines(&c.uid));
        }
        return res(1, out, Vec::new());
    };
    let (state, pid) = parse_print(&printed(c.run, &format!("{domain}/{label}")).stdout);
    let up = u16::try_from(cfg.listen_port).is_ok_and(|p| p > 0)
        && c.ops
            .probe(
                &cfg.listen_address,
                u16::try_from(cfg.listen_port).unwrap_or(0),
            )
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
        format!("log: {}", server_log_path(&c.home)),
    ];
    if up
        && let Ok(port) = u16::try_from(cfg.listen_port)
        && let Some(info) = c.ops.startup(&cfg.listen_address, port).await
    {
        out.extend(format_startup_lines(&info));
    }
    if domain.starts_with("user/") {
        out.push(BOOT_NOTE.to_owned());
    }
    let worker_ok = append_worker_status(c, &mut out).await.unwrap_or(true);
    if !worker_ok && locate_worker(&c.uid, c.run).is_none() && !has_gui_session(c) {
        out.extend(missing_gui_session_lines(&c.uid));
    }
    res(u32::from(!up || !worker_ok), out, Vec::new())
}

fn print_plist_path(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|l| {
        l.trim_start()
            .strip_prefix("path = ")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
    })
}

fn doctor_unloaded_error<O: Ops>(c: &SvcCtx<'_, O>, detail: &str) -> Vec<String> {
    if has_gui_session(c) {
        vec![format!("service: {detail}; run `superaligned start`")]
    } else {
        let [why, how] = missing_gui_session_lines(&c.uid);
        vec![
            format!("service: {detail}; {why}"),
            format!("service: {how}"),
        ]
    }
}

pub async fn doctor_report<O: Ops>(cfg: &Config, c: &SvcCtx<'_, O>) -> (Vec<String>, Vec<String>) {
    let plist = plist_path(&c.home);
    let legacy_plist = plist_of(&c.home, LEGACY_LABEL);
    let worker_plist = worker_plist_path(&c.home);
    let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
    let worker_installed =
        Path::new(&worker_plist).exists() || Path::new(&legacy_worker_plist).exists();
    let active_plist = if Path::new(&plist).exists() {
        Some(plist)
    } else if Path::new(&legacy_plist).exists() {
        Some(legacy_plist)
    } else {
        None
    };
    let Some(active_plist) = active_plist else {
        if worker_installed && locate_worker(&c.uid, c.run).is_none() {
            return (
                Vec::new(),
                doctor_unloaded_error(c, &format!("{WORKER_LABEL} is installed but not loaded")),
            );
        }
        return (Vec::new(), Vec::new());
    };
    let expected = Path::new(&active_plist)
        .components()
        .collect::<std::path::PathBuf>();
    let loaded = find(c).filter(|(domain, label)| {
        let info = printed(c.run, &format!("{domain}/{label}")).stdout;
        print_plist_path(&info)
            .is_none_or(|p| Path::new(&p).components().collect::<std::path::PathBuf>() == expected)
    });
    let Some((domain, label)) = loaded else {
        return (
            Vec::new(),
            doctor_unloaded_error(
                c,
                &format!("{LABEL} is installed but not loaded, so agents get no memory"),
            ),
        );
    };
    let Ok(port) = u16::try_from(cfg.listen_port) else {
        let mut err = Vec::new();
        if worker_installed && locate_worker(&c.uid, c.run).is_none() {
            err.extend(doctor_unloaded_error(
                c,
                &format!("{WORKER_LABEL} is installed but not loaded"),
            ));
        }
        return (vec![format!("service: {label} is loaded in {domain}")], err);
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
            "service: {label} is loaded in {domain} but nothing listens for agents on {}:{port}; run `superaligned start --again` and check {}",
            cfg.listen_address,
            server_log_path(&c.home)
        ));
    }
    if domain.starts_with("user/") {
        out.push(format!("service: {BOOT_NOTE}"));
    }
    if worker_installed && locate_worker(&c.uid, c.run).is_none() {
        err.extend(doctor_unloaded_error(
            c,
            &format!("{WORKER_LABEL} is installed but not loaded"),
        ));
    }
    (out, err)
}

pub async fn run_service_with<O: Ops>(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    c: &SvcCtx<'_, O>,
) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    match argv.first().map(String::as_str) {
        Some("install") => install(cfg, config_path, c).await,
        Some("uninstall") => uninstall(c).await,
        Some("start") => start_or_restart(cfg, config_path, c, false).await,
        Some("stop") => stop(c).await,
        Some("restart") => start_or_restart(cfg, config_path, c, true).await,
        Some("status") => status(cfg, c).await,
        other => {
            let mut e = vec![format!("unknown service command: {}", other.unwrap_or(""))];
            e.extend(usage());
            CommandResult::fail(e)
        }
    }
}

pub fn restart_worker_only<O: Ops>(c: &SvcCtx<'_, O>) -> Result<(), String> {
    if needs_worker_migration(c) {
        return Err(
            "legacy worker service requires migration; run `superaligned start`".to_owned(),
        );
    }
    let Some((w_domain, w_label)) = locate_worker(&c.uid, c.run) else {
        return Err(format!("{WORKER_LABEL} is not loaded"));
    };
    let w_kicked = (c.run)(&[
        "kickstart".to_owned(),
        "-k".to_owned(),
        format!("{w_domain}/{w_label}"),
    ]);
    if ok(&w_kicked) {
        Ok(())
    } else {
        Err(format!(
            "launchctl kickstart ({w_label}) failed: {}",
            w_kicked.stderr.trim()
        ))
    }
}

pub fn restart_server_only<O: Ops>(c: &SvcCtx<'_, O>) -> Result<(), String> {
    if needs_server_migration(c) {
        return Err(
            "legacy server service requires migration; run `superaligned start`".to_owned(),
        );
    }
    let Some((domain, label)) = locate(&c.uid, c.run) else {
        return Err(format!("{LABEL} is not loaded"));
    };
    let kicked = (c.run)(&[
        "kickstart".to_owned(),
        "-k".to_owned(),
        format!("{domain}/{label}"),
    ]);
    if ok(&kicked) {
        Ok(())
    } else {
        Err(format!(
            "launchctl kickstart ({label}) failed: {}",
            kicked.stderr.trim()
        ))
    }
}

pub fn real_ctx(sys: &Sys) -> SvcCtx<'static, RealOps> {
    real_ctx_for(sys, crate::install_paths::hook_binary_path())
}

pub fn real_ctx_for(sys: &Sys, exe: String) -> SvcCtx<'static, RealOps> {
    let env_path = crate::platform::service_path(&sys.home, &exe, &sys.env);
    SvcCtx {
        home: sys.home.clone(),
        uid: current_uid(),
        exe,
        env_path,
        run: &launchctl,
        ops: &RealOps,
    }
}

pub(crate) async fn port_conflict<O: Ops>(
    home: &str,
    is_ours: bool,
    ops: &O,
) -> Option<CommandResult> {
    let addr = read_worker_aclp_listen_address(home);
    let port = read_worker_aclp_port(home);
    if is_ours || ops.probe(&addr, port).await == Health::Silent {
        return None;
    }
    Some(res(
        1,
        Vec::new(),
        vec![
            format!(
                "another program already answers on {addr}:{port}, so the worker was not installed"
            ),
            "if it is the Superaligned desktop app, its worker already saves your sessions; if not, stop it and run `superaligned start` again"
                .to_owned(),
        ],
    ))
}

async fn install_cloud_worker<O: Ops>(server_url: &str, c: &SvcCtx<'_, O>) -> CommandResult {
    let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) else {
        return res(
            1,
            Vec::new(),
            vec!["could not find superaligned-worker binary on PATH".to_owned()],
        );
    };
    let is_ours = locate_worker(&c.uid, c.run).is_some_and(|(d, l)| {
        parse_print(&printed(c.run, &format!("{d}/{l}")).stdout)
            .1
            .is_some()
    });
    if let Some(conflict) = port_conflict(&c.home, is_ours, c.ops).await {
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
    let worker_plist = worker_plist_path(&c.home);
    for p in [&worker_log, &worker_plist] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }
    let body = render_worker_plist(&Unit {
        exe: &worker_exe,
        config: &worker_cfg,
        log: &worker_log,
        path: &c.env_path,
        home: &c.home,
    });
    if let Err(e) = crate::private_file::write_private(&worker_plist, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }
    if !bootout_all_domains(c, WORKER_LABEL).await {
        return res(
            1,
            vec![format!("wrote {worker_plist}")],
            vec![format!(
                "the previous {WORKER_LABEL} did not unload in time"
            )],
        );
    }
    if !bootout_all_domains(c, LEGACY_WORKER_LABEL).await {
        return res(
            1,
            vec![format!("wrote {worker_plist}")],
            vec![format!(
                "the previous {LEGACY_WORKER_LABEL} did not unload in time"
            )],
        );
    }
    let _ = std::fs::remove_file(plist_of(&c.home, LEGACY_WORKER_LABEL));
    let domain = agent_domain(c);
    let boot = (c.run)(&["bootstrap".to_owned(), domain.clone(), worker_plist.clone()]);
    if !ok(&boot) {
        return res(
            1,
            vec![format!("wrote {worker_plist}")],
            vec![format!(
                "launchctl bootstrap {domain} ({WORKER_LABEL}) failed: {}",
                boot.stderr.trim()
            )],
        );
    }
    let aclp_port = read_worker_aclp_port(&c.home);
    let mut out = vec![
        format!("installed {WORKER_LABEL}"),
        format!("worker agent: {worker_plist}"),
        format!("worker config: {worker_cfg}"),
        format!("worker log: {worker_log}"),
        format!("worker port: {aclp_port}"),
    ];
    if domain.starts_with("user/") {
        out.push(BOOT_NOTE.to_owned());
    }
    res(0, out, Vec::new())
}

async fn start_or_restart_cloud_worker<O: Ops>(
    server_url: &str,
    c: &SvcCtx<'_, O>,
    kill_existing: bool,
) -> CommandResult {
    let worker_plist = worker_plist_path(&c.home);
    let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
    if needs_worker_migration(c)
        || Path::new(&legacy_worker_plist).exists()
        || (Path::new(&worker_plist).exists() && plist_uses_legacy_binary(&worker_plist))
    {
        return install_cloud_worker(server_url, c).await;
    }
    if let Some((w_domain, w_label)) = locate_label(&c.uid, WORKER_LABEL, c.run) {
        let kicked = (c.run)(&kickstart_args(
            format!("{w_domain}/{w_label}"),
            kill_existing,
        ));
        if !ok(&kicked) {
            return res(
                1,
                Vec::new(),
                vec![format!(
                    "launchctl kickstart ({w_label}) failed: {}",
                    kicked.stderr.trim()
                )],
            );
        }
        let past = if kill_existing {
            "restarted"
        } else {
            "started"
        };
        return res(0, vec![format!("{past} {w_label}")], Vec::new());
    }
    if Path::new(&worker_plist).exists() {
        let domain = agent_domain(c);
        let boot = (c.run)(&["bootstrap".to_owned(), domain, worker_plist]);
        if !ok(&boot) {
            return res(
                1,
                Vec::new(),
                vec![format!(
                    "launchctl bootstrap ({WORKER_LABEL}) failed: {}",
                    boot.stderr.trim()
                )],
            );
        }
        return res(0, vec![format!("started {WORKER_LABEL}")], Vec::new());
    }
    res(
        1,
        Vec::new(),
        vec![format!(
            "{WORKER_LABEL} is not installed. Run `superaligned start` first."
        )],
    )
}

pub async fn run_cloud_worker_service_with<O: Ops>(
    argv: &[String],
    server_url: &str,
    c: &SvcCtx<'_, O>,
) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let sub = argv.first().map(String::as_str).unwrap_or("");
    match sub {
        "install" => install_cloud_worker(server_url, c).await,
        "uninstall" => {
            let worker_plist = worker_plist_path(&c.home);
            let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
            let had_legacy = Path::new(&legacy_worker_plist).exists()
                || locate_label(&c.uid, LEGACY_WORKER_LABEL, c.run).is_some();
            let mut gone = bootout_all_domains(c, WORKER_LABEL).await;
            gone &= bootout_all_domains(c, LEGACY_WORKER_LABEL).await;
            let _ = std::fs::remove_file(&worker_plist);
            let _ = std::fs::remove_file(&legacy_worker_plist);
            let mut out = Vec::new();
            let mut err = Vec::new();
            if gone {
                out.push(format!("removed {WORKER_LABEL}"));
                if had_legacy {
                    out.push(format!("removed {LEGACY_WORKER_LABEL}"));
                }
            } else {
                err.push(format!(
                    "{WORKER_LABEL} is still loaded; it will not return after a reboot"
                ));
            }
            out.push(format!("worker agent: {worker_plist} (deleted)"));
            res(u32::from(!err.is_empty()), out, err)
        }
        "start" => start_or_restart_cloud_worker(server_url, c, false).await,
        "stop" => {
            let worker_plist = worker_plist_path(&c.home);
            let legacy_worker_plist = plist_of(&c.home, LEGACY_WORKER_LABEL);
            let has_worker = Path::new(&worker_plist).exists()
                || Path::new(&legacy_worker_plist).exists()
                || locate_worker(&c.uid, c.run).is_some();
            if !has_worker {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "{WORKER_LABEL} is not installed. Run `superaligned start` first."
                    )],
                );
            }
            let mut gone = bootout_all_domains(c, WORKER_LABEL).await;
            gone &= bootout_all_domains(c, LEGACY_WORKER_LABEL).await;
            if gone {
                res(0, vec![format!("stopped {WORKER_LABEL}")], Vec::new())
            } else {
                res(
                    1,
                    Vec::new(),
                    vec![format!("{WORKER_LABEL} did not stop in time")],
                )
            }
        }
        "restart" => start_or_restart_cloud_worker(server_url, c, true).await,
        "status" => {
            let mut out = Vec::new();
            let worker_ok = append_worker_status(c, &mut out).await.unwrap_or_else(|| {
                out.push(format!(
                    "worker: {WORKER_LABEL} is not installed (run `superaligned start`)"
                ));
                false
            });
            if !worker_ok
                && Path::new(&worker_plist_path(&c.home)).exists()
                && locate_worker(&c.uid, c.run).is_none()
                && !has_gui_session(c)
            {
                out.extend(missing_gui_session_lines(&c.uid));
            }
            res(u32::from(!worker_ok), out, Vec::new())
        }
        _ => {
            let mut e = vec![format!("unknown service command: {sub}")];
            e.extend(usage());
            res(1, Vec::new(), e)
        }
    }
}

pub(crate) fn worker_service_supported() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows"
    ))
}

pub(crate) fn services_installed(sys: &Sys) -> (bool, bool) {
    if cfg!(target_os = "macos") {
        let has = |label: &str| Path::new(&plist_of(&sys.home, label)).exists();
        (
            has(LABEL) || has(LEGACY_LABEL),
            has(WORKER_LABEL) || has(LEGACY_WORKER_LABEL),
        )
    } else if cfg!(target_os = "linux") {
        super::systemd::installed(&sys.home, &sys.env)
    } else if cfg!(target_os = "windows") {
        (
            super::windows_service::server_manifest_path(&sys.home).exists(),
            super::windows_service::worker_installed(&sys.home),
        )
    } else {
        (false, false)
    }
}

fn cloud_lines(url: &str, sys: &Sys) -> Vec<String> {
    let mut out = vec![format!("memory: in Superaligned Cloud ({url})")];
    let (has_server, has_worker) = services_installed(sys);
    if has_worker
        && let Ok(cfg) = worker::load_worker_config_summary_in(&sys.home, &Env::new())
        && !crate::cloud::is_cloud_target(Some(Path::new(&sys.home)), &cfg.server_url, &cfg.token)
    {
        out.push(format!(
            "the worker is set to send sessions to {}; run `superaligned use cloud` to change it",
            cfg.server_url
        ));
    }
    if has_server {
        out.push(
            "the local server stays as it is; to manage it, run `superaligned use local` first"
                .to_owned(),
        );
    }
    out
}

pub async fn run_cloud_worker_service(argv: &[String], sys: &Sys) -> CommandResult {
    let exe = crate::install_paths::hook_binary_path();
    run_cloud_worker_service_as(argv, sys, &exe).await
}

pub async fn run_cloud_worker_service_as(argv: &[String], sys: &Sys, exe: &str) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let Some(profile) = crate::cloud::load(&sys.home) else {
        return CommandResult::fail(vec![
            "Not signed in to Superaligned Cloud. Run `superaligned login` or `superaligned init`."
                .to_owned(),
        ]);
    };
    let cloud_url = profile.url;
    let sub = argv.first().map(String::as_str);
    let mut done = if cfg!(target_os = "macos") {
        run_cloud_worker_service_with(argv, &cloud_url, &real_ctx_for(sys, exe.to_owned())).await
    } else if cfg!(target_os = "linux") {
        let linux = super::systemd::real_ctx_for(sys, exe.to_owned());
        super::systemd::run_cloud_worker(sub, &cloud_url, &linux).await
    } else if cfg!(target_os = "windows") {
        let win = super::windows_service::real_ctx_for(sys, exe.to_owned());
        super::windows_service::run_cloud_worker(sub, &cloud_url, &win).await
    } else {
        return CommandResult::fail(vec![
            "background service management is only supported on macOS (launchd), Linux (systemd), and Windows (Task Scheduler); run `superaligned-worker` directly"
                .to_owned(),
        ]);
    };
    done.out.splice(0..0, cloud_lines(&cloud_url, sys));
    done
}

pub async fn run_service(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    let exe = crate::install_paths::hook_binary_path();
    run_service_as(cfg, argv, config_path, sys, &exe).await
}

pub async fn run_service_as(
    cfg: &Config,
    argv: &[String],
    config_path: &str,
    sys: &Sys,
    exe: &str,
) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    if cfg!(target_os = "macos") {
        return run_service_with(cfg, argv, config_path, &real_ctx_for(sys, exe.to_owned())).await;
    }
    if cfg!(target_os = "linux") {
        let sub = argv.first().map(String::as_str);
        let linux = super::systemd::real_ctx_for(sys, exe.to_owned());
        return match super::systemd::run(cfg, sub, config_path, &linux).await {
            Some(done) => done,
            None => {
                let mut e = vec![format!("unknown service command: {}", sub.unwrap_or(""))];
                e.extend(usage());
                CommandResult::fail(e)
            }
        };
    }
    if cfg!(target_os = "windows") {
        let sub = argv.first().map(String::as_str);
        let win = super::windows_service::real_ctx_for(sys, exe.to_owned());
        return match super::windows_service::run(cfg, sub, config_path, &win).await {
            Some(done) => done,
            None => {
                let mut e = vec![format!("unknown service command: {}", sub.unwrap_or(""))];
                e.extend(usage());
                CommandResult::fail(e)
            }
        };
    }
    CommandResult::fail(vec![
        "background service management is only supported on macOS (launchd), Linux (systemd), and Windows (Task Scheduler); run `superaligned start --here` and `superaligned-worker` directly"
            .to_owned(),
    ])
}

pub(crate) fn command_ok(res: CommandResult) -> Result<(), String> {
    if res.exit_code == 0 {
        Ok(())
    } else if res.err.is_empty() {
        Err(res.out.join("; "))
    } else {
        Err(res.err.join("; "))
    }
}

pub fn migration_state(sys: &Sys) -> (bool, bool) {
    if cfg!(target_os = "macos") {
        let ctx = real_ctx(sys);
        (needs_server_migration(&ctx), needs_worker_migration(&ctx))
    } else if cfg!(target_os = "linux") {
        let ctx = super::systemd::real_ctx(sys);
        (
            super::systemd::needs_server_migration(&ctx),
            super::systemd::needs_worker_migration(&ctx),
        )
    } else if cfg!(target_os = "windows") {
        (
            super::windows_service::needs_server_migration(&sys.home),
            super::windows_service::needs_worker_migration(&sys.home),
        )
    } else {
        (false, false)
    }
}

fn load_server_cfg(explicit_config: Option<&str>, sys: &Sys) -> Result<(String, Config), String> {
    let config_path = match explicit_config {
        Some(p) => p.to_owned(),
        None => superaligned_engine::service::config::read_config_path(&[], &sys.cwd, &sys.home)
            .map_err(|e| e.text().to_owned())?,
    };
    let cfg = superaligned_engine::service::config::load_config_file(&config_path, &sys.env, true)
        .map_err(|e| e.text().to_owned())?;
    Ok((config_path, cfg))
}

pub async fn restart_server_or_migrate(
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Result<(), String> {
    let (server_legacy, worker_legacy) = migration_state(sys);
    if server_legacy || worker_legacy {
        let (config_path, cfg) = load_server_cfg(explicit_config, sys)?;
        return command_ok(run_service(&cfg, &["install".to_owned()], &config_path, sys).await);
    }
    if cfg!(target_os = "macos") {
        restart_server_only(&real_ctx(sys))
    } else if cfg!(target_os = "linux") {
        super::systemd::restart_server_only(&super::systemd::real_ctx(sys))
    } else if cfg!(target_os = "windows") {
        super::windows_service::restart_server_only(&super::windows_service::real_ctx(sys)).await
    } else {
        Err(
            "background service management is not supported on this platform; restart `superaligned start --here` by hand"
                .to_owned(),
        )
    }
}

pub async fn restart_worker_or_migrate(
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Result<(), String> {
    let (server_legacy, worker_legacy) = migration_state(sys);
    if server_legacy || worker_legacy {
        if !server_legacy && explicit_config.is_none() && crate::cloud::active(&sys.home).is_some()
        {
            return command_ok(run_cloud_worker_service(&["install".to_owned()], sys).await);
        }
        let (config_path, cfg) = load_server_cfg(explicit_config, sys)?;
        return command_ok(run_service(&cfg, &["install".to_owned()], &config_path, sys).await);
    }
    if cfg!(target_os = "macos") {
        restart_worker_only(&real_ctx(sys))
    } else if cfg!(target_os = "linux") {
        super::systemd::restart_worker_only(&super::systemd::real_ctx(sys))
    } else if cfg!(target_os = "windows") {
        super::windows_service::restart_worker_only(&super::windows_service::real_ctx(sys)).await
    } else {
        Err(
            "background service management is not supported on this platform; restart `superaligned-worker` manually"
                .to_owned(),
        )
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
        answering: bool,
        clock: AtomicU64,
    }

    impl Ops for NoOps {
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            if self.answering {
                Health::Foreign
            } else {
                Health::Silent
            }
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            !self.listening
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
            let is_up = a[0] == "print" && set.contains(&a[1]);
            Exec {
                status: Some(status),
                stdout: if is_up {
                    "state = running\npid = 42\n"
                } else {
                    ""
                }
                .to_owned(),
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
        let p = std::env::temp_dir().join(format!("superaligned-svc-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(p.join("Library/LaunchAgents"));
        p.to_string_lossy().into_owned()
    }

    fn ctx<'a>(
        home: &str,
        run: &'a (dyn Fn(&[String]) -> Exec + Sync),
        ops: &'a NoOps,
    ) -> SvcCtx<'a, NoOps> {
        SvcCtx {
            home: home.to_owned(),
            uid: "501".to_owned(),
            exe: "/opt/bin/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run,
            ops,
        }
    }

    fn cfg() -> Config {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_or(0, |a| a.port());
        let raw = superaligned_engine::core::toml_json::parse(&format!(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = {port}\n"
        ))
        .unwrap_or_else(|e| panic!("{e}"));
        superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_config_path_is_read_back_from_the_agent() {
        let agent = render_plist(&Unit {
            exe: "/opt/superaligned",
            config: "/etc/a&b <c>/config.toml",
            log: "/var/log/s.log",
            path: "/usr/bin:/bin",
            home: "/Users/x",
        });
        assert_eq!(
            plist_config_path(&agent).as_deref(),
            Some("/etc/a&b <c>/config.toml")
        );
        assert_eq!(
            plist_config_path(
                "<plist><dict><key>ProgramArguments</key><array><string>/x</string><string>serve</string></array></dict></plist>"
            ),
            None
        );
    }

    #[test]
    fn the_agent_loads_in_desktop_and_background_sessions() {
        let agent = render_plist(&Unit {
            exe: "/opt/superaligned",
            config: "/etc/a&b/config.toml",
            log: "/var/log/s.log",
            path: "/usr/bin:/bin",
            home: "/Users/x",
        });
        assert!(agent.contains("<key>Label</key><string>com.superaligned.server</string>"));
        assert!(agent.contains("<key>LimitLoadToSessionType</key>\n  <array>\n    <string>Aqua</string>\n    <string>Background</string>\n  </array>"));
        assert!(agent.contains("    <string>/opt/superaligned</string>\n    <string>serve</string>\n    <string>--config</string>\n    <string>/etc/a&amp;b/config.toml</string>"));
        assert!(agent.contains("<key>WorkingDirectory</key><string>/etc/a&amp;b</string>"));
        assert!(agent.contains("<key>HOME</key><string>/Users/x</string>"));
        assert!(!agent.contains("UserName"));
        assert!(agent.ends_with("</plist>\n"));
        assert_eq!(
            plist_path("/Users/x").replace('\\', "/"),
            "/Users/x/Library/LaunchAgents/com.superaligned.server.plist"
        );
    }

    #[test]
    fn launchctl_print_output_yields_state_and_pid() {
        let out = "com.superaligned.server = {\n\tstate = running\n\tpid = 4711\n}";
        assert_eq!(parse_print(out), (Some("running".to_owned()), Some(4711)));
        assert_eq!(parse_print("nothing"), (None, None));
    }

    #[tokio::test]
    async fn without_a_desktop_session_install_loads_the_agent_in_the_user_domain() {
        let h = temp();
        let fake = Fake::new(false, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, &run, &ops);
        let r = run_service_with(&cfg(), &argv(&["install"]), "/x.toml", &c).await;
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
        let c = ctx(&h, &run, &ops);
        let r = run_service_with(&cfg(), &argv(&["install"]), "/x.toml", &c).await;
        assert!(fake.has(&format!("gui/501/{LABEL}")), "{:?}", r.err);
        assert!(!r.out.iter().any(|l| l == BOOT_NOTE), "{:?}", r.out);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn status_in_the_user_domain_says_it_will_not_survive_a_reboot() {
        let h = temp();
        let fake = Fake::new(false, &[format!("user/501/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, &run, &ops);
        let st = run_service_with(&cfg(), &argv(&["status"]), "/x.toml", &c).await;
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
        let (_, err) = doctor_report(&cfg(), &ctx(&h, &run, &quiet)).await;
        assert!(err[0].contains("installed but not loaded"), "{err:?}");
        let up = Fake::new(true, &[format!("gui/501/{LABEL}")]);
        let run = |a: &[String]| up.call(a);
        let (_, err) = doctor_report(&cfg(), &ctx(&h, &run, &quiet)).await;
        assert!(err[0].contains("nothing listens for agents"), "{err:?}");
        assert!(err[0].contains("superaligned start --again"), "{err:?}");
        let live = NoOps {
            listening: true,
            ..NoOps::default()
        };
        let (out, err) = doctor_report(&cfg(), &ctx(&h, &run, &live)).await;
        assert!(err.is_empty(), "{err:?}");
        assert!(
            out[0].contains("loaded in gui/501 and listening"),
            "{out:?}"
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn doctor_ignores_loaded_service_without_local_plist_or_for_other_home() {
        let h = temp();
        let quiet = NoOps::default();
        let up = Fake::new(true, &[format!("gui/501/{LABEL}")]);
        let run = |a: &[String]| up.call(a);
        let (out, err) = doctor_report(&cfg(), &ctx(&h, &run, &quiet)).await;
        assert!(out.is_empty(), "{out:?}");
        assert!(err.is_empty(), "{err:?}");

        let _ = std::fs::write(plist_path(&h), "x");
        let other = |a: &[String]| {
            let mut e = up.call(a);
            if a.first().map(String::as_str) == Some("print")
                && a.get(1).is_some_and(|t| t.ends_with(LABEL))
            {
                e.stdout = format!("path = /other/home/Library/LaunchAgents/{LABEL}.plist\n");
            }
            e
        };
        let (_, err) = doctor_report(&cfg(), &ctx(&h, &other, &quiet)).await;
        assert!(err[0].contains("installed but not loaded"), "{err:?}");
        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(unix)]
    struct LiveOps {
        worker_listening: bool,
    }

    #[cfg(unix)]
    impl Ops for LiveOps {
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            Health::Answering
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            !self.worker_listening
        }
        fn now(&self) -> f64 {
            0.0
        }
        async fn wait(&self, _ms: u64) {}
    }

    #[test]
    fn worker_plist_runs_superaligned_worker_with_config_and_worker_log() {
        let agent = render_worker_plist(&Unit {
            exe: "/opt/bin/superaligned-worker",
            config: "/Users/x/.superaligned/worker.toml",
            log: "/Users/x/.superaligned/logs/worker.log",
            path: "/usr/bin:/bin",
            home: "/Users/x",
        });
        assert!(agent.contains("<key>Label</key><string>com.superaligned.worker</string>"));
        assert!(agent.contains("    <string>/opt/bin/superaligned-worker</string>\n    <string>--config</string>\n    <string>/Users/x/.superaligned/worker.toml</string>"));
        assert!(agent.contains(
            "<key>StandardOutPath</key><string>/Users/x/.superaligned/logs/worker.log</string>"
        ));
        assert_eq!(
            worker_plist_path("/Users/x").replace('\\', "/"),
            "/Users/x/Library/LaunchAgents/com.superaligned.worker.plist"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unified_service_manages_worker_install_status_restart_and_uninstall() {
        use std::os::unix::fs::PermissionsExt as _;

        let h = temp();
        let bin = Path::new(&h).join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            find_worker_binary(&sa_exe.to_string_lossy(), ""),
            Some(worker_exe.to_string_lossy().into_owned())
        );

        let fake = Fake::new(true, &[]);
        let run = |a: &[String]| {
            let mut e = fake.call(a);
            if a.first().map(String::as_str) == Some("print")
                && a.get(1).is_some_and(|t| t.ends_with(WORKER_LABEL))
                && e.status == Some(0)
            {
                e.stdout = "state = running\npid = 9001\n".to_owned();
            }
            e
        };
        let ops = LiveOps {
            worker_listening: true,
        };
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &run,
            ops: &ops,
        };
        let config = cfg();

        let inst = run_service_with(&config, &argv(&["install"]), "/x.toml", &c).await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(Path::new(&plist_path(&h)).exists());
        assert!(Path::new(&worker_plist_path(&h)).exists());
        assert!(worker_config_path(&h).exists());
        assert!(fake.has(&format!("gui/501/{LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(inst.out.iter().any(|l| l.contains(WORKER_LABEL)));

        let st = run_service_with(&config, &argv(&["status"]), "/x.toml", &c).await;
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        let st_text = st.out.join("\n");
        assert!(
            st_text.contains("worker: com.superaligned.worker is running (port 8788)"),
            "{st_text}"
        );

        let rst = run_service_with(&config, &argv(&["restart"]), "/x.toml", &c).await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(fake.saw(&format!("kickstart -k gui/501/{LABEL}")));
        assert!(fake.saw(&format!("kickstart -k gui/501/{WORKER_LABEL}")));
        assert!(
            rst.out
                .iter()
                .any(|l| l == &format!("restarted {WORKER_LABEL}"))
        );

        let uninst = run_service_with(&config, &argv(&["uninstall"]), "/x.toml", &c).await;
        assert_eq!(uninst.exit_code, 0, "{:?}", uninst.err);
        assert!(!Path::new(&plist_path(&h)).exists());
        assert!(!Path::new(&worker_plist_path(&h)).exists());
        assert!(!fake.has(&format!("gui/501/{LABEL}")));
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(
            uninst
                .out
                .iter()
                .any(|l| l == &format!("removed {WORKER_LABEL}"))
        );

        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn cloud_worker_service_installs_only_worker_without_local_server() {
        let h = temp();
        let bin_dir = Path::new(&h).join("bin");
        let _ = std::fs::create_dir_all(&bin_dir);
        let worker_bin = bin_dir.join(if cfg!(windows) {
            "superaligned-worker.exe"
        } else {
            "superaligned-worker"
        });
        let _ = std::fs::write(&worker_bin, "#!/bin/sh\nexit 0\n");
        let _ = crate::platform::set_mode(&worker_bin, 0o755);

        let fake = Fake::new(true, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps {
            listening: true,
            ..Default::default()
        };
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: bin_dir
                .join(if cfg!(windows) {
                    "superaligned.exe"
                } else {
                    "superaligned"
                })
                .to_string_lossy()
                .into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &run,
            ops: &ops,
        };

        let inst = run_cloud_worker_service_with(
            &argv(&["install"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(!Path::new(&plist_path(&h)).exists());
        assert!(Path::new(&worker_plist_path(&h)).exists());
        let wcfg = std::fs::read_to_string(worker_config_path(&h)).unwrap_or_default();
        assert!(wcfg.contains("https://platform.superaligned.to"), "{wcfg}");
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(!fake.has(&format!("gui/501/{LABEL}")));

        let st = run_cloud_worker_service_with(
            &argv(&["status"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(st.exit_code, 0, "{:?}", st.out);

        let rst = run_cloud_worker_service_with(
            &argv(&["restart"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(fake.saw(&format!("kickstart -k gui/501/{WORKER_LABEL}")));

        let un = run_cloud_worker_service_with(
            &argv(&["uninstall"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!Path::new(&worker_plist_path(&h)).exists());
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));

        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn cloud_worker_leaves_the_local_server_alone_and_never_fights_for_the_port() {
        const URL: &str = "https://platform.superaligned.to";
        let h = temp();
        let name = if cfg!(windows) {
            "superaligned-worker.exe"
        } else {
            "superaligned-worker"
        };
        let worker_bin = Path::new(&h).join(name);
        std::fs::write(&worker_bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        let _ = crate::platform::set_mode(&worker_bin, 0o755);
        std::fs::write(plist_path(&h), "<plist/>").unwrap_or_else(|e| panic!("{e}"));

        let server = format!("gui/501/{LABEL}");
        let fake = Fake::new(true, std::slice::from_ref(&server));
        let run = |a: &[String]| fake.call(a);
        let busy = NoOps {
            listening: true,
            answering: true,
            ..Default::default()
        };
        let quiet = NoOps::default();
        let on = |ops| SvcCtx {
            env_path: h.clone(),
            ..ctx(&h, &run, ops)
        };

        let refused = run_cloud_worker_service_with(&argv(&["install"]), URL, &on(&busy)).await;
        assert_eq!(refused.exit_code, 1);
        assert!(refused.err[0].contains("127.0.0.1:8788"), "{refused:?}");
        assert!(refused.err[1].contains("desktop app"), "{refused:?}");
        assert!(!Path::new(&worker_plist_path(&h)).exists());
        let missing = run_cloud_worker_service_with(&argv(&["status"]), URL, &on(&quiet)).await;
        assert_eq!(missing.exit_code, 1);
        assert!(missing.out[0].contains("superaligned start"));

        for (sub, ops) in [
            ("install", &quiet),
            ("install", &busy),
            ("status", &busy),
            ("restart", &busy),
            ("stop", &busy),
            ("start", &quiet),
            ("uninstall", &quiet),
        ] {
            let done = run_cloud_worker_service_with(&argv(&[sub]), URL, &on(ops)).await;
            assert_eq!(done.exit_code, 0, "{sub}: {done:?}");
        }
        assert!(!Path::new(&worker_plist_path(&h)).exists());

        assert_eq!(
            std::fs::read_to_string(plist_path(&h)).ok().as_deref(),
            Some("<plist/>")
        );
        assert!(fake.has(&server));
        assert!(!fake.saw(&format!("bootout {server}")));
        assert!(!fake.saw(&format!("kickstart -k {server}")));

        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_old_worker_moves_to_the_new_service_without_the_local_server_in_cloud_mode() {
        let h = temp();
        let units = Path::new(&h).join(".config/systemd/user");
        let bin = Path::new(&h).join(".local/bin");
        for dir in [&units, &bin, &Path::new(&h).join(".superaligned")] {
            std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        }
        let worker_bin = bin.join("superaligned-worker");
        std::fs::write(&worker_bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        crate::platform::set_mode(&worker_bin, 0o755).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(units.join("bfm-worker.service"), "").unwrap_or_else(|e| panic!("{e}"));
        crate::private_file::write_private(
            &home_config(&h),
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let mut profile = crate::cloud::CloudProfile {
            url: "https://platform.superaligned.to".to_owned(),
            token: "sa_pat_test".to_owned(),
            active: true,
            ..crate::cloud::CloudProfile::default()
        };
        let sys = Sys {
            home: h.clone(),
            cwd: h.clone(),
            env: Env::new(),
        };
        for active in [true, false] {
            profile.active = active;
            crate::cloud::save(&h, &profile).unwrap_or_else(|e| panic!("{e}"));
            let err = restart_worker_or_migrate(None, &sys)
                .await
                .err()
                .unwrap_or_default();
            assert!(err.contains("no systemd user session here"), "{err}");
            assert_eq!(err.contains("superaligned start --here"), !active, "{err}");
        }

        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn service_restart_migrates_legacy_labels_and_legacy_binary_plists() {
        use std::os::unix::fs::PermissionsExt as _;

        let h = temp();
        let bin = Path::new(&h).join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let legacy_srv_plist = plist_of(&h, LEGACY_LABEL);
        let legacy_worker_plist = plist_of(&h, LEGACY_WORKER_LABEL);
        std::fs::write(
            &legacy_srv_plist,
            "<plist><dict><key>ProgramArguments</key><array><string>/old/bin/bfm</string><string>serve</string></array></dict></plist>",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &legacy_worker_plist,
            "<plist><dict><key>ProgramArguments</key><array><string>/old/bin/bfm-worker</string></array></dict></plist>",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let fake = Fake::new(
            true,
            &[
                format!("gui/501/{LEGACY_LABEL}"),
                format!("gui/501/{LEGACY_WORKER_LABEL}"),
            ],
        );
        let run = |a: &[String]| fake.call(a);
        let ops = LiveOps {
            worker_listening: true,
        };
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &run,
            ops: &ops,
        };
        let config = cfg();

        assert!(needs_server_migration(&c));
        assert!(needs_worker_migration(&c));
        assert_eq!(detect_loaded(&c), (true, true, true));
        assert!(restart_server_only(&c).is_err());
        assert!(restart_worker_only(&c).is_err());

        let rst = run_service_with(&config, &argv(&["restart"]), "/x.toml", &c).await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(!Path::new(&legacy_srv_plist).exists());
        assert!(!Path::new(&legacy_worker_plist).exists());
        assert!(!fake.has(&format!("gui/501/{LEGACY_LABEL}")));
        assert!(!fake.has(&format!("gui/501/{LEGACY_WORKER_LABEL}")));
        assert!(fake.has(&format!("gui/501/{LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(!fake.saw(&format!("kickstart -k gui/501/{LEGACY_LABEL}")));
        assert!(!fake.saw(&format!("kickstart -k gui/501/{LEGACY_WORKER_LABEL}")));
        let new_srv_body = std::fs::read_to_string(plist_path(&h)).unwrap_or_default();
        assert!(
            new_srv_body.contains(&sa_exe.to_string_lossy().into_owned()),
            "{new_srv_body}"
        );

        let legacy_bin_worker_plist = render_worker_plist(&Unit {
            exe: "/opt/old/bfm-worker",
            config: "/tmp/worker.toml",
            log: "/tmp/worker.log",
            path: "/usr/bin",
            home: &h,
        });
        std::fs::write(worker_plist_path(&h), legacy_bin_worker_plist)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(needs_worker_migration(&c));
        assert_eq!(detect_loaded(&c), (true, true, true));

        let rst2 = run_service_with(&config, &argv(&["restart"]), "/x.toml", &c).await;
        assert_eq!(rst2.exit_code, 0, "{:?}", rst2.err);
        assert!(!needs_worker_migration(&c));
        let migrated_worker = std::fs::read_to_string(worker_plist_path(&h)).unwrap_or_default();
        assert!(
            migrated_worker.contains(&worker_exe.to_string_lossy().into_owned()),
            "{migrated_worker}"
        );

        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cloud_worker_service_install_restart_and_uninstall_clean_up_legacy_worker_label() {
        use std::os::unix::fs::PermissionsExt as _;

        let h = temp();
        let bin_dir = Path::new(&h).join("bin");
        let _ = std::fs::create_dir_all(&bin_dir);
        let sa_exe = bin_dir.join("superaligned");
        let worker_bin = bin_dir.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let legacy_worker_plist = plist_of(&h, LEGACY_WORKER_LABEL);
        std::fs::write(&legacy_worker_plist, "<plist><dict/></plist>")
            .unwrap_or_else(|e| panic!("{e}"));
        let fake = Fake::new(true, &[format!("gui/501/{LEGACY_WORKER_LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps {
            listening: true,
            ..Default::default()
        };
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &run,
            ops: &ops,
        };
        assert_eq!(detect_loaded(&c), (false, true, true));

        let rst = run_cloud_worker_service_with(
            &argv(&["restart"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert!(!Path::new(&legacy_worker_plist).exists());
        assert!(!fake.has(&format!("gui/501/{LEGACY_WORKER_LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(!fake.has(&format!("gui/501/{LABEL}")));
        assert!(!fake.saw(&format!("kickstart -k gui/501/{LEGACY_WORKER_LABEL}")));
        assert_eq!(detect_loaded(&c), (false, true, false));

        std::fs::write(&legacy_worker_plist, "<plist><dict/></plist>")
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = fake
            .loaded
            .lock()
            .map(|mut l| l.push(format!("gui/501/{LEGACY_WORKER_LABEL}")));
        let inst = run_cloud_worker_service_with(
            &argv(&["install"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(!Path::new(&legacy_worker_plist).exists());
        assert!(!fake.has(&format!("gui/501/{LEGACY_WORKER_LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));

        std::fs::write(&legacy_worker_plist, "<plist><dict/></plist>")
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = fake
            .loaded
            .lock()
            .map(|mut l| l.push(format!("gui/501/{LEGACY_WORKER_LABEL}")));
        let un = run_cloud_worker_service_with(
            &argv(&["uninstall"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!Path::new(&legacy_worker_plist).exists());
        assert!(!Path::new(&worker_plist_path(&h)).exists());
        assert!(!fake.has(&format!("gui/501/{LEGACY_WORKER_LABEL}")));
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(un.out.iter().any(|l| l.contains(LEGACY_WORKER_LABEL)));

        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn server_plist_pointing_at_legacy_home_config_needs_migration() {
        let h = temp();
        let state = superaligned_engine::core::compat::state_dir(&h);
        std::fs::create_dir_all(&state).unwrap_or_else(|e| panic!("{e}"));
        let legacy = legacy_home_config(&h);
        let body = render_plist(&Unit {
            exe: "/opt/bin/superaligned",
            config: &legacy,
            log: "/tmp/s.log",
            path: "/usr/bin",
            home: &h,
        });
        std::fs::write(plist_path(&h), body).unwrap_or_else(|e| panic!("{e}"));
        let fake = Fake::new(true, &[format!("gui/501/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = NoOps::default();
        let c = ctx(&h, &run, &ops);

        assert!(needs_server_migration(&c));
        assert!(!needs_worker_migration(&c));
        assert!(restart_server_only(&c).is_err());

        std::fs::write(&legacy, "").unwrap_or_else(|e| panic!("{e}"));
        assert!(needs_server_migration(&c));

        std::fs::write(home_config(&h), "").unwrap_or_else(|e| panic!("{e}"));
        assert!(!needs_server_migration(&c));

        std::fs::remove_file(&legacy).unwrap_or_else(|e| panic!("{e}"));
        assert!(needs_server_migration(&c));

        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_and_restart_report_server_and_worker_failures_separately_with_log_paths() {
        use std::os::unix::fs::PermissionsExt as _;

        struct AnsweringOps;
        impl Ops for AnsweringOps {
            async fn probe(&self, _a: &str, _p: u16) -> Health {
                Health::Answering
            }
            async fn free(&self, _a: &str, _p: u16) -> bool {
                false
            }
            fn now(&self) -> f64 {
                0.0
            }
            async fn wait(&self, _ms: u64) {}
        }

        let h = temp();
        let bin_dir = Path::new(&h).join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        let sa_exe = bin_dir.join("superaligned");
        let worker_bin = bin_dir.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let config_path = home_config(&h);
        if let Some(parent) = Path::new(&config_path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(
            &config_path,
            "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let c_cfg = cfg();

        let silent_ops = NoOps::default();
        let ok_fake = Fake::new(true, &[]);
        let ok_run = |a: &[String]| ok_fake.call(a);
        let silent_ctx = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &ok_run,
            ops: &silent_ops,
        };
        let srv_fail = install(&c_cfg, &config_path, &silent_ctx).await;
        assert_eq!(srv_fail.exit_code, 1);
        let srv_err = srv_fail.err.join("\n");
        assert!(srv_err.contains(LABEL), "{srv_err}");
        assert!(srv_err.contains(&server_log_path(&h)), "{srv_err}");

        let fail_worker_run = |a: &[String]| {
            if a.first().map(String::as_str) == Some("bootstrap")
                && a.get(2).is_some_and(|p| p.contains(WORKER_LABEL))
            {
                return Exec {
                    status: Some(5),
                    stdout: String::new(),
                    stderr: "Input/output error".to_owned(),
                };
            }
            if a.first().map(String::as_str) == Some("print") {
                let target = a.get(1).map(String::as_str).unwrap_or("");
                return Exec {
                    status: Some(i32::from(target != "gui/501")),
                    stdout: String::new(),
                    stderr: String::new(),
                };
            }
            Exec {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }
        };
        let ans_ops = AnsweringOps;
        let wk_fail_ctx = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &fail_worker_run,
            ops: &ans_ops,
        };
        let wk_fail = install(&c_cfg, &config_path, &wk_fail_ctx).await;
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
        assert!(wk_err.contains(WORKER_LABEL), "{wk_err}");
        assert!(wk_err.contains(&worker_log_path(&h)), "{wk_err}");

        let fail_kick_run = |a: &[String]| {
            if a.first().map(String::as_str) == Some("print") {
                let target = a.get(1).map(String::as_str).unwrap_or("");
                let ok = target == "gui/501"
                    || target == format!("gui/501/{LABEL}")
                    || target == format!("gui/501/{WORKER_LABEL}");
                return Exec {
                    status: Some(i32::from(!ok)),
                    stdout: String::new(),
                    stderr: String::new(),
                };
            }
            if a.first().map(String::as_str) == Some("kickstart")
                && a.get(2).is_some_and(|t| t.contains(WORKER_LABEL))
            {
                return Exec {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "worker kickstart boom".to_owned(),
                };
            }
            Exec {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }
        };
        let rst_ctx = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin_dir.to_string_lossy().into_owned(),
            run: &fail_kick_run,
            ops: &ans_ops,
        };
        let rst_fail = start_or_restart(&c_cfg, &config_path, &rst_ctx, true).await;
        assert_eq!(rst_fail.exit_code, 1);
        let rst_err = rst_fail.err.join("\n");
        assert!(rst_err.contains("server is listening"), "{rst_err}");
        assert!(rst_err.contains(WORKER_LABEL), "{rst_err}");
        assert!(rst_err.contains(&worker_log_path(&h)), "{rst_err}");

        let _ = std::fs::remove_dir_all(&h);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn macos_service_stop_and_start_preserve_plists_and_support_cloud_worker() {
        use std::os::unix::fs::PermissionsExt as _;

        let h = temp();
        let bin = Path::new(&h).join("bin");
        let _ = std::fs::create_dir_all(&bin);
        let sa_exe = bin.join("superaligned");
        let worker_exe = bin.join("superaligned-worker");
        std::fs::write(&sa_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&worker_exe, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&sa_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker_exe, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let fake = Fake::new(true, &[]);
        let run = |a: &[String]| fake.call(a);
        let ops = LiveOps {
            worker_listening: true,
        };
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: sa_exe.to_string_lossy().into_owned(),
            env_path: bin.to_string_lossy().into_owned(),
            run: &run,
            ops: &ops,
        };
        let config = cfg();

        assert!(check_args(&argv(&["start"])).is_none());
        assert!(check_args(&argv(&["stop"])).is_none());
        let help = check_args(&argv(&["--help"])).unwrap_or_else(|| panic!("help"));
        assert_eq!(help.exit_code, 0);
        let help_text = help.out.join("\n");
        assert!(help_text.contains("start"), "{help_text}");
        assert!(help_text.contains("stop"), "{help_text}");

        let inst = run_service_with(&config, &argv(&["install"]), "/x.toml", &c).await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);

        let stopped = run_service_with(&config, &argv(&["stop"]), "/x.toml", &c).await;
        assert_eq!(stopped.exit_code, 0, "{:?}", stopped.err);
        assert!(!fake.has(&format!("gui/501/{LABEL}")));
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(Path::new(&plist_path(&h)).exists());
        assert!(Path::new(&worker_plist_path(&h)).exists());

        let started = run_service_with(&config, &argv(&["start"]), "/x.toml", &c).await;
        assert_eq!(started.exit_code, 0, "{:?}", started.err);
        assert!(fake.has(&format!("gui/501/{LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(started.out.iter().any(|l| l == &format!("started {LABEL}")));
        assert!(
            started
                .out
                .iter()
                .any(|l| l == &format!("started {WORKER_LABEL}"))
        );

        let stopped_again = run_service_with(&config, &argv(&["stop"]), "/x.toml", &c).await;
        assert_eq!(stopped_again.exit_code, 0, "{:?}", stopped_again.err);
        assert!(!fake.has(&format!("gui/501/{LABEL}")));
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));

        let restarted_from_stopped =
            run_service_with(&config, &argv(&["restart"]), "/x.toml", &c).await;
        assert_eq!(
            restarted_from_stopped.exit_code, 0,
            "{:?}",
            restarted_from_stopped.err
        );
        assert!(fake.has(&format!("gui/501/{LABEL}")));
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(
            restarted_from_stopped
                .out
                .iter()
                .any(|l| l == &format!("started {LABEL}"))
        );
        assert!(
            restarted_from_stopped
                .out
                .iter()
                .any(|l| l == &format!("started {WORKER_LABEL}"))
        );

        let un = run_service_with(&config, &argv(&["uninstall"]), "/x.toml", &c).await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);

        let restart_uninstalled =
            run_service_with(&config, &argv(&["restart"]), "/x.toml", &c).await;
        assert_eq!(restart_uninstalled.exit_code, 1);
        assert!(
            restart_uninstalled
                .err
                .join("\n")
                .contains("is not installed"),
            "{:?}",
            restart_uninstalled.err
        );

        let quiet = NoOps::default();
        let c = SvcCtx {
            exe: c.exe,
            env_path: c.env_path,
            ..ctx(&h, &run, &quiet)
        };
        let cw_inst = run_cloud_worker_service_with(
            &argv(&["install"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(cw_inst.exit_code, 0, "{:?}", cw_inst.err);

        let cw_stop =
            run_cloud_worker_service_with(&argv(&["stop"]), "https://platform.superaligned.to", &c)
                .await;
        assert_eq!(cw_stop.exit_code, 0, "{:?}", cw_stop.err);
        assert!(!fake.has(&format!("gui/501/{WORKER_LABEL}")));
        assert!(Path::new(&worker_plist_path(&h)).exists());

        let cw_start = run_cloud_worker_service_with(
            &argv(&["start"]),
            "https://platform.superaligned.to",
            &c,
        )
        .await;
        assert_eq!(cw_start.exit_code, 0, "{:?}", cw_start.err);
        assert!(fake.has(&format!("gui/501/{WORKER_LABEL}")));

        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn launchctl_runs_nothing_under_test() {
        let done = launchctl(&["print".to_owned(), format!("gui/0/{WORKER_LABEL}")]);
        assert_eq!(done.status, None);
        assert_eq!(done.stderr, DISABLED_IN_TESTS);
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[tokio::test]
    async fn status_names_the_address_in_cloud_json() {
        for url in [
            crate::cloud::LEGACY_CLOUD_URL,
            crate::cloud::DEFAULT_CLOUD_URL,
        ] {
            let h = temp();
            let path = crate::cloud::cloud_config_path(&h);
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new(&h)))
                .unwrap_or_else(|e| panic!("{e}"));
            let saved = serde_json::json!({"url": url, "token": "sa_pat_test"});
            std::fs::write(&path, saved.to_string()).unwrap_or_else(|e| panic!("{e}"));
            let sys = Sys {
                home: h.clone(),
                cwd: h.clone(),
                env: Env::new(),
            };
            let done = run_cloud_worker_service(&["status".to_owned()], &sys).await;
            assert_eq!(
                done.out.first().map(String::as_str),
                Some(format!("memory: in Superaligned Cloud ({url})").as_str())
            );
            let _ = std::fs::remove_dir_all(&h);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_cloud_worker_install_fails_without_running_the_worker() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("superaligned-svc-real-{}", uuid::Uuid::new_v4()));
        let home = root.join("home");
        let bin = root.join("bin");
        let marker = root.join("worker-ran");
        for d in [&home, &bin] {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("mkdir {}: {e}", d.display()));
        }
        let worker = bin.join("superaligned-worker");
        std::fs::write(
            &worker,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let home_s = home.to_string_lossy().into_owned();
        crate::cloud::save(
            &home_s,
            &crate::cloud::CloudProfile {
                url: "http://127.0.0.1:9".to_owned(),
                token: "sa_pat_test".to_owned(),
                active: true,
                ..crate::cloud::CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let sys = Sys {
            home: home_s,
            cwd: root.to_string_lossy().into_owned(),
            env: superaligned_engine::core::compat::env_of([(
                "PATH",
                bin.to_string_lossy().as_ref(),
            )]),
        };

        let done = run_cloud_worker_service(&["install".to_owned()], &sys).await;

        assert_ne!(done.exit_code, 0, "{:?}", done.out);
        assert!(
            done.err.join("\n").contains(DISABLED_IN_TESTS),
            "{:?}",
            done.err
        );
        assert!(!marker.exists());

        let _ = std::fs::remove_dir_all(&root);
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
                    state: "ready".to_owned(),
                    phases: vec![
                        StartupPhase {
                            name: "store open".to_owned(),
                            ms: 23500.0,
                        },
                        StartupPhase {
                            name: "listen".to_owned(),
                            ms: 15.0,
                        },
                        StartupPhase {
                            name: "derive".to_owned(),
                            ms: 4200.0,
                        },
                        StartupPhase {
                            name: "warm projection".to_owned(),
                            ms: 1850.0,
                        },
                    ],
                    warming: Vec::new(),
                    error: None,
                })
            }
        }

        let h = temp();
        let fake = Fake::new(true, &[format!("gui/501/{LABEL}")]);
        let run = |a: &[String]| fake.call(a);
        let ops = StartupOps;
        let c = SvcCtx {
            home: h.clone(),
            uid: "501".to_owned(),
            exe: "/opt/bin/superaligned".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &run,
            ops: &ops,
        };
        let st = run_service_with(&cfg(), &argv(&["status"]), "/x.toml", &c).await;
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        assert!(st.out.iter().any(|l| l == "startup: ready"), "{:?}", st.out);
        assert!(
            st.out.iter().any(|l| l == "  store open: 23.5s"),
            "{:?}",
            st.out
        );
        assert!(st.out.iter().any(|l| l == "  derive: 4.2s"), "{:?}", st.out);
        assert!(
            st.out.iter().any(|l| l == "  warm projection: 1.9s"),
            "{:?}",
            st.out
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    #[tokio::test]
    async fn status_and_doctor_explain_missing_macos_gui_session_and_recovery() {
        let h = temp();
        std::fs::write(plist_path(&h), "<plist><dict/></plist>").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(worker_plist_path(&h), "<plist><dict/></plist>")
            .unwrap_or_else(|e| panic!("{e}"));
        let ops = NoOps::default();

        let no_gui = Fake::new(false, &[]);
        let run_no_gui = |a: &[String]| no_gui.call(a);
        let c_no_gui = ctx(&h, &run_no_gui, &ops);

        let st = run_service_with(&cfg(), &argv(&["status"]), "/x.toml", &c_no_gui).await;
        assert_eq!(st.exit_code, 1, "{:?}", st.out);
        let st_text = st.out.join("\n");
        assert!(st_text.contains("GUI"), "{st_text}");
        assert!(st_text.contains("gui/501"), "{st_text}");
        assert!(st_text.contains("SSH/tmux"), "{st_text}");
        assert!(st_text.contains("superaligned start"), "{st_text}");
        assert!(st_text.contains("user/501"), "{st_text}");
        assert!(st_text.contains("superaligned start"), "{st_text}");
        assert_eq!(
            st.out
                .iter()
                .filter(|l| l.contains("no macOS GUI login session"))
                .count(),
            1,
            "{st_text}"
        );

        let (doc_out, doc_err) = doctor_report(&cfg(), &c_no_gui).await;
        assert!(doc_out.is_empty(), "{doc_out:?}");
        let doc_text = doc_err.join("\n");
        assert!(doc_text.contains("installed but not loaded"), "{doc_text}");
        assert!(doc_text.contains("GUI"), "{doc_text}");
        assert!(doc_text.contains("gui/501"), "{doc_text}");
        assert!(doc_text.contains("superaligned start"), "{doc_text}");
        assert!(doc_text.contains("user/501"), "{doc_text}");
        assert!(doc_text.contains("superaligned start"), "{doc_text}");

        let cloud_st = run_cloud_worker_service_with(
            &argv(&["status"]),
            "https://platform.superaligned.to",
            &c_no_gui,
        )
        .await;
        assert_eq!(cloud_st.exit_code, 1, "{:?}", cloud_st.out);
        let cloud_text = cloud_st.out.join("\n");
        assert!(cloud_text.contains("GUI"), "{cloud_text}");
        assert!(cloud_text.contains("superaligned start"), "{cloud_text}");

        let srv_only_user = Fake::new(false, &[format!("user/501/{LABEL}")]);
        let run_srv_only = |a: &[String]| srv_only_user.call(a);
        let c_srv_only = ctx(&h, &run_srv_only, &ops);
        let (_, worker_doc_err) = doctor_report(&cfg(), &c_srv_only).await;
        let worker_doc_text = worker_doc_err.join("\n");
        assert!(worker_doc_text.contains(WORKER_LABEL), "{worker_doc_text}");
        assert!(worker_doc_text.contains("GUI"), "{worker_doc_text}");
        assert!(
            worker_doc_text.contains("superaligned start"),
            "{worker_doc_text}"
        );

        let with_gui = Fake::new(true, &[]);
        let run_with_gui = |a: &[String]| with_gui.call(a);
        let c_with_gui = ctx(&h, &run_with_gui, &ops);
        let st_gui = run_service_with(&cfg(), &argv(&["status"]), "/x.toml", &c_with_gui).await;
        assert_eq!(st_gui.exit_code, 1, "{:?}", st_gui.out);
        let st_gui_text = st_gui.out.join("\n");
        assert!(
            st_gui_text.contains("it is installed; run `superaligned start`"),
            "{st_gui_text}"
        );
        assert!(
            !st_gui_text.contains("no macOS GUI login session"),
            "{st_gui_text}"
        );

        let (_, doc_gui_err) = doctor_report(&cfg(), &c_with_gui).await;
        let doc_gui_text = doc_gui_err.join("\n");
        assert!(
            doc_gui_text.contains("installed but not loaded"),
            "{doc_gui_text}"
        );
        assert!(
            !doc_gui_text.contains("no macOS GUI login session"),
            "{doc_gui_text}"
        );

        let _ = std::fs::remove_dir_all(&h);
    }
}
