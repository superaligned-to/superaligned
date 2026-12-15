use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use superaligned_engine::core::compat::{env_value, state_dir};
use superaligned_engine::service::config::Config;

use super::init;
use super::service::{
    Exec, find_worker_binary, is_legacy_binary_path, unit_uses_legacy_home_config,
};
use crate::daemon::{Health, Ops, RealOps, await_answer, server_log_path, worker_log_path};
use crate::harness::aclp::{
    read_worker_aclp_listen_address, read_worker_aclp_port, worker_config_path,
};
use crate::result::CommandResult;
use crate::sys::Sys;

pub const SERVER_NAME: &str = "superaligned";
pub const WORKER_NAME: &str = "superaligned-worker";
pub const SERVER_IMAGE: &str = "superaligned.exe";
pub const WORKER_IMAGE: &str = "superaligned-worker.exe";
pub const SERVER_TASK: &str = "Superaligned";
pub const WORKER_TASK: &str = "SuperalignedWorker";
pub const LEGACY_SERVER_TASK: &str = "Bfm";
pub const LEGACY_WORKER_TASK: &str = "BfmWorker";
pub const HKCU_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

const POLL_MS: u64 = 100;
const START_TIMEOUT_MS: f64 = 30_000.0;
const STOP_TIMEOUT_MS: f64 = 10_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutostartKind {
    TaskScheduler,
    RegistryRun,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceManifest {
    pub exe: String,
    pub args: Vec<String>,
    pub config: String,
    pub log: String,
    pub working_dir: String,
    pub path: String,
    pub autostart: AutostartKind,
    pub task_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnSpec {
    pub exe: String,
    pub args: Vec<String>,
    pub working_dir: String,
    pub env_path: String,
    pub home: String,
    pub log_path: String,
}

pub struct WinCtx<'a, O: Ops> {
    pub home: String,
    pub user: String,
    pub exe: String,
    pub env_path: String,
    pub run: &'a (dyn Fn(&str, &[&str]) -> Exec + Sync),
    pub spawn: &'a (dyn Fn(&SpawnSpec) -> Result<u32, String> + Sync),
    pub ops: &'a O,
}

#[must_use]
pub fn service_dir(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("service")
}

#[must_use]
pub fn server_manifest_path(home: &str) -> PathBuf {
    service_dir(home).join("server.json")
}

#[must_use]
pub fn worker_manifest_path(home: &str) -> PathBuf {
    service_dir(home).join("worker.json")
}

#[must_use]
pub fn legacy_server_manifest_path(home: &str) -> PathBuf {
    service_dir(home).join("bfm.json")
}

#[must_use]
pub fn legacy_worker_manifest_path(home: &str) -> PathBuf {
    service_dir(home).join("bfm-worker.json")
}

#[must_use]
pub fn server_pid_path(home: &str) -> PathBuf {
    service_dir(home).join("server.pid")
}

#[must_use]
pub fn worker_pid_path(home: &str) -> PathBuf {
    service_dir(home).join("worker.pid")
}

#[must_use]
pub fn legacy_server_pid_path(home: &str) -> PathBuf {
    service_dir(home).join("bfm.pid")
}

#[must_use]
pub fn legacy_worker_pid_path(home: &str) -> PathBuf {
    service_dir(home).join("bfm-worker.pid")
}

#[must_use]
pub fn server_task_xml_path(home: &str) -> PathBuf {
    service_dir(home).join("server-task.xml")
}

#[must_use]
pub fn worker_task_xml_path(home: &str) -> PathBuf {
    service_dir(home).join("worker-task.xml")
}

#[must_use]
pub fn worker_installed(home: &str) -> bool {
    worker_manifest_path(home).exists() || legacy_worker_manifest_path(home).exists()
}

#[must_use]
pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[must_use]
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[must_use]
pub fn format_windows_command_line(args: &[&str]) -> String {
    args.iter()
        .map(|a| quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

#[must_use]
pub fn format_run_value(exe: &str, args: &[&str]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(quote_windows_arg(exe));
    parts.extend(args.iter().map(|a| quote_windows_arg(a)));
    parts.join(" ")
}

#[must_use]
pub fn render_task_xml(
    description: &str,
    user_id: &str,
    exe: &str,
    args: &[&str],
    working_dir: &str,
) -> String {
    let user = user_id.trim();
    let user_line = if user.is_empty() {
        None
    } else {
        Some(format!("      <UserId>{}</UserId>", xml_escape(user)))
    };
    let arguments = format_windows_command_line(args);
    let mut lines = vec![
        r#"<?xml version="1.0" encoding="UTF-16"?>"#.to_owned(),
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">"#
            .to_owned(),
        "  <RegistrationInfo>".to_owned(),
        format!("    <Description>{}</Description>", xml_escape(description)),
        "  </RegistrationInfo>".to_owned(),
        "  <Triggers>".to_owned(),
        "    <LogonTrigger>".to_owned(),
        "      <Enabled>true</Enabled>".to_owned(),
    ];
    if let Some(ref u) = user_line {
        lines.push(u.clone());
    }
    lines.extend([
        "    </LogonTrigger>".to_owned(),
        "  </Triggers>".to_owned(),
        "  <Principals>".to_owned(),
        r#"    <Principal id="Author">"#.to_owned(),
    ]);
    if let Some(u) = user_line {
        lines.push(u);
    }
    lines.extend([
        "      <LogonType>InteractiveToken</LogonType>".to_owned(),
        "      <RunLevel>LeastPrivilege</RunLevel>".to_owned(),
        "    </Principal>".to_owned(),
        "  </Principals>".to_owned(),
        "  <Settings>".to_owned(),
        "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>".to_owned(),
        "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>".to_owned(),
        "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>".to_owned(),
        "    <AllowHardTerminate>true</AllowHardTerminate>".to_owned(),
        "    <StartWhenAvailable>true</StartWhenAvailable>".to_owned(),
        "    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>".to_owned(),
        "    <IdleSettings>".to_owned(),
        "      <StopOnIdleEnd>false</StopOnIdleEnd>".to_owned(),
        "      <RestartOnIdle>false</RestartOnIdle>".to_owned(),
        "    </IdleSettings>".to_owned(),
        "    <AllowStartOnDemand>true</AllowStartOnDemand>".to_owned(),
        "    <Enabled>true</Enabled>".to_owned(),
        "    <Hidden>true</Hidden>".to_owned(),
        "    <RunOnlyIfIdle>false</RunOnlyIfIdle>".to_owned(),
        "    <WakeToRun>false</WakeToRun>".to_owned(),
        "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>".to_owned(),
        "    <Priority>7</Priority>".to_owned(),
        "  </Settings>".to_owned(),
        r#"  <Actions Context="Author">"#.to_owned(),
        "    <Exec>".to_owned(),
        format!("      <Command>{}</Command>", xml_escape(exe)),
    ]);
    if !arguments.is_empty() {
        lines.push(format!(
            "      <Arguments>{}</Arguments>",
            xml_escape(&arguments)
        ));
    }
    if !working_dir.trim().is_empty() {
        lines.push(format!(
            "      <WorkingDirectory>{}</WorkingDirectory>",
            xml_escape(working_dir)
        ));
    }
    lines.extend([
        "    </Exec>".to_owned(),
        "  </Actions>".to_owned(),
        "</Task>".to_owned(),
        String::new(),
    ]);
    lines.join("\r\n")
}

#[must_use]
pub fn encode_utf16_le_bom(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + s.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in s.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[must_use]
pub fn expected_image_name(exe: &str, default_image: &str) -> String {
    let trimmed = exe.trim();
    let name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(default_image);
    if name.to_ascii_lowercase().ends_with(".exe") {
        name.to_owned()
    } else {
        format!("{name}.exe")
    }
}

fn parse_csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut chars = line.trim().chars().peekable();
    while chars.peek().is_some() {
        if chars.peek() == Some(&'"') {
            chars.next();
            let mut val = String::new();
            while let Some(ch) = chars.next() {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        val.push('"');
                    } else {
                        break;
                    }
                } else {
                    val.push(ch);
                }
            }
            fields.push(val);
            while let Some(&ch) = chars.peek() {
                chars.next();
                if ch == ',' {
                    break;
                }
            }
        } else {
            let mut val = String::new();
            for ch in chars.by_ref() {
                if ch == ',' {
                    break;
                }
                val.push(ch);
            }
            fields.push(val.trim().to_owned());
        }
    }
    fields
}

#[must_use]
pub fn tasklist_matches_pid(stdout: &str, pid: u32, expected_image: &str) -> bool {
    let want = expected_image.trim();
    if want.is_empty() {
        return false;
    }
    for line in stdout.lines() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if !trimmed.starts_with('"') {
            continue;
        }
        let fields = parse_csv_fields(trimmed);
        if fields.len() < 2 {
            continue;
        }
        let image = fields[0].trim();
        let row_pid = fields[1].trim().parse::<u32>().ok();
        if row_pid == Some(pid) && image.eq_ignore_ascii_case(want) {
            return true;
        }
    }
    false
}

fn windows_parent_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(0) => trimmed[..1].to_owned(),
        Some(idx) => {
            let dir = &trimmed[..idx];
            if dir.len() == 2 && dir.as_bytes()[1] == b':' {
                format!("{dir}\\")
            } else {
                dir.to_owned()
            }
        }
        None => ".".to_owned(),
    }
}

fn absolute(path: &str) -> String {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.into())
        .to_string_lossy()
        .into_owned()
}

fn res(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
    }
}

fn err_detail(exec: &Exec) -> String {
    let stderr = exec.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let stdout = exec.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_owned();
    }
    match exec.status {
        Some(code) => format!("exit code {code}"),
        None => "process failed to start".to_owned(),
    }
}

fn is_missing_task_or_reg_error(exec: &Exec) -> bool {
    let combined = format!(
        "{}\n{}",
        exec.stderr.to_ascii_lowercase(),
        exec.stdout.to_ascii_lowercase()
    );
    combined.contains("cannot find")
        || combined.contains("not found")
        || combined.contains("does not exist")
        || combined.contains("unable to find")
        || combined.contains("cannot be found")
        || combined.contains("0x80070002")
}

