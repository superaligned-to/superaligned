use std::path::Path;

use bfm_engine::service::config::Config;

use super::service::Exec;
use crate::daemon::{Health, Ops, await_answer, daemon_running, server_log_path};
use crate::result::CommandResult;

pub const UNIT: &str = "bfm.service";
pub const OLD_UNIT: &str = "memory.service";

const START_TIMEOUT_MS: f64 = 30_000.0;

pub struct Linux<'a, O: Ops> {
    pub home: String,
    pub user: String,
    pub exe: String,
    pub env_path: String,
    pub run: &'a (dyn Fn(&str, &[&str]) -> Exec + Sync),
    pub ops: &'a O,
}

pub fn unit_of(home: &str, unit: &str) -> String {
    Path::new(home)
        .join(".config/systemd/user")
        .join(unit)
        .to_string_lossy()
        .into_owned()
}

pub fn unit_path(home: &str) -> String {
    unit_of(home, UNIT)
}

pub fn old_unit_path(home: &str) -> String {
    unit_of(home, OLD_UNIT)
}

pub fn live_unit<O: Ops>(c: &Linux<'_, O>) -> &'static str {
    if !Path::new(&unit_path(&c.home)).exists() && Path::new(&old_unit_path(&c.home)).exists() {
        OLD_UNIT
    } else {
        UNIT
    }
}

// systemd expands `%` specifiers everywhere and C escapes inside quotes.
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
        "Description=BFM by superaligned".to_owned(),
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

fn res(code: u32, out: Vec<String>, err: Vec<String>) -> CommandResult {
    CommandResult {
        exit_code: code,
        out,
        err,
        linger: false,
    }
}

fn systemctl<O: Ops>(c: &Linux<'_, O>, args: &[&str]) -> Exec {
    let mut full = vec!["--user"];

    full.extend_from_slice(args);
    (c.run)("systemctl", &full)
}

fn failed(what: &str, e: &Exec) -> String {
    format!("systemctl --user {what} failed: {}", e.stderr.trim())
}

/// Whether the user's services start at boot without a login session.
pub fn lingering<O: Ops>(c: &Linux<'_, O>) -> bool {
    let shown = (c.run)(
        "loginctl",
        &["show-user", &c.user, "--property=Linger", "--value"],
    );

    shown.status == Some(0) && shown.stdout.trim() == "yes"
}

fn linger_note<O: Ops>(c: &Linux<'_, O>) -> Option<String> {
    (!lingering(c)).then(|| {
        format!(
            "BFM starts when you log in; run `bfm service install --boot` (loginctl enable-linger {}) to start it at boot",
            c.user
        )
    })
}

fn listening(cfg: &Config) -> String {
    format!(
        "BFM listening on {}:{}",
        cfg.listen_address, cfg.listen_port
    )
}

fn enable_linger<O: Ops>(c: &Linux<'_, O>) -> Result<(), String> {
    let done = (c.run)("loginctl", &["enable-linger", &c.user]);

    if done.status == Some(0) {
        return Ok(());
    }

    Err(format!(
        "loginctl enable-linger {} failed: {}",
        c.user,
        done.stderr.trim()
    ))
}

async fn install<O: Ops>(
    cfg: &Config,
    config_path: &str,
    boot: bool,
    c: &Linux<'_, O>,
) -> CommandResult {
    if daemon_running(&cfg.data_dir, c.ops) {
        let msg = "a `bfm serve` daemon is running on the same port. Run `bfm service stop` first.";

        return res(1, Vec::new(), vec![msg.to_owned()]);
    }

    let target = std::path::absolute(config_path)
        .unwrap_or_else(|_| config_path.into())
        .to_string_lossy()
        .into_owned();
    let log_path = server_log_path(&cfg.data_dir);
    let unit = unit_path(&c.home);

    for p in [&log_path, &unit] {
        if let Some(d) = Path::new(p).parent() {
            let _ = std::fs::create_dir_all(d);
        }
    }

    let body = render_unit(&c.exe, &target, &log_path, &c.env_path);

    if let Err(e) = crate::private_file::write_private(&unit, &body) {
        return res(1, Vec::new(), vec![e.to_string()]);
    }

    let wrote = vec![format!("wrote {unit}")];

    if Path::new(&old_unit_path(&c.home)).exists() {
        let _ = systemctl(c, &["disable", "--now", OLD_UNIT]);
        let _ = std::fs::remove_file(old_unit_path(&c.home));
    }

    for step in [
        &["daemon-reload"][..],
        &["enable", UNIT],
        &["restart", UNIT],
    ] {
        let done = systemctl(c, step);

        if done.status != Some(0) {
            return res(1, wrote, vec![failed(&step.join(" "), &done)]);
        }
    }

    let health = await_answer(cfg, c.ops, START_TIMEOUT_MS).await;

    let mut out = vec![
        format!("installed {UNIT}"),
        format!("unit: {unit}"),
        format!("log: {log_path}"),
    ];

    if boot {
        match enable_linger(c) {
            Ok(()) => out.push("BFM now starts at boot, before anyone logs in".to_owned()),
            Err(e) => return res(1, out, vec![e]),
        }
    } else {
        out.extend(linger_note(c));
    }

    if health == Health::Answering {
        out.push(listening(cfg));
        return res(0, out, Vec::new());
    }

    let msg = format!(
        "the unit is running but nothing answered on {}:{}; check the log",
        cfg.listen_address, cfg.listen_port
    );

    res(1, out, vec![msg])
}

fn uninstall<O: Ops>(c: &Linux<'_, O>) -> CommandResult {
    let disabled = systemctl(c, &["disable", "--now", live_unit(c)]);
    let unit = unit_path(&c.home);
    let _ = std::fs::remove_file(&unit);
    let _ = std::fs::remove_file(old_unit_path(&c.home));
    let _ = systemctl(c, &["daemon-reload"]);

    if disabled.status != Some(0) {
        return res(
            1,
            vec![format!("unit: {unit} (deleted)")],
            vec![failed("disable", &disabled)],
        );
    }

    res(
        0,
        vec![format!("removed {UNIT}"), format!("unit: {unit} (deleted)")],
        Vec::new(),
    )
}

async fn restart<O: Ops>(cfg: &Config, c: &Linux<'_, O>) -> CommandResult {
    let unit = live_unit(c);

    if !Path::new(&unit_of(&c.home, unit)).exists() {
        let msg = format!("{UNIT} is not installed. Run `bfm service install` first.");

        return res(1, Vec::new(), vec![msg]);
    }

    let done = systemctl(c, &["restart", unit]);

    if done.status != Some(0) {
        return res(1, Vec::new(), vec![failed("restart", &done)]);
    }

    if await_answer(cfg, c.ops, START_TIMEOUT_MS).await == Health::Answering {
        return res(
            0,
            vec![format!("restarted {unit}"), listening(cfg)],
            Vec::new(),
        );
    }

    let msg = format!(
        "nothing answered on {}:{}; check {}",
        cfg.listen_address,
        cfg.listen_port,
        server_log_path(&cfg.data_dir)
    );

    res(1, vec![format!("restarted {unit}")], vec![msg])
}

async fn status<O: Ops>(cfg: &Config, c: &Linux<'_, O>) -> CommandResult {
    let name = live_unit(c);
    let unit = unit_of(&c.home, name);

    if !Path::new(&unit).exists() {
        return res(
            1,
            vec![format!("{UNIT} is not installed"), format!("unit: {unit}")],
            Vec::new(),
        );
    }

    let active = systemctl(c, &["is-active", name]);
    let state = active.stdout.trim().to_owned();

    let pid = systemctl(c, &["show", name, "--property=MainPID", "--value"]);
    let pid = pid.stdout.trim().parse::<u64>().ok().filter(|p| *p > 0);
    let up = c
        .ops
        .probe(&cfg.listen_address, cfg.listen_port as u16)
        .await
        == Health::Answering;
    let headline = if up {
        format!("{name} is running and answering")
    } else {
        format!("{name} is not answering")
    };

    let mut out = vec![
        headline,
        format!("state: {state}"),
        format!("pid: {}", pid.map_or("none".to_owned(), |p| p.to_string())),
        format!("address: {}:{}", cfg.listen_address, cfg.listen_port),
        format!("log: {}", server_log_path(&cfg.data_dir)),
    ];

    out.extend(linger_note(c));
    res(u32::from(!up), out, Vec::new())
}

pub async fn run<O: Ops>(
    cfg: &Config,
    sub: Option<&str>,
    boot: bool,
    config_path: &str,
    c: &Linux<'_, O>,
) -> Option<CommandResult> {
    Some(match sub {
        Some("install") => install(cfg, config_path, boot, c).await,
        Some("uninstall") => uninstall(c),
        Some("restart") => restart(cfg, c).await,
        Some("status") => status(cfg, c).await,
        _ => return None,
    })
}

pub fn exec(program: &str, args: &[&str]) -> Exec {
    match std::process::Command::new(program).args(args).output() {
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
            unit_path("/home/x"),
            "/home/x/.config/systemd/user/bfm.service"
        );
    }

    struct Quiet;

    impl Ops for Quiet {
        fn identify(&self, _pid: u32) -> Option<String> {
            None
        }
        fn signal(&self, _pid: u32, _sig: &str) {}
        fn launch(&self, _args: &[String], _log: &str, _cwd: &str) -> Option<u32> {
            None
        }
        async fn probe(&self, _a: &str, _p: u16) -> Health {
            Health::Answering
        }
        async fn free(&self, _a: &str, _p: u16) -> bool {
            true
        }
        fn log_tail(&self, _l: &str) -> Vec<String> {
            Vec::new()
        }
        fn now(&self) -> f64 {
            0.0
        }
        async fn wait(&self, _ms: u64) {}
    }

    #[tokio::test]
    async fn install_boot_enables_linger_instead_of_printing_the_note() {
        let home = std::env::temp_dir().join(format!("bfm-unit-{}", uuid::Uuid::new_v4()));
        let home = home.to_string_lossy().into_owned();
        let raw = bfm_engine::core::toml_json::parse(&format!(
            "storage_driver = \"postgres\"\ndatabase_url = \"postgres://u@127.0.0.1:1/x\"\nembedding_api_key = \"sk\"\ndata_dir = \"{home}/data\"\n"
        ))
        .unwrap_or_else(|e| panic!("{e}"));
        let cfg = bfm_engine::service::config::parse_config(
            &raw,
            &bfm_engine::core::compat::Env::new(),
            &home,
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
            user: "rob".to_owned(),
            exe: "/opt/bfm".to_owned(),
            env_path: "/usr/bin".to_owned(),
            run: &fake,
            ops: &Quiet,
        };
        let r = super::run(&cfg, Some("install"), true, "/x.toml", &c).await;
        let r = r.unwrap_or_else(|| panic!("install is a known command"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let calls = seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert!(
            calls.iter().any(|l| l == "loginctl enable-linger rob"),
            "{calls:?}"
        );
        assert!(
            r.out.iter().any(|l| l.contains("starts at boot")),
            "{:?}",
            r.out
        );
        assert!(
            !r.out.iter().any(|l| l.contains("starts when you log in")),
            "{:?}",
            r.out
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