fn autostart_label(kind: AutostartKind, task_name: &str) -> String {
    match kind {
        AutostartKind::TaskScheduler => format!("task scheduler ({task_name})"),
        AutostartKind::RegistryRun => format!("registry run ({HKCU_RUN_KEY}\\{task_name})"),
    }
}

fn read_manifest(path: &Path) -> Option<ServiceManifest> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_manifest(path: &Path, manifest: &ServiceManifest) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(manifest).map_err(|e| e.to_string())? + "\n";
    crate::private_file::write_private(&path.to_string_lossy(), &body)
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|p| *p > 0)
}

fn write_pid(path: &Path, pid: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    crate::private_file::write_private(&path.to_string_lossy(), &format!("{pid}\n"))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn active_server_manifest(home: &str) -> Option<(ServiceManifest, PathBuf, PathBuf)> {
    let cur = server_manifest_path(home);
    if let Some(m) = read_manifest(&cur) {
        return Some((m, cur, server_pid_path(home)));
    }
    let leg = legacy_server_manifest_path(home);
    read_manifest(&leg).map(|m| (m, leg, legacy_server_pid_path(home)))
}

fn active_worker_manifest(home: &str) -> Option<(ServiceManifest, PathBuf, PathBuf)> {
    let cur = worker_manifest_path(home);
    if let Some(m) = read_manifest(&cur) {
        return Some((m, cur, worker_pid_path(home)));
    }
    let leg = legacy_worker_manifest_path(home);
    read_manifest(&leg).map(|m| (m, leg, legacy_worker_pid_path(home)))
}

#[must_use]
pub fn installed_config(home: &str) -> Option<String> {
    active_server_manifest(home)
        .map(|(m, _, _)| m.config)
        .filter(|cfg| !cfg.trim().is_empty())
}

#[must_use]
pub fn needs_server_migration(home: &str) -> bool {
    legacy_server_manifest_path(home).exists()
        || read_manifest(&server_manifest_path(home)).is_some_and(|m| {
            is_legacy_binary_path(&m.exe) || unit_uses_legacy_home_config(&m.config, home)
        })
}

#[must_use]
pub fn needs_worker_migration(home: &str) -> bool {
    legacy_worker_manifest_path(home).exists()
        || read_manifest(&worker_manifest_path(home)).is_some_and(|m| is_legacy_binary_path(&m.exe))
}

fn is_pid_running<O: Ops>(pid: u32, expected_image: &str, c: &WinCtx<'_, O>) -> bool {
    let filter = format!("PID eq {pid}");
    let out = (c.run)("tasklist", &["/FI", &filter, "/FO", "CSV", "/NH"]);
    out.status == Some(0) && tasklist_matches_pid(&out.stdout, pid, expected_image)
}

fn running_pid<O: Ops>(pid_path: &Path, expected_image: &str, c: &WinCtx<'_, O>) -> Option<u32> {
    let pid = read_pid(pid_path)?;
    is_pid_running(pid, expected_image, c).then_some(pid)
}

#[must_use]
pub fn detect_loaded<O: Ops>(c: &WinCtx<'_, O>) -> (bool, bool, bool) {
    let srv_running = active_server_manifest(&c.home).is_some_and(|(m, _, pid_path)| {
        let image = expected_image_name(&m.exe, SERVER_IMAGE);
        running_pid(&pid_path, &image, c).is_some()
    });
    let worker_running = active_worker_manifest(&c.home).is_some_and(|(m, _, pid_path)| {
        let image = expected_image_name(&m.exe, WORKER_IMAGE);
        running_pid(&pid_path, &image, c).is_some()
    });
    let legacy = needs_server_migration(&c.home) || needs_worker_migration(&c.home);
    (srv_running, worker_running, legacy)
}

async fn stop_process<O: Ops>(
    pid_path: &Path,
    expected_image: &str,
    c: &WinCtx<'_, O>,
) -> Result<bool, String> {
    let Some(pid) = read_pid(pid_path) else {
        return Ok(false);
    };
    if !is_pid_running(pid, expected_image, c) {
        let _ = std::fs::remove_file(pid_path);
        return Ok(false);
    }
    let pid_str = pid.to_string();
    let killed = (c.run)("taskkill", &["/PID", &pid_str, "/T", "/F"]);
    let deadline = c.ops.now() + STOP_TIMEOUT_MS;
    while is_pid_running(pid, expected_image, c) {
        if c.ops.now() >= deadline {
            if killed.status != Some(0) {
                return Err(format!(
                    "taskkill /PID {pid} failed: {}",
                    err_detail(&killed)
                ));
            }
            return Err(format!(
                "process {expected_image} (pid {pid}) did not exit in time"
            ));
        }
        c.ops.wait(POLL_MS).await;
    }
    let _ = std::fs::remove_file(pid_path);
    Ok(true)
}

fn stop_process_sync<O: Ops>(
    pid_path: &Path,
    expected_image: &str,
    c: &WinCtx<'_, O>,
) -> Result<bool, String> {
    let Some(pid) = read_pid(pid_path) else {
        return Ok(false);
    };
    if !is_pid_running(pid, expected_image, c) {
        let _ = std::fs::remove_file(pid_path);
        return Ok(false);
    }
    let pid_str = pid.to_string();
    let killed = (c.run)("taskkill", &["/PID", &pid_str, "/T", "/F"]);
    let deadline = c.ops.now() + STOP_TIMEOUT_MS;
    let mut attempts = 0u32;
    while is_pid_running(pid, expected_image, c) {
        if c.ops.now() >= deadline || attempts >= 50 {
            if killed.status != Some(0) {
                return Err(format!(
                    "taskkill /PID {pid} failed: {}",
                    err_detail(&killed)
                ));
            }
            return Err(format!(
                "process {expected_image} (pid {pid}) did not exit in time"
            ));
        }
        attempts += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(pid_path);
    Ok(true)
}

fn start_manifest<O: Ops>(
    manifest: &ServiceManifest,
    pid_path: &Path,
    default_image: &str,
    c: &WinCtx<'_, O>,
) -> Result<u32, String> {
    let expected_image = expected_image_name(&manifest.exe, default_image);
    if let Some(pid) = running_pid(pid_path, &expected_image, c) {
        return Ok(pid);
    }
    let spec = SpawnSpec {
        exe: manifest.exe.clone(),
        args: manifest.args.clone(),
        working_dir: manifest.working_dir.clone(),
        env_path: manifest.path.clone(),
        home: c.home.clone(),
        log_path: manifest.log.clone(),
    };
    let pid = (c.spawn)(&spec)?;
    write_pid(pid_path, pid)?;
    Ok(pid)
}

struct AutostartRegistration<'a> {
    task_name: &'a str,
    xml_path: &'a Path,
    description: &'a str,
    exe: &'a str,
    args: &'a [&'a str],
    working_dir: &'a str,
}

fn register_autostart<O: Ops>(
    reg_req: &AutostartRegistration<'_>,
    c: &WinCtx<'_, O>,
) -> Result<AutostartKind, String> {
    if let Some(parent) = reg_req.xml_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let xml = render_task_xml(
        reg_req.description,
        &c.user,
        reg_req.exe,
        reg_req.args,
        reg_req.working_dir,
    );
    let bytes = encode_utf16_le_bom(&xml);
    let xml_str = reg_req.xml_path.to_string_lossy().into_owned();
    crate::private_file::write_private_bytes(&xml_str, &bytes)
        .map_err(|e| format!("{}: {e}", reg_req.xml_path.display()))?;

    let sch = (c.run)(
        "schtasks",
        &["/Create", "/TN", reg_req.task_name, "/XML", &xml_str, "/F"],
    );
    if sch.status == Some(0) {
        let _ = (c.run)(
            "reg",
            &["delete", HKCU_RUN_KEY, "/v", reg_req.task_name, "/f"],
        );
        return Ok(AutostartKind::TaskScheduler);
    }

    let _ = std::fs::remove_file(reg_req.xml_path);
    let run_val = format_run_value(reg_req.exe, reg_req.args);
    let reg = (c.run)(
        "reg",
        &[
            "add",
            HKCU_RUN_KEY,
            "/v",
            reg_req.task_name,
            "/t",
            "REG_SZ",
            "/d",
            &run_val,
            "/f",
        ],
    );
    if reg.status == Some(0) {
        return Ok(AutostartKind::RegistryRun);
    }

    Err(format!(
        "schtasks /Create failed ({}) and HKCU Run fallback failed ({})",
        err_detail(&sch),
        err_detail(&reg)
    ))
}

fn unregister_autostart<O: Ops>(
    task_name: &str,
    xml_path: &Path,
    expected: Option<AutostartKind>,
    c: &WinCtx<'_, O>,
) -> Result<(), String> {
    let sch = (c.run)("schtasks", &["/Delete", "/TN", task_name, "/F"]);
    let reg = (c.run)("reg", &["delete", HKCU_RUN_KEY, "/v", task_name, "/f"]);
    let _ = std::fs::remove_file(xml_path);

    match expected {
        Some(AutostartKind::TaskScheduler)
            if sch.status != Some(0) && !is_missing_task_or_reg_error(&sch) =>
        {
            return Err(format!(
                "schtasks /Delete {task_name} failed: {}",
                err_detail(&sch)
            ));
        }
        Some(AutostartKind::RegistryRun)
            if reg.status != Some(0) && !is_missing_task_or_reg_error(&reg) =>
        {
            return Err(format!(
                "reg delete {task_name} failed: {}",
                err_detail(&reg)
            ));
        }
        _ => {}
    }
    Ok(())
}

async fn cleanup_legacy_server<O: Ops>(c: &WinCtx<'_, O>) -> Result<bool, String> {
    let leg_path = legacy_server_manifest_path(&c.home);
    let leg_pid = legacy_server_pid_path(&c.home);
    let had_legacy = leg_path.exists() || leg_pid.exists();
    if !had_legacy {
        return Ok(false);
    }
    let old = read_manifest(&leg_path);
    let image = old.as_ref().map_or_else(
        || "bfm.exe".to_owned(),
        |m| expected_image_name(&m.exe, "bfm.exe"),
    );
    stop_process(&leg_pid, &image, c).await?;
    let task = old
        .as_ref()
        .map_or(LEGACY_SERVER_TASK, |m| m.task_name.as_str());
    let _ = (c.run)("schtasks", &["/Delete", "/TN", task, "/F"]);
    let _ = (c.run)("reg", &["delete", HKCU_RUN_KEY, "/v", task, "/f"]);
    let _ = std::fs::remove_file(&leg_path);
    let _ = std::fs::remove_file(&leg_pid);
    Ok(true)
}

async fn cleanup_legacy_worker<O: Ops>(c: &WinCtx<'_, O>) -> Result<bool, String> {
    let leg_path = legacy_worker_manifest_path(&c.home);
    let leg_pid = legacy_worker_pid_path(&c.home);
    let had_legacy = leg_path.exists() || leg_pid.exists();
    if !had_legacy {
        return Ok(false);
    }
    let old = read_manifest(&leg_path);
    let image = old.as_ref().map_or_else(
        || "bfm-worker.exe".to_owned(),
        |m| expected_image_name(&m.exe, "bfm-worker.exe"),
    );
    stop_process(&leg_pid, &image, c).await?;
    let task = old
        .as_ref()
        .map_or(LEGACY_WORKER_TASK, |m| m.task_name.as_str());
    let _ = (c.run)("schtasks", &["/Delete", "/TN", task, "/F"]);
    let _ = (c.run)("reg", &["delete", HKCU_RUN_KEY, "/v", task, "/f"]);
    let _ = std::fs::remove_file(&leg_path);
    let _ = std::fs::remove_file(&leg_pid);
    Ok(true)
}

fn listening(cfg: &Config) -> String {
    format!(
        "Superaligned listening on {}:{}",
        cfg.listen_address, cfg.listen_port
    )
}

async fn install<O: Ops>(cfg: &Config, config_path: &str, c: &WinCtx<'_, O>) -> CommandResult {
    let target = absolute(config_path);
    let log_path = server_log_path(&c.home);
    let working_dir = windows_parent_dir(&target);
    let manifest_path = server_manifest_path(&c.home);
    let pid_path = server_pid_path(&c.home);
    let xml_path = server_task_xml_path(&c.home);

    for p in [Path::new(&log_path), manifest_path.as_path()] {
        if let Some(parent) = p.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return res(1, Vec::new(), vec![format!("{}: {e}", parent.display())]);
        }
    }

    if let Err(e) = cleanup_legacy_server(c).await {
        return res(1, Vec::new(), vec![e]);
    }
    let prev_image = read_manifest(&manifest_path).map_or_else(
        || expected_image_name(&c.exe, SERVER_IMAGE),
        |m| expected_image_name(&m.exe, SERVER_IMAGE),
    );
    if let Err(e) = stop_process(&pid_path, &prev_image, c).await {
        return res(1, Vec::new(), vec![e]);
    }

    let autostart = match register_autostart(
        &AutostartRegistration {
            task_name: SERVER_TASK,
            xml_path: &xml_path,
            description: "Superaligned memory server",
            exe: &c.exe,
            args: &["service", "start", "--config", &target],
            working_dir: &working_dir,
        },
        c,
    ) {
        Ok(kind) => kind,
        Err(e) => return res(1, Vec::new(), vec![e]),
    };

    let manifest = ServiceManifest {
        exe: c.exe.clone(),
        args: vec!["serve".to_owned(), "--config".to_owned(), target.clone()],
        config: target,
        log: log_path.clone(),
        working_dir,
        path: c.env_path.clone(),
        autostart,
        task_name: SERVER_TASK.to_owned(),
    };
    if let Err(e) = write_manifest(&manifest_path, &manifest) {
        return res(1, Vec::new(), vec![e]);
    }

    let pid = match start_manifest(&manifest, &pid_path, SERVER_IMAGE, c) {
        Ok(pid) => pid,
        Err(e) => {
            return res(
                1,
                vec![format!("wrote {}", manifest_path.display())],
                vec![format!(
                    "server ({SERVER_NAME}) failed to start: {e}; check {log_path}"
                )],
            );
        }
    };

    let mut out = vec![
        format!("installed {SERVER_NAME}"),
        format!("manifest: {}", manifest_path.display()),
        format!("autostart: {}", autostart_label(autostart, SERVER_TASK)),
        format!("pid: {pid}"),
        format!("log: {log_path}"),
    ];

    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await != Health::Answering {
        return res(
            1,
            out,
            vec![format!(
                "server ({SERVER_NAME}) is running but nothing answered on {}:{}; check {log_path}",
                cfg.listen_address, cfg.listen_port
            )],
        );
    }
    out.push(listening(cfg));

    if let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) {
        if let Err(e) = install_worker_local(cfg, &worker_exe, autostart, c, &mut out).await {
            return res(
                1,
                out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({WORKER_NAME}) failed to start: {e}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    worker_log_path(&c.home)
                )],
            );
        }
    } else if let Err(e) = cleanup_legacy_worker(c).await {
        return res(1, out, vec![e]);
    }

    res(0, out, Vec::new())
}

async fn install_worker_local<O: Ops>(
    cfg: &Config,
    worker_exe: &str,
    autostart: AutostartKind,
    c: &WinCtx<'_, O>,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    let _ = init::ensure_worker_config(&c.home, listen_port, false)?;
    let raw_cfg = worker_config_path(&c.home).to_string_lossy().into_owned();
    let worker_cfg = absolute(&raw_cfg);
    let worker_log = worker_log_path(&c.home);
    let worker_dir = windows_parent_dir(&worker_cfg);
    let manifest_path = worker_manifest_path(&c.home);
    let pid_path = worker_pid_path(&c.home);

    for p in [Path::new(&worker_log), manifest_path.as_path()] {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
    }

    let _ = cleanup_legacy_worker(c).await?;
    let prev_image = read_manifest(&manifest_path).map_or_else(
        || expected_image_name(worker_exe, WORKER_IMAGE),
        |m| expected_image_name(&m.exe, WORKER_IMAGE),
    );
    stop_process(&pid_path, &prev_image, c).await?;
    let _ = unregister_autostart(WORKER_TASK, &worker_task_xml_path(&c.home), None, c);

    let manifest = ServiceManifest {
        exe: worker_exe.to_owned(),
        args: vec!["--config".to_owned(), worker_cfg.clone()],
        config: worker_cfg.clone(),
        log: worker_log.clone(),
        working_dir: worker_dir,
        path: c.env_path.clone(),
        autostart,
        task_name: SERVER_TASK.to_owned(),
    };
    write_manifest(&manifest_path, &manifest)?;
    let pid = start_manifest(&manifest, &pid_path, WORKER_IMAGE, c)?;
    let aclp_port = read_worker_aclp_port(&c.home);

    out.push(format!("installed {WORKER_NAME}"));
    out.push(format!("worker manifest: {}", manifest_path.display()));
    out.push(format!("worker config: {worker_cfg}"));
    out.push(format!("worker pid: {pid}"));
    out.push(format!("worker log: {worker_log}"));
    out.push(format!("worker port: {aclp_port}"));
    Ok(())
}

async fn start<O: Ops>(cfg: &Config, config_path: &str, c: &WinCtx<'_, O>) -> CommandResult {
    if needs_server_migration(&c.home) || needs_worker_migration(&c.home) {
        return install(cfg, config_path, c).await;
    }
    let Some((srv_manifest, _, srv_pid_path)) = active_server_manifest(&c.home) else {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{SERVER_NAME} is not installed. Run `superaligned service install` first."
            )],
        );
    };
    let pid = match start_manifest(&srv_manifest, &srv_pid_path, SERVER_IMAGE, c) {
        Ok(pid) => pid,
        Err(e) => {
            return res(
                1,
                Vec::new(),
                vec![format!(
                    "server ({SERVER_NAME}) failed to start: {e}; check {}",
                    server_log_path(&c.home)
                )],
            );
        }
    };
    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await != Health::Answering {
        return res(
            1,
            vec![format!("started {SERVER_NAME}"), format!("pid: {pid}")],
            vec![format!(
                "server ({SERVER_NAME}) started but nothing answered on {}:{}; check {}",
                cfg.listen_address,
                cfg.listen_port,
                server_log_path(&c.home)
            )],
        );
    }
    let mut out = vec![
        format!("started {SERVER_NAME}"),
        format!("pid: {pid}"),
        listening(cfg),
    ];
    if let Some((wk_manifest, _, wk_pid_path)) = active_worker_manifest(&c.home) {
        match start_manifest(&wk_manifest, &wk_pid_path, WORKER_IMAGE, c) {
            Ok(w_pid) => {
                out.push(format!("started {WORKER_NAME}"));
                out.push(format!("worker pid: {w_pid}"));
            }
            Err(e) => {
                return res(
                    1,
                    out,
                    vec![format!(
                        "server is listening on {}:{}, but worker ({WORKER_NAME}) failed to start: {e}; check {}",
                        cfg.listen_address,
                        cfg.listen_port,
                        worker_log_path(&c.home)
                    )],
                );
            }
        }
    }
    res(0, out, Vec::new())
}

async fn stop<O: Ops>(c: &WinCtx<'_, O>) -> CommandResult {
    let srv = active_server_manifest(&c.home);
    let wk = active_worker_manifest(&c.home);
    if srv.is_none()
        && wk.is_none()
        && !server_pid_path(&c.home).exists()
        && !worker_pid_path(&c.home).exists()
    {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{SERVER_NAME} is not installed. Run `superaligned service install` first."
            )],
        );
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    if let Some((wk_manifest, _, wk_pid_path)) = wk {
        let image = expected_image_name(&wk_manifest.exe, WORKER_IMAGE);
        match stop_process(&wk_pid_path, &image, c).await {
            Ok(true) => out.push(format!("stopped {WORKER_NAME}")),
            Ok(false) => out.push(format!("{WORKER_NAME} is already stopped")),
            Err(e) => err.push(format!("failed to stop {WORKER_NAME}: {e}")),
        }
    } else if worker_pid_path(&c.home).exists() {
        match stop_process(&worker_pid_path(&c.home), WORKER_IMAGE, c).await {
            Ok(true) => out.push(format!("stopped {WORKER_NAME}")),
            Ok(false) => {}
            Err(e) => err.push(format!("failed to stop {WORKER_NAME}: {e}")),
        }
    }

    if let Some((srv_manifest, _, srv_pid_path)) = srv {
        let image = expected_image_name(&srv_manifest.exe, SERVER_IMAGE);
        match stop_process(&srv_pid_path, &image, c).await {
            Ok(true) => out.push(format!("stopped {SERVER_NAME}")),
            Ok(false) => out.push(format!("{SERVER_NAME} is already stopped")),
            Err(e) => err.push(format!("failed to stop {SERVER_NAME}: {e}")),
        }
    } else if server_pid_path(&c.home).exists() {
        match stop_process(&server_pid_path(&c.home), SERVER_IMAGE, c).await {
            Ok(true) => out.push(format!("stopped {SERVER_NAME}")),
            Ok(false) => {}
            Err(e) => err.push(format!("failed to stop {SERVER_NAME}: {e}")),
        }
    }

    res(u32::from(!err.is_empty()), out, err)
}

async fn restart<O: Ops>(cfg: &Config, config_path: &str, c: &WinCtx<'_, O>) -> CommandResult {
    if needs_server_migration(&c.home) || needs_worker_migration(&c.home) {
        return install(cfg, config_path, c).await;
    }
    let Some((srv_manifest, _, srv_pid_path)) = active_server_manifest(&c.home) else {
        return res(
            1,
            Vec::new(),
            vec![format!(
                "{SERVER_NAME} is not installed. Run `superaligned service install` first."
            )],
        );
    };
    let srv_image = expected_image_name(&srv_manifest.exe, SERVER_IMAGE);
    if let Err(e) = stop_process(&srv_pid_path, &srv_image, c).await {
        return res(
            1,
            Vec::new(),
            vec![format!("failed to stop {SERVER_NAME}: {e}")],
        );
    }
    let pid = match start_manifest(&srv_manifest, &srv_pid_path, SERVER_IMAGE, c) {
        Ok(pid) => pid,
        Err(e) => {
            return res(
                1,
                Vec::new(),
                vec![format!(
                    "server ({SERVER_NAME}) failed to restart: {e}; check {}",
                    server_log_path(&c.home)
                )],
            );
        }
    };
    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await != Health::Answering {
        return res(
            1,
            vec![format!("restarted {SERVER_NAME}"), format!("pid: {pid}")],
            vec![format!(
                "server ({SERVER_NAME}) restarted but nothing answered on {}:{}; check {}",
                cfg.listen_address,
                cfg.listen_port,
                server_log_path(&c.home)
            )],
        );
    }
    let mut out = vec![
        format!("restarted {SERVER_NAME}"),
        format!("pid: {pid}"),
        listening(cfg),
    ];
    if let Some((wk_manifest, _, wk_pid_path)) = active_worker_manifest(&c.home) {
        let wk_image = expected_image_name(&wk_manifest.exe, WORKER_IMAGE);
        if let Err(e) = stop_process(&wk_pid_path, &wk_image, c).await {
            return res(
                1,
                out,
                vec![format!(
                    "server is listening on {}:{}, but worker ({WORKER_NAME}) failed to restart: {e}; check {}",
                    cfg.listen_address,
                    cfg.listen_port,
                    worker_log_path(&c.home)
                )],
            );
        }
        match start_manifest(&wk_manifest, &wk_pid_path, WORKER_IMAGE, c) {
            Ok(w_pid) => {
                out.push(format!("restarted {WORKER_NAME}"));
                out.push(format!("worker pid: {w_pid}"));
            }
            Err(e) => {
                return res(
                    1,
                    out,
                    vec![format!(
                        "server is listening on {}:{}, but worker ({WORKER_NAME}) failed to restart: {e}; check {}",
                        cfg.listen_address,
                        cfg.listen_port,
                        worker_log_path(&c.home)
                    )],
                );
            }
        }
    }
    res(0, out, Vec::new())
}

async fn uninstall<O: Ops>(c: &WinCtx<'_, O>) -> CommandResult {
    let mut out = Vec::new();
    let mut err = Vec::new();

    match cleanup_legacy_worker(c).await {
        Ok(true) => out.push("removed bfm-worker".to_owned()),
        Ok(false) => {}
        Err(e) => err.push(e),
    }
    match cleanup_legacy_server(c).await {
        Ok(true) => out.push("removed bfm".to_owned()),
        Ok(false) => {}
        Err(e) => err.push(e),
    }

    let worker_manifest_file = worker_manifest_path(&c.home);
    let worker_manifest = read_manifest(&worker_manifest_file);
    let has_worker = worker_manifest_file.exists() || worker_pid_path(&c.home).exists();
    if has_worker {
        let wk_image = worker_manifest.as_ref().map_or_else(
            || WORKER_IMAGE.to_owned(),
            |m| expected_image_name(&m.exe, WORKER_IMAGE),
        );
        if let Err(e) = stop_process(&worker_pid_path(&c.home), &wk_image, c).await {
            err.push(format!("failed to stop {WORKER_NAME}: {e}"));
        }
        let expected_wk = worker_manifest
            .as_ref()
            .filter(|m| m.task_name == WORKER_TASK)
            .map(|m| m.autostart);
        if let Err(e) =
            unregister_autostart(WORKER_TASK, &worker_task_xml_path(&c.home), expected_wk, c)
        {
            err.push(e);
        }
        let _ = std::fs::remove_file(&worker_manifest_file);
        let _ = std::fs::remove_file(worker_pid_path(&c.home));
        out.push(format!("removed {WORKER_NAME}"));
        out.push(format!(
            "worker manifest: {} (deleted)",
            worker_manifest_file.display()
        ));
    }

    let server_manifest_file = server_manifest_path(&c.home);
    let server_manifest = read_manifest(&server_manifest_file);
    let has_server = server_manifest_file.exists()
        || server_pid_path(&c.home).exists()
        || server_task_xml_path(&c.home).exists();
    if has_server {
        let srv_image = server_manifest.as_ref().map_or_else(
            || SERVER_IMAGE.to_owned(),
            |m| expected_image_name(&m.exe, SERVER_IMAGE),
        );
        if let Err(e) = stop_process(&server_pid_path(&c.home), &srv_image, c).await {
            err.push(format!("failed to stop {SERVER_NAME}: {e}"));
        }
        let expected_srv = server_manifest.as_ref().map(|m| m.autostart);
        let task_name = server_manifest
            .as_ref()
            .map_or(SERVER_TASK, |m| m.task_name.as_str());
        if let Err(e) =
            unregister_autostart(task_name, &server_task_xml_path(&c.home), expected_srv, c)
        {
            err.push(e);
        }
        let _ = std::fs::remove_file(&server_manifest_file);
        let _ = std::fs::remove_file(server_pid_path(&c.home));
        out.push(format!("removed {SERVER_NAME}"));
        out.push(format!(
            "manifest: {} (deleted)",
            server_manifest_file.display()
        ));
    }

    if out.is_empty() && err.is_empty() {
        out.push(format!("{SERVER_NAME} is not installed"));
    }
    res(u32::from(!err.is_empty()), out, err)
}

async fn append_worker_status<O: Ops>(c: &WinCtx<'_, O>, out: &mut Vec<String>) -> Option<bool> {
    let (wk_manifest, _, wk_pid_path) = active_worker_manifest(&c.home)?;
    let port = read_worker_aclp_port(&c.home);
    let addr = read_worker_aclp_listen_address(&c.home);
    let image = expected_image_name(&wk_manifest.exe, WORKER_IMAGE);
    let pid = running_pid(&wk_pid_path, &image, c);
    let running = pid.is_some() || !c.ops.free(&addr, port).await;
    out.push(if running {
        format!("worker: {WORKER_NAME} is running (port {port})")
    } else {
        format!("worker: {WORKER_NAME} is not running (port {port})")
    });
    out.push(format!(
        "worker state: {}",
        if running { "running" } else { "stopped" }
    ));
    out.push(format!(
        "worker pid: {}",
        pid.map_or("none".to_owned(), |p| p.to_string())
    ));
    out.push(format!("worker log: {}", worker_log_path(&c.home)));
    Some(running)
}

async fn status<O: Ops>(cfg: &Config, c: &WinCtx<'_, O>) -> CommandResult {
    let Some((srv_manifest, _, srv_pid_path)) = active_server_manifest(&c.home) else {
        let mut out = vec![
            format!("{SERVER_NAME} is not installed"),
            format!("manifest: {}", server_manifest_path(&c.home).display()),
        ];
        let _ = append_worker_status(c, &mut out).await;
        return res(1, out, Vec::new());
    };
    let srv_image = expected_image_name(&srv_manifest.exe, SERVER_IMAGE);
    let pid = running_pid(&srv_pid_path, &srv_image, c);
    let up = u16::try_from(cfg.listen_port).is_ok_and(|p| p > 0)
        && c.ops
            .probe(
                &cfg.listen_address,
                u16::try_from(cfg.listen_port).unwrap_or(0),
            )
            .await
            == Health::Answering;
    let headline = if up {
        format!("{SERVER_NAME} is running and answering")
    } else if pid.is_some() {
        format!("{SERVER_NAME} is running but not answering")
    } else {
        format!("{SERVER_NAME} is not answering")
    };
    let mut out = vec![
        headline,
        format!(
            "state: {}",
            if pid.is_some() { "running" } else { "stopped" }
        ),
        format!("pid: {}", pid.map_or("none".to_owned(), |p| p.to_string())),
        format!(
            "autostart: {}",
            autostart_label(srv_manifest.autostart, &srv_manifest.task_name)
        ),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("log: {}", server_log_path(&c.home)),
    ];
    let worker_ok = append_worker_status(c, &mut out).await.unwrap_or(true);
    res(u32::from(!up || !worker_ok), out, Vec::new())
}

pub async fn doctor_report<O: Ops>(cfg: &Config, c: &WinCtx<'_, O>) -> (Vec<String>, Vec<String>) {
    let Some((srv_manifest, _, srv_pid_path)) = active_server_manifest(&c.home) else {
        return (Vec::new(), Vec::new());
    };
    let srv_image = expected_image_name(&srv_manifest.exe, SERVER_IMAGE);
    let Some(pid) = running_pid(&srv_pid_path, &srv_image, c) else {
        return (
            Vec::new(),
            vec![format!(
                "service: {SERVER_NAME} is installed but not running, so agents get no memory; run `superaligned service start` and check {}",
                server_log_path(&c.home)
            )],
        );
    };
    let Ok(port) = u16::try_from(cfg.listen_port) else {
        return (
            vec![format!("service: {SERVER_NAME} is running (pid {pid})")],
            Vec::new(),
        );
    };
    let listening = !c.ops.free(&cfg.listen_address, port).await;
    let mut out = Vec::new();
    let mut err = Vec::new();
    if listening {
        out.push(format!(
            "service: {SERVER_NAME} is running (pid {pid}) and listening for agents on {}:{port}",
            cfg.listen_address
        ));
    } else {
        err.push(format!(
            "service: {SERVER_NAME} is running (pid {pid}) but nothing listens for agents on {}:{port}; run `superaligned service restart` and check {}",
            cfg.listen_address,
            server_log_path(&c.home)
        ));
    }
    if srv_manifest.autostart == AutostartKind::RegistryRun {
        out.push(format!(
            "service: autostart registered via {HKCU_RUN_KEY}\\{}",
            srv_manifest.task_name
        ));
    }
    (out, err)
}

pub fn restart_server_only<O: Ops>(c: &WinCtx<'_, O>) -> Result<(), String> {
    if needs_server_migration(&c.home) {
        return Err(
            "legacy server service requires migration; run `superaligned service install`"
                .to_owned(),
        );
    }
    let Some((srv_manifest, _, srv_pid_path)) = active_server_manifest(&c.home) else {
        return Err(format!("{SERVER_NAME} is not installed"));
    };
    let image = expected_image_name(&srv_manifest.exe, SERVER_IMAGE);
    stop_process_sync(&srv_pid_path, &image, c)?;
    let _ = start_manifest(&srv_manifest, &srv_pid_path, SERVER_IMAGE, c)?;
    Ok(())
}

pub fn restart_worker_only<O: Ops>(c: &WinCtx<'_, O>) -> Result<(), String> {
    if needs_worker_migration(&c.home) {
        return Err(
            "legacy worker service requires migration; run `superaligned service install`"
                .to_owned(),
        );
    }
    let Some((wk_manifest, _, wk_pid_path)) = active_worker_manifest(&c.home) else {
        return Err(format!("{WORKER_NAME} is not installed"));
    };
    let image = expected_image_name(&wk_manifest.exe, WORKER_IMAGE);
    stop_process_sync(&wk_pid_path, &image, c)?;
    let _ = start_manifest(&wk_manifest, &wk_pid_path, WORKER_IMAGE, c)?;
    Ok(())
}

async fn install_cloud_worker<O: Ops>(server_url: &str, c: &WinCtx<'_, O>) -> CommandResult {
    let Some(worker_exe) = find_worker_binary(&c.exe, &c.env_path) else {
        return res(
            1,
            Vec::new(),
            vec!["could not find superaligned-worker binary on PATH".to_owned()],
        );
    };
    if let Err(e) = init::ensure_cloud_worker_config_with(
        &c.home,
        server_url,
        &init::WorkerProviderChoice::Passthrough,
        false,
    ) {
        return res(1, Vec::new(), vec![e]);
    }
    let raw_cfg = worker_config_path(&c.home).to_string_lossy().into_owned();
    let worker_cfg = absolute(&raw_cfg);
    let worker_log = worker_log_path(&c.home);
    let worker_dir = windows_parent_dir(&worker_cfg);
    let manifest_path = worker_manifest_path(&c.home);
    let pid_path = worker_pid_path(&c.home);
    let xml_path = worker_task_xml_path(&c.home);

    for p in [Path::new(&worker_log), manifest_path.as_path()] {
        if let Some(parent) = p.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return res(1, Vec::new(), vec![format!("{}: {e}", parent.display())]);
        }
    }

    if let Err(e) = cleanup_legacy_worker(c).await {
        return res(1, Vec::new(), vec![e]);
    }
    let prev_image = read_manifest(&manifest_path).map_or_else(
        || expected_image_name(&worker_exe, WORKER_IMAGE),
        |m| expected_image_name(&m.exe, WORKER_IMAGE),
    );
    if let Err(e) = stop_process(&pid_path, &prev_image, c).await {
        return res(1, Vec::new(), vec![e]);
    }

    let autostart = match register_autostart(
        &AutostartRegistration {
            task_name: WORKER_TASK,
            xml_path: &xml_path,
            description: "Superaligned ACLP memory worker",
            exe: &c.exe,
            args: &["service", "start"],
            working_dir: &worker_dir,
        },
        c,
    ) {
        Ok(kind) => kind,
        Err(e) => return res(1, Vec::new(), vec![e]),
    };

    let manifest = ServiceManifest {
        exe: worker_exe,
        args: vec!["--config".to_owned(), worker_cfg.clone()],
        config: worker_cfg.clone(),
        log: worker_log.clone(),
        working_dir: worker_dir,
        path: c.env_path.clone(),
        autostart,
        task_name: WORKER_TASK.to_owned(),
    };
    if let Err(e) = write_manifest(&manifest_path, &manifest) {
        return res(1, Vec::new(), vec![e]);
    }

    let pid = match start_manifest(&manifest, &pid_path, WORKER_IMAGE, c) {
        Ok(pid) => pid,
        Err(e) => {
            return res(
                1,
                vec![format!("wrote {}", manifest_path.display())],
                vec![format!(
                    "worker ({WORKER_NAME}) failed to start: {e}; check {worker_log}"
                )],
            );
        }
    };
    let aclp_port = read_worker_aclp_port(&c.home);
    res(
        0,
        vec![
            format!("installed {WORKER_NAME} (cloud mode -> {server_url})"),
            format!("worker manifest: {}", manifest_path.display()),
            format!("autostart: {}", autostart_label(autostart, WORKER_TASK)),
            format!("worker config: {worker_cfg}"),
            format!("worker pid: {pid}"),
            format!("worker log: {worker_log}"),
            format!("worker port: {aclp_port}"),
        ],
        Vec::new(),
    )
}

pub async fn run_cloud_worker<O: Ops>(
    sub: Option<&str>,
    server_url: &str,
    c: &WinCtx<'_, O>,
) -> CommandResult {
    match sub {
        Some("install") => install_cloud_worker(server_url, c).await,
        Some("start") => {
            if needs_worker_migration(&c.home) {
                return install_cloud_worker(server_url, c).await;
            }
            let Some((wk_manifest, _, wk_pid_path)) = active_worker_manifest(&c.home) else {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "{WORKER_NAME} is not installed. Run `superaligned service install` first."
                    )],
                );
            };
            match start_manifest(&wk_manifest, &wk_pid_path, WORKER_IMAGE, c) {
                Ok(pid) => res(
                    0,
                    vec![
                        format!("started {WORKER_NAME}"),
                        format!("worker pid: {pid}"),
                    ],
                    Vec::new(),
                ),
                Err(e) => res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "worker ({WORKER_NAME}) failed to start: {e}; check {}",
                        worker_log_path(&c.home)
                    )],
                ),
            }
        }
        Some("stop") => {
            let wk = active_worker_manifest(&c.home);
            if wk.is_none() && !worker_pid_path(&c.home).exists() {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "{WORKER_NAME} is not installed. Run `superaligned service install` first."
                    )],
                );
            }
            let (pid_path, image) = match wk {
                Some((m, _, p)) => (p, expected_image_name(&m.exe, WORKER_IMAGE)),
                None => (worker_pid_path(&c.home), WORKER_IMAGE.to_owned()),
            };
            match stop_process(&pid_path, &image, c).await {
                Ok(true) => res(0, vec![format!("stopped {WORKER_NAME}")], Vec::new()),
                Ok(false) => res(
                    0,
                    vec![format!("{WORKER_NAME} is already stopped")],
                    Vec::new(),
                ),
                Err(e) => res(
                    1,
                    Vec::new(),
                    vec![format!("failed to stop {WORKER_NAME}: {e}")],
                ),
            }
        }
        Some("restart") => {
            if needs_worker_migration(&c.home) {
                return install_cloud_worker(server_url, c).await;
            }
            let Some((wk_manifest, _, wk_pid_path)) = active_worker_manifest(&c.home) else {
                return res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "{WORKER_NAME} is not installed. Run `superaligned service install` first."
                    )],
                );
            };
            let image = expected_image_name(&wk_manifest.exe, WORKER_IMAGE);
            if let Err(e) = stop_process(&wk_pid_path, &image, c).await {
                return res(
                    1,
                    Vec::new(),
                    vec![format!("failed to stop {WORKER_NAME}: {e}")],
                );
            }
            match start_manifest(&wk_manifest, &wk_pid_path, WORKER_IMAGE, c) {
                Ok(pid) => res(
                    0,
                    vec![
                        format!("restarted {WORKER_NAME}"),
                        format!("worker pid: {pid}"),
                    ],
                    Vec::new(),
                ),
                Err(e) => res(
                    1,
                    Vec::new(),
                    vec![format!(
                        "worker ({WORKER_NAME}) failed to restart: {e}; check {}",
                        worker_log_path(&c.home)
                    )],
                ),
            }
        }
        Some("status") => {
            let mut out = vec![format!("mode: cloud ({server_url})")];
            let worker_ok = append_worker_status(c, &mut out).await.unwrap_or_else(|| {
                out.push(format!(
                    "worker: {WORKER_NAME} is not installed (run `superaligned service install`)"
                ));
                false
            });
            res(u32::from(!worker_ok), out, Vec::new())
        }
        Some("uninstall") => {
            let mut out = Vec::new();
            let mut err = Vec::new();
            match cleanup_legacy_worker(c).await {
                Ok(true) => out.push("removed bfm-worker".to_owned()),
                Ok(false) => {}
                Err(e) => err.push(e),
            }
            let manifest_file = worker_manifest_path(&c.home);
            let manifest = read_manifest(&manifest_file);
            let has_worker = manifest_file.exists()
                || worker_pid_path(&c.home).exists()
                || worker_task_xml_path(&c.home).exists();
            if has_worker {
                let image = manifest.as_ref().map_or_else(
                    || WORKER_IMAGE.to_owned(),
                    |m| expected_image_name(&m.exe, WORKER_IMAGE),
                );
                if let Err(e) = stop_process(&worker_pid_path(&c.home), &image, c).await {
                    err.push(format!("failed to stop {WORKER_NAME}: {e}"));
                }
                let expected_autostart = manifest.as_ref().map(|m| m.autostart);
                let task_name = manifest
                    .as_ref()
                    .map_or(WORKER_TASK, |m| m.task_name.as_str());
                if let Err(e) = unregister_autostart(
                    task_name,
                    &worker_task_xml_path(&c.home),
                    expected_autostart,
                    c,
                ) {
                    err.push(e);
                }
                let _ = std::fs::remove_file(&manifest_file);
                let _ = std::fs::remove_file(worker_pid_path(&c.home));
                out.push(format!("removed {WORKER_NAME}"));
                out.push(format!(
                    "worker manifest: {} (deleted)",
                    manifest_file.display()
                ));
            }
            if out.is_empty() && err.is_empty() {
                out.push(format!("{WORKER_NAME} is not installed"));
            }
            res(u32::from(!err.is_empty()), out, err)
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
    c: &WinCtx<'_, O>,
) -> Option<CommandResult> {
    Some(match sub {
        Some("install") => install(cfg, config_path, c).await,
        Some("uninstall") => uninstall(c).await,
        Some("start") => start(cfg, config_path, c).await,
        Some("stop") => stop(c).await,
        Some("restart") => restart(cfg, config_path, c).await,
        Some("status") => status(cfg, c).await,
        _ => return None,
    })
}

pub fn exec_hidden(program: &str, args: &[&str]) -> Exec {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).stdin(std::process::Stdio::null());
    crate::platform::configure_no_window(&mut cmd);
    match cmd.output() {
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

pub fn spawn_detached(spec: &SpawnSpec) -> Result<u32, String> {
    if let Some(parent) = Path::new(&spec.log_path).parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let stdout_file = crate::platform::private_opts()
        .create(true)
        .append(true)
        .open(&spec.log_path)
        .map_err(|e| format!("{}: {e}", spec.log_path))?;
    let stderr_file = stdout_file
        .try_clone()
        .map_err(|e| format!("{}: {e}", spec.log_path))?;
    let mut cmd = std::process::Command::new(&spec.exe);
    cmd.args(&spec.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file))
        .env("PATH", &spec.env_path);
    if !spec.home.is_empty() {
        cmd.env("HOME", &spec.home);
        cmd.env("USERPROFILE", &spec.home);
    }
    if !spec.working_dir.is_empty() && Path::new(&spec.working_dir).is_dir() {
        cmd.current_dir(&spec.working_dir);
    }
    crate::platform::configure_background_process(&mut cmd);
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {}: {e}", spec.exe))?;
    Ok(child.id())
}

fn current_user(sys: &Sys) -> String {
    let user = env_value(&sys.env, "USERNAME")
        .or_else(|| env_value(&sys.env, "USER"))
        .unwrap_or_default();
    if let Some(domain) = env_value(&sys.env, "USERDOMAIN")
        && !user.is_empty()
    {
        return format!("{domain}\\{user}");
    }
    if !user.is_empty() {
        return user;
    }
    let out = exec_hidden("whoami", &[]);
    if out.status == Some(0) {
        let who = out.stdout.trim();
        if !who.is_empty() {
            return who.to_owned();
        }
    }
    String::new()
}

pub fn real_ctx(sys: &Sys) -> WinCtx<'static, RealOps> {
    real_ctx_for(sys, crate::install_paths::hook_binary_path())
}

pub fn real_ctx_for(sys: &Sys, exe: String) -> WinCtx<'static, RealOps> {
    let env_path = crate::platform::service_path(&sys.home, &exe, &sys.env);
    WinCtx {
        home: sys.home.clone(),
        user: current_user(sys),
        exe,
        env_path,
        run: &exec_hidden,
        spawn: &spawn_detached,
        ops: &RealOps,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use super::*;

    struct FakeOps {
        answering: AtomicBool,
        port_busy: AtomicBool,
        clock: AtomicU64,
    }

    impl FakeOps {
        fn live() -> Self {
            Self {
                answering: AtomicBool::new(true),
                port_busy: AtomicBool::new(true),
                clock: AtomicU64::new(0),
            }
        }

        fn silent() -> Self {
            Self {
                answering: AtomicBool::new(false),
                port_busy: AtomicBool::new(false),
                clock: AtomicU64::new(0),
            }
        }

        fn set_up(&self, up: bool) {
            self.answering.store(up, Ordering::SeqCst);
            self.port_busy.store(up, Ordering::SeqCst);
        }
    }

    impl Ops for FakeOps {
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            if self.answering.load(Ordering::SeqCst) {
                Health::Answering
            } else {
                Health::Silent
            }
        }

        async fn free(&self, _a: &str, _p: u16) -> bool {
            !self.port_busy.load(Ordering::SeqCst)
        }

        fn now(&self) -> f64 {
            self.clock.fetch_add(5_000, Ordering::SeqCst) as f64
        }

        async fn wait(&self, _ms: u64) {}
    }

    struct FakeWin {
        procs: Mutex<BTreeMap<u32, String>>,
        tasks: Mutex<BTreeMap<String, String>>,
        run_keys: Mutex<BTreeMap<String, String>>,
        calls: Mutex<Vec<String>>,
        spawned: Mutex<Vec<SpawnSpec>>,
        next_pid: AtomicU32,
        deny_schtasks: AtomicBool,
        fail_server_spawn: AtomicBool,
        fail_worker_spawn: AtomicBool,
    }

    impl FakeWin {
        fn new() -> Self {
            Self {
                procs: Mutex::new(BTreeMap::new()),
                tasks: Mutex::new(BTreeMap::new()),
                run_keys: Mutex::new(BTreeMap::new()),
                calls: Mutex::new(Vec::new()),
                spawned: Mutex::new(Vec::new()),
                next_pid: AtomicU32::new(4000),
                deny_schtasks: AtomicBool::new(false),
                fail_server_spawn: AtomicBool::new(false),
                fail_worker_spawn: AtomicBool::new(false),
            }
        }

        fn run(&self, program: &str, args: &[&str]) -> Exec {
            if let Ok(mut c) = self.calls.lock() {
                c.push(format!("{program} {}", args.join(" ")));
            }
            match program {
                "schtasks" => match args.first().copied() {
                    Some("/Create") => {
                        if self.deny_schtasks.load(Ordering::SeqCst) {
                            return Exec {
                                status: Some(1),
                                stdout: String::new(),
                                stderr: "ERROR: Access is denied.".to_owned(),
                            };
                        }
                        let tn = args
                            .windows(2)
                            .find(|w| w[0] == "/TN")
                            .map(|w| w[1].to_owned())
                            .unwrap_or_default();
                        let xml = args
                            .windows(2)
                            .find(|w| w[0] == "/XML")
                            .map(|w| w[1].to_owned())
                            .unwrap_or_default();
                        if let Ok(mut t) = self.tasks.lock() {
                            t.insert(tn, xml);
                        }
                        Exec {
                            status: Some(0),
                            stdout: "SUCCESS: The scheduled task has been created.".to_owned(),
                            stderr: String::new(),
                        }
                    }
                    Some("/Delete") => {
                        let tn = args
                            .windows(2)
                            .find(|w| w[0] == "/TN")
                            .map(|w| w[1])
                            .unwrap_or("");
                        if self.deny_schtasks.load(Ordering::SeqCst) {
                            return Exec {
                                status: Some(1),
                                stdout: String::new(),
                                stderr: "ERROR: Access is denied.".to_owned(),
                            };
                        }
                        let removed = self
                            .tasks
                            .lock()
                            .ok()
                            .and_then(|mut t| t.remove(tn))
                            .is_some();
                        if removed {
                            Exec {
                                status: Some(0),
                                stdout: "SUCCESS: The scheduled task was successfully deleted."
                                    .to_owned(),
                                stderr: String::new(),
                            }
                        } else {
                            Exec {
                                status: Some(1),
                                stdout: String::new(),
                                stderr: "ERROR: The system cannot find the file specified."
                                    .to_owned(),
                            }
                        }
                    }
                    _ => Exec {
                        status: Some(0),
                        stdout: String::new(),
                        stderr: String::new(),
                    },
                },
                "reg" => match args.first().copied() {
                    Some("add") => {
                        let name = args
                            .windows(2)
                            .find(|w| w[0] == "/v")
                            .map(|w| w[1].to_owned())
                            .unwrap_or_default();
                        let val = args
                            .windows(2)
                            .find(|w| w[0] == "/d")
                            .map(|w| w[1].to_owned())
                            .unwrap_or_default();
                        if let Ok(mut r) = self.run_keys.lock() {
                            r.insert(name, val);
                        }
                        Exec {
                            status: Some(0),
                            stdout: "The operation completed successfully.".to_owned(),
                            stderr: String::new(),
                        }
                    }
                    Some("delete") => {
                        let name = args
                            .windows(2)
                            .find(|w| w[0] == "/v")
                            .map(|w| w[1])
                            .unwrap_or("");
                        let removed = self
                            .run_keys
                            .lock()
                            .ok()
                            .and_then(|mut r| r.remove(name))
                            .is_some();
                        if removed {
                            Exec {
                                status: Some(0),
                                stdout: "The operation completed successfully.".to_owned(),
                                stderr: String::new(),
                            }
                        } else {
                            Exec {
                                status: Some(1),
                                stdout: String::new(),
                                stderr: "ERROR: The system was unable to find the specified registry key or value.".to_owned(),
                            }
                        }
                    }
                    _ => Exec {
                        status: Some(0),
                        stdout: String::new(),
                        stderr: String::new(),
                    },
                },
                "tasklist" => {
                    let filter = args
                        .windows(2)
                        .find(|w| w[0] == "/FI")
                        .map(|w| w[1])
                        .unwrap_or("");
                    let pid = filter
                        .strip_prefix("PID eq ")
                        .and_then(|s| s.parse::<u32>().ok());
                    let found = pid.and_then(|p| {
                        self.procs
                            .lock()
                            .ok()
                            .and_then(|m| m.get(&p).cloned())
                            .map(|img| (p, img))
                    });
                    let stdout = match found {
                        Some((p, img)) => {
                            format!("\"{img}\",\"{p}\",\"Console\",\"1\",\"18,400 K\"\r\n")
                        }
                        None => {
                            "INFO: No tasks are running which match the specified criteria.\r\n"
                                .to_owned()
                        }
                    };
                    Exec {
                        status: Some(0),
                        stdout,
                        stderr: String::new(),
                    }
                }
                "taskkill" => {
                    let pid = args
                        .windows(2)
                        .find(|w| w[0] == "/PID")
                        .and_then(|w| w[1].parse::<u32>().ok());
                    if let Some(p) = pid
                        && let Ok(mut m) = self.procs.lock()
                    {
                        m.remove(&p);
                    }
                    Exec {
                        status: Some(0),
                        stdout: "SUCCESS: The process has been terminated.".to_owned(),
                        stderr: String::new(),
                    }
                }
                _ => Exec {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: format!("unexpected command: {program}"),
                },
            }
        }

        fn spawn(&self, spec: &SpawnSpec) -> Result<u32, String> {
            let is_worker = spec.exe.contains("worker");
            if is_worker && self.fail_worker_spawn.load(Ordering::SeqCst) {
                return Err("worker spawn denied".to_owned());
            }
            if !is_worker && self.fail_server_spawn.load(Ordering::SeqCst) {
                return Err("server spawn denied".to_owned());
            }
            if let Ok(mut s) = self.spawned.lock() {
                s.push(spec.clone());
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let default_img = if is_worker {
                WORKER_IMAGE
            } else {
                SERVER_IMAGE
            };
            let img = expected_image_name(&spec.exe, default_img);
            if let Ok(mut p) = self.procs.lock() {
                p.insert(pid, img);
            }
            Ok(pid)
        }

        fn has_task(&self, name: &str) -> bool {
            self.tasks
                .lock()
                .map(|m| m.contains_key(name))
                .unwrap_or(false)
        }

        fn run_key(&self, name: &str) -> Option<String> {
            self.run_keys.lock().ok().and_then(|m| m.get(name).cloned())
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    fn temp_home(tag: &str) -> (PathBuf, String, String) {
        let root = std::env::temp_dir().join(format!("sa-win-svc-{tag}-{}", uuid::Uuid::new_v4()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let sa_name = if cfg!(windows) {
            "superaligned.exe"
        } else {
            "superaligned"
        };
        let wk_name = if cfg!(windows) {
            "superaligned-worker.exe"
        } else {
            "superaligned-worker"
        };
        let sa = bin.join(sa_name);
        let wk = bin.join(wk_name);
        std::fs::write(&sa, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&wk, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        let _ = crate::platform::set_mode(&sa, 0o755);
        let _ = crate::platform::set_mode(&wk, 0o755);
        let home = root.to_string_lossy().into_owned();
        let exe = sa.to_string_lossy().into_owned();
        (root, home, exe)
    }

    fn test_cfg() -> Config {
        let raw = superaligned_engine::core::toml_json::parse(
            "database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = 8787\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        superaligned_engine::service::config::parse_config(
            &raw,
            &superaligned_engine::core::compat::Env::new(),
        )
        .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[test]
    fn task_xml_renders_escapes_and_encodes_utf16_le_with_bom() {
        let xml = render_task_xml(
            "Superaligned & <memory> \"server\"",
            "DESKTOP\\Alice & Bob",
            r"C:\Program Files\Superaligned\superaligned.exe",
            &["service", "start", "--config", r"C:\Users\A&B\config.toml"],
            r"C:\Users\A&B",
        );
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n"));
        assert!(xml.contains(
            "<Description>Superaligned &amp; &lt;memory&gt; &quot;server&quot;</Description>"
        ));
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<UserId>DESKTOP\\Alice &amp; Bob</UserId>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<Hidden>true</Hidden>"));
        assert!(xml.contains(r"<Command>C:\Program Files\Superaligned\superaligned.exe</Command>"));
        assert!(xml.contains(
            r"<Arguments>service start --config C:\Users\A&amp;B\config.toml</Arguments>"
        ));
        assert!(xml.contains(r"<WorkingDirectory>C:\Users\A&amp;B</WorkingDirectory>"));

        let bytes = encode_utf16_le_bom(&xml);
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        let (pairs, rem) = bytes[2..].as_chunks::<2>();
        assert!(rem.is_empty());
        let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let decoded = String::from_utf16(&units).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(decoded, xml);
    }

    #[test]
    fn windows_command_quoting_handles_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("service"), "service");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\Superaligned\superaligned.exe"),
            r#""C:\Program Files\Superaligned\superaligned.exe""#
        );
        assert_eq!(
            quote_windows_arg(r"C:\Users\my dir\"),
            r#""C:\Users\my dir\\""#
        );
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(
            format_run_value(
                r"C:\Program Files\Superaligned\superaligned.exe",
                &[
                    "service",
                    "start",
                    "--config",
                    r"C:\Users\Alice Smith\config.toml"
                ],
            ),
            r#""C:\Program Files\Superaligned\superaligned.exe" service start --config "C:\Users\Alice Smith\config.toml""#
        );
    }

    #[test]
    fn tasklist_csv_verifies_pid_and_image_and_rejects_reused_or_localized_non_match() {
        let matched = "\"superaligned.exe\",\"4120\",\"Console\",\"1\",\"24,512 K\"\r\n";
        assert!(tasklist_matches_pid(matched, 4120, "superaligned.exe"));
        assert!(tasklist_matches_pid(matched, 4120, "SUPERALIGNED.EXE"));
        assert!(!tasklist_matches_pid(matched, 4121, "superaligned.exe"));

        let reused = "\"notepad.exe\",\"4120\",\"Console\",\"1\",\"8,192 K\"\r\n";
        assert!(!tasklist_matches_pid(reused, 4120, "superaligned.exe"));

        let en_none = "INFO: No tasks are running which match the specified criteria.\r\n";
        assert!(!tasklist_matches_pid(en_none, 4120, "superaligned.exe"));

        let de_none =
            "INFORMATION: Es werden keine Aufgaben mit den angegebenen Kriterien ausgeführt.\r\n";
        assert!(!tasklist_matches_pid(de_none, 4120, "superaligned.exe"));

        let jp_none = "情報: 指定された条件に一致するタスク 4120 は実行されていません。\r\n";
        assert!(!tasklist_matches_pid(jp_none, 4120, "superaligned.exe"));

        let bom_csv =
            "\u{feff}\"superaligned-worker.exe\",\"9001\",\"Services\",\"0\",\"12 345 Ko\"\r\n";
        assert!(tasklist_matches_pid(
            bom_csv,
            9001,
            "superaligned-worker.exe"
        ));
    }

    #[tokio::test]
    async fn full_local_lifecycle_covers_install_status_stop_start_restart_and_uninstall() {
        let (root, home, exe) = temp_home("local");
        let cfg_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(p) = Path::new(&cfg_path).parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&cfg_path, "database_url = \"postgres://u@127.0.0.1:1/x\"\n")
            .unwrap_or_else(|e| panic!("{e}"));

        let fake = FakeWin::new();
        let ops = FakeOps::live();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe,
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &ops,
        };
        let cfg = test_cfg();

        let inst = run(&cfg, Some("install"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(server_manifest_path(&home).exists());
        assert!(worker_manifest_path(&home).exists());
        assert!(server_task_xml_path(&home).exists());
        assert!(worker_config_path(&home).exists());
        assert!(fake.has_task(SERVER_TASK));
        assert!(worker_installed(&home));
        assert_eq!(
            installed_config(&home).as_deref(),
            Some(absolute(&cfg_path).as_str())
        );
        assert_eq!(detect_loaded(&c), (true, true, false));
        let xml_bytes = std::fs::read(server_task_xml_path(&home)).unwrap_or_default();
        assert_eq!(&xml_bytes[..2], &[0xFF, 0xFE]);

        let st = run(&cfg, Some("status"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("status"));
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        let st_text = st.out.join("\n");
        assert!(
            st_text.contains("superaligned is running and answering"),
            "{st_text}"
        );
        assert!(
            st_text.contains("task scheduler (Superaligned)"),
            "{st_text}"
        );
        assert!(
            st_text.contains("worker: superaligned-worker is running (port 8788)"),
            "{st_text}"
        );

        let stopped = run(&cfg, Some("stop"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("stop"));
        assert_eq!(stopped.exit_code, 0, "{:?}", stopped.err);
        assert_eq!(detect_loaded(&c), (false, false, false));
        assert!(server_manifest_path(&home).exists());
        ops.set_up(false);
        let st_down = run(&cfg, Some("status"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("status"));
        assert_eq!(st_down.exit_code, 1, "{:?}", st_down.out);

        ops.set_up(true);
        let started = run(&cfg, Some("start"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("start"));
        assert_eq!(started.exit_code, 0, "{:?}", started.err);
        assert_eq!(detect_loaded(&c), (true, true, false));
        assert!(started.out.iter().any(|l| l == "started superaligned"));
        assert!(
            started
                .out
                .iter()
                .any(|l| l == "started superaligned-worker")
        );

        let pid_before = read_pid(&server_pid_path(&home));
        let wk_pid_before = read_pid(&worker_pid_path(&home));
        let restarted = run(&cfg, Some("restart"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("restart"));
        assert_eq!(restarted.exit_code, 0, "{:?}", restarted.err);
        assert_ne!(read_pid(&server_pid_path(&home)), pid_before);
        assert_ne!(read_pid(&worker_pid_path(&home)), wk_pid_before);
        assert_eq!(detect_loaded(&c), (true, true, false));

        assert!(restart_server_only(&c).is_ok());
        assert!(restart_worker_only(&c).is_ok());

        let uninst = run(&cfg, Some("uninstall"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("uninstall"));
        assert_eq!(uninst.exit_code, 0, "{:?}", uninst.err);
        assert!(!server_manifest_path(&home).exists());
        assert!(!worker_manifest_path(&home).exists());
        assert!(!server_task_xml_path(&home).exists());
        assert!(!fake.has_task(SERVER_TASK));
        assert!(!worker_installed(&home));
        assert_eq!(detect_loaded(&c), (false, false, false));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn schtasks_access_denied_falls_back_to_hkcu_run_and_uninstalls_both_cleanly() {
        let (root, home, exe) = temp_home("fallback");
        let cfg_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(p) = Path::new(&cfg_path).parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&cfg_path, "database_url = \"postgres://u@127.0.0.1:1/x\"\n")
            .unwrap_or_else(|e| panic!("{e}"));

        let fake = FakeWin::new();
        fake.deny_schtasks.store(true, Ordering::SeqCst);
        let ops = FakeOps::live();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c = WinCtx {
            home: home.clone(),
            user: "WIN\\standard".to_owned(),
            exe,
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &ops,
        };
        let cfg = test_cfg();

        let inst = run(&cfg, Some("install"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(!fake.has_task(SERVER_TASK));
        let reg_val = fake
            .run_key(SERVER_TASK)
            .unwrap_or_else(|| panic!("expected HKCU Run value"));
        assert!(reg_val.contains("service start --config"), "{reg_val}");
        assert!(
            inst.out.iter().any(|l| l.contains("registry run")),
            "{:?}",
            inst.out
        );
        assert!(!server_task_xml_path(&home).exists());

        let (doc_out, doc_err) = doctor_report(&cfg, &c).await;
        assert!(doc_err.is_empty(), "{doc_err:?}");
        assert!(
            doc_out.iter().any(|l| l.contains(HKCU_RUN_KEY)),
            "{doc_out:?}"
        );

        let uninst = run(&cfg, Some("uninstall"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("uninstall"));
        assert_eq!(uninst.exit_code, 0, "{:?}", uninst.err);
        assert!(fake.run_key(SERVER_TASK).is_none());
        let calls = fake.calls();
        assert!(
            calls
                .iter()
                .any(|l| l.starts_with("schtasks /Delete /TN Superaligned")),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|l| l.starts_with(
                "reg delete HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run /v Superaligned"
            )),
            "{calls:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn stop_never_kills_a_reused_pid_with_different_image_name() {
        let (root, home, exe) = temp_home("reused-pid");
        let cfg_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(p) = Path::new(&cfg_path).parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&cfg_path, "database_url = \"postgres://u@127.0.0.1:1/x\"\n")
            .unwrap_or_else(|e| panic!("{e}"));

        let fake = FakeWin::new();
        let ops = FakeOps::live();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe,
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &ops,
        };
        let cfg = test_cfg();

        let inst = run(&cfg, Some("install"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("install"));
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        let pid = read_pid(&server_pid_path(&home)).unwrap_or(0);
        assert!(pid > 0);
        if let Ok(mut procs) = fake.procs.lock() {
            procs.insert(pid, "notepad.exe".to_owned());
        }

        let stopped = run(&cfg, Some("stop"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("stop"));
        assert_eq!(stopped.exit_code, 0, "{:?}", stopped.err);
        let kill_calls: Vec<String> = fake
            .calls()
            .into_iter()
            .filter(|l| l.starts_with(&format!("taskkill /PID {pid}")))
            .collect();
        assert!(
            kill_calls.is_empty(),
            "must not kill reused PID: {kill_calls:?}"
        );
        assert!(!server_pid_path(&home).exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn cloud_worker_lifecycle_install_status_stop_start_restart_and_uninstall() {
        let (root, home, exe) = temp_home("cloud");
        let fake = FakeWin::new();
        let ops = FakeOps::live();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe,
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &ops,
        };

        let inst = run_cloud_worker(Some("install"), "https://app.superaligned.to", &c).await;
        assert_eq!(inst.exit_code, 0, "{:?}", inst.err);
        assert!(!server_manifest_path(&home).exists());
        assert!(worker_manifest_path(&home).exists());
        assert!(fake.has_task(WORKER_TASK));
        assert!(!fake.has_task(SERVER_TASK));
        assert_eq!(detect_loaded(&c), (false, true, false));

        let st = run_cloud_worker(Some("status"), "https://app.superaligned.to", &c).await;
        assert_eq!(st.exit_code, 0, "{:?}", st.out);
        assert!(
            st.out
                .join("\n")
                .contains("mode: cloud (https://app.superaligned.to)")
        );

        let stop_res = run_cloud_worker(Some("stop"), "https://app.superaligned.to", &c).await;
        assert_eq!(stop_res.exit_code, 0, "{:?}", stop_res.err);
        assert_eq!(detect_loaded(&c), (false, false, false));

        let start_res = run_cloud_worker(Some("start"), "https://app.superaligned.to", &c).await;
        assert_eq!(start_res.exit_code, 0, "{:?}", start_res.err);
        assert_eq!(detect_loaded(&c), (false, true, false));

        let rst = run_cloud_worker(Some("restart"), "https://app.superaligned.to", &c).await;
        assert_eq!(rst.exit_code, 0, "{:?}", rst.err);
        assert_eq!(detect_loaded(&c), (false, true, false));

        let un = run_cloud_worker(Some("uninstall"), "https://app.superaligned.to", &c).await;
        assert_eq!(un.exit_code, 0, "{:?}", un.err);
        assert!(!worker_manifest_path(&home).exists());
        assert!(!fake.has_task(WORKER_TASK));
        assert_eq!(detect_loaded(&c), (false, false, false));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn doctor_report_and_migration_detection_cover_all_states() {
        let (root, home, exe) = temp_home("doctor-mig");
        let cfg_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(p) = Path::new(&cfg_path).parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&cfg_path, "database_url = \"postgres://u@127.0.0.1:1/x\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = test_cfg();

        let fake = FakeWin::new();
        let ops = FakeOps::silent();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe: exe.clone(),
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &ops,
        };

        let (out, err) = doctor_report(&cfg, &c).await;
        assert!(out.is_empty() && err.is_empty());

        let legacy_cfg = superaligned_engine::core::compat::legacy_home_config(&home);
        write_manifest(
            &server_manifest_path(&home),
            &ServiceManifest {
                exe: r"C:\old\bfm.exe".to_owned(),
                args: vec!["serve".to_owned(), "--config".to_owned(), legacy_cfg],
                config: superaligned_engine::core::compat::legacy_home_config(&home),
                log: server_log_path(&home),
                working_dir: home.clone(),
                path: String::new(),
                autostart: AutostartKind::TaskScheduler,
                task_name: SERVER_TASK.to_owned(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        write_manifest(
            &worker_manifest_path(&home),
            &ServiceManifest {
                exe: r"C:\old\bfm-worker.exe".to_owned(),
                args: vec![],
                config: worker_config_path(&home).to_string_lossy().into_owned(),
                log: worker_log_path(&home),
                working_dir: home.clone(),
                path: String::new(),
                autostart: AutostartKind::TaskScheduler,
                task_name: SERVER_TASK.to_owned(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert!(needs_server_migration(&home));
        assert!(needs_worker_migration(&home));
        assert!(restart_server_only(&c).is_err());
        assert!(restart_worker_only(&c).is_err());

        let (out_down, err_down) = doctor_report(&cfg, &c).await;
        assert!(out_down.is_empty());
        assert!(
            err_down[0].contains("installed but not running"),
            "{err_down:?}"
        );

        ops.set_up(true);
        let migrated = run(&cfg, Some("restart"), &cfg_path, &c)
            .await
            .unwrap_or_else(|| panic!("restart"));
        assert_eq!(migrated.exit_code, 0, "{:?}", migrated.err);
        assert!(!needs_server_migration(&home));
        assert!(!needs_worker_migration(&home));
        assert_eq!(detect_loaded(&c), (true, true, false));

        let (out_live, err_live) = doctor_report(&cfg, &c).await;
        assert!(err_live.is_empty(), "{err_live:?}");
        assert!(
            out_live[0].contains("listening for agents on 127.0.0.1:8787"),
            "{out_live:?}"
        );

        ops.port_busy.store(false, Ordering::SeqCst);
        let (_out_nolisten, err_nolisten) = doctor_report(&cfg, &c).await;
        assert!(
            err_nolisten[0].contains("nothing listens for agents"),
            "{err_nolisten:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn install_and_restart_report_server_and_worker_failures_with_log_paths() {
        let (root, home, exe) = temp_home("failures");
        let cfg_path = superaligned_engine::core::compat::home_config(&home);
        if let Some(p) = Path::new(&cfg_path).parent() {
            std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(&cfg_path, "database_url = \"postgres://u@127.0.0.1:1/x\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = test_cfg();

        let fake = FakeWin::new();
        let silent = FakeOps::silent();
        let run_fn = |p: &str, a: &[&str]| fake.run(p, a);
        let spawn_fn = |s: &SpawnSpec| fake.spawn(s);
        let c_silent = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe: exe.clone(),
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &silent,
        };
        let srv_fail = install(&cfg, &cfg_path, &c_silent).await;
        assert_eq!(srv_fail.exit_code, 1);
        let srv_err = srv_fail.err.join("\n");
        assert!(srv_err.contains(SERVER_NAME), "{srv_err}");
        assert!(srv_err.contains(&server_log_path(&home)), "{srv_err}");

        fake.fail_worker_spawn.store(true, Ordering::SeqCst);
        let live = FakeOps::live();
        let c_wk_fail = WinCtx {
            home: home.clone(),
            user: "WIN\\dev".to_owned(),
            exe: exe.clone(),
            env_path: root.join("bin").to_string_lossy().into_owned(),
            run: &run_fn,
            spawn: &spawn_fn,
            ops: &live,
        };
        let wk_fail = install(&cfg, &cfg_path, &c_wk_fail).await;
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
        assert!(wk_err.contains(WORKER_NAME), "{wk_err}");
        assert!(wk_err.contains(&worker_log_path(&home)), "{wk_err}");

        let rst_fail = restart(&cfg, &cfg_path, &c_wk_fail).await;
        assert_eq!(rst_fail.exit_code, 1);
        let rst_err = rst_fail.err.join("\n");
        assert!(rst_err.contains("server is listening"), "{rst_err}");
        assert!(rst_err.contains(WORKER_NAME), "{rst_err}");
        assert!(rst_err.contains(&worker_log_path(&home)), "{rst_err}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
