use std::path::Path;
use std::process::Output;
use std::time::Duration;

use bfm_engine::core::compat::state_dir;
use bfm_engine::service::config::read_config_path;
use tokio::process::Command;

use crate::args::{has, last_of, parse_long, strs};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn init_usage() -> Vec<String> {
    strs(&[
        "usage: superaligned init [options]",
        "",
        "  --yes                 use defaults without prompting",
        "  --force               overwrite an existing config file",
        "  --docker              provision PostgreSQL in a Docker container",
        "  --database-url <url>  connect to an existing PostgreSQL database",
        "  --config <path>       config file path to write",
    ])
}

const CONTAINER: &str = "bfm-postgres";
const IMAGE: &str =
    "postgres:18-alpine@sha256:1018733457011bf88d81db98cf43aac6d5150afc18787dbe204771fedf80ff95";
const VOLUME: &str = "bfm-pg";
const PORT: u16 = 54329;
const PASSWORD_FILE: &str = "postgres.password";

const DEFAULT_CONFIG: &str = r#"listen_address = "127.0.0.1"
listen_port = 8787
"#;

pub(crate) const DEFAULT_LISTEN_PORT: u16 = 8787;

const NO_URL: &str = "# database_url = \"postgres://user:password@host:5432/db\"\n";

async fn docker(args: &[&str], env: Option<(&str, &str)>) -> std::io::Result<Output> {
    let mut cmd = Command::new("docker");
    cmd.args(args).stdin(std::process::Stdio::null());
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    cmd.output().await
}

fn stderr_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).trim().to_owned()
}

fn docker_dsn(pw: &str) -> Result<String, String> {
    let mut u =
        url::Url::parse(&format!("postgres://127.0.0.1:{PORT}/bfm")).map_err(|e| e.to_string())?;
    let _ = u.set_username("bfm");
    let _ = u.set_password(Some(pw));
    Ok(u.to_string())
}

async fn ready() -> bool {
    for _ in 0..60 {
        let up = docker(
            &[
                "exec",
                CONTAINER,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "bfm",
                "-d",
                "bfm",
            ],
            None,
        )
        .await
        .is_ok_and(|o| o.status.success());
        if up {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

pub(crate) async fn docker_local_db(home: &str, out: &mut Vec<String>) -> Result<String, String> {
    let pw_path = Path::new(&state_dir(home)).join(PASSWORD_FILE);
    let inspect = docker(&["inspect", "--type", "container", CONTAINER], None)
        .await
        .map_err(|e| format!("docker is not available ({e})"))?;
    if inspect.status.success() {
        let pw = std::fs::read_to_string(&pw_path).map_err(|e| {
            format!(
                "container {CONTAINER} exists but {} is unreadable ({e})",
                pw_path.display()
            )
        })?;
        let start = docker(&["start", CONTAINER], None)
            .await
            .map_err(|e| e.to_string())?;
        if !start.status.success() {
            return Err(format!("docker start {CONTAINER}: {}", stderr_of(&start)));
        }
        out.push(format!("reusing container {CONTAINER}"));
        return docker_dsn(pw.trim());
    }
    if !stderr_of(&inspect).contains("No such") {
        return Err(format!("docker: {}", stderr_of(&inspect)));
    }
    let pw = uuid::Uuid::new_v4().simple().to_string();
    let p = pw_path.to_string_lossy();
    if let Some(dir) = pw_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    write_private(&p, &format!("{pw}\n")).map_err(|e| format!("{p}: {e}"))?;
    let port = format!("127.0.0.1:{PORT}:5432");
    let vol = format!("{VOLUME}:/var/lib/postgresql");
    let run = docker(
        &[
            "run",
            "-d",
            "--name",
            CONTAINER,
            "--restart",
            "unless-stopped",
            "-p",
            &port,
            "-v",
            &vol,
            "-e",
            "POSTGRES_USER=bfm",
            "-e",
            "POSTGRES_DB=bfm",
            "-e",
            "POSTGRES_PASSWORD",
            IMAGE,
        ],
        Some(("POSTGRES_PASSWORD", &pw)),
    )
    .await
    .map_err(|e| e.to_string())?;
    if !run.status.success() {
        return Err(format!("docker run: {}", stderr_of(&run)));
    }
    out.push(format!(
        "started container {CONTAINER} ({IMAGE}) on 127.0.0.1:{PORT}, volume {VOLUME}; password in {p}"
    ));
    if !ready().await {
        out.push(format!(
            "{CONTAINER} is still starting; check `docker logs {CONTAINER}`"
        ));
    }
    docker_dsn(&pw)
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub(crate) fn render_config(url: &str) -> String {
    format!("{DEFAULT_CONFIG}database_url = {}\n", toml_str(url))
}

#[must_use]
pub fn render_worker_config(listen_port: u16) -> String {
    format!(
        "server_url = \"http://127.0.0.1:{listen_port}\"\naclp_port = 8788\ndefault_graph = \"default\"\n"
    )
}

#[must_use]
pub fn listen_port_from_config(path: &Path) -> u16 {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DEFAULT_LISTEN_PORT;
    };
    let Ok(doc) = bfm_engine::core::toml_json::parse(&raw) else {
        return DEFAULT_LISTEN_PORT;
    };
    doc.get("listen_port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

pub fn ensure_worker_config(
    home: &str,
    listen_port: u16,
    force: bool,
) -> Result<Option<String>, String> {
    let path = crate::harness::aclp::worker_config_path(home);
    if path.exists() && !force {
        return Ok(None);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let path_str = path.to_string_lossy().into_owned();
    let body = render_worker_config(listen_port);
    write_private(&path_str, &body).map_err(|e| format!("could not write {path_str}: {e}"))?;
    Ok(Some(path_str))
}

pub(crate) async fn plain_pg_local_db(home: &str, out: &mut Vec<String>) -> Result<String, String> {
    let layout = crate::pg::Layout::local(home);
    let msgs = crate::pg::run_install(&layout).await?;
    out.extend(msgs);
    let run = crate::pg::ensure_running(&layout).await?;
    let dsn = run.dsn.clone();
    run.stop_if_started().await?;
    Ok(dsn)
}

pub async fn run_init(argv: &[String], config_path: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(init_usage());
    }
    let normalized: Vec<String> = argv
        .iter()
        .map(|a| {
            if a == "-y" {
                "--yes".to_owned()
            } else {
                a.clone()
            }
        })
        .collect();
    let parsed = match parse_long(
        &normalized,
        &["--database-url"],
        &["--force", "--docker", "--yes"],
    ) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(init_usage());
            return CommandResult::fail(err);
        }
    };
    let yes = parsed.iter().any(|(k, _)| k == "--yes");
    let force = parsed.iter().any(|(k, _)| k == "--force");
    let use_docker = parsed.iter().any(|(k, _)| k == "--docker");
    let given = last_of(&parsed, "--database-url").map(str::to_owned);
    if use_docker && given.is_some() {
        let mut err = vec!["--docker and --database-url cannot be used together".to_owned()];
        err.extend(init_usage());
        return CommandResult::fail(err);
    }
    let target = match config_path {
        Some(p) => p.to_owned(),
        None => match read_config_path(&[], &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
        },
    };
    if normalized.is_empty() && crate::commands::init_wizard::is_interactive(&sys.env) {
        return crate::commands::init_wizard::run_interactive(&target, sys).await;
    }

    let target_path = Path::new(&target);
    if target_path.exists() && !force {
        if yes {
            let mut out = vec![format!("keeping existing {target}")];
            let port = listen_port_from_config(target_path);
            match ensure_worker_config(&sys.home, port, false) {
                Ok(Some(wp)) => out.push(format!("wrote {wp} (mode 600)")),
                Ok(None) => {}
                Err(e) => return CommandResult::fail(vec![e]),
            }
            return CommandResult::ok(out);
        }
        return CommandResult::fail(vec![format!(
            "{target} already exists; pass --force to overwrite"
        )]);
    }
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return CommandResult::fail(vec![format!("could not create {}: {e}", parent.display())]);
    }

    let mut out = Vec::new();
    let url = if let Some(u) = given {
        Ok(u)
    } else if use_docker {
        docker_local_db(&sys.home, &mut out).await
    } else {
        match plain_pg_local_db(&sys.home, &mut out).await {
            Ok(u) => Ok(u),
            Err(e) => {
                return CommandResult::fail(vec![
                    e,
                    "hint: pass --docker to use a container or --database-url <url> for an existing PostgreSQL server".to_owned(),
                ]);
            }
        }
    };
    let body = match &url {
        Ok(u) => format!("{DEFAULT_CONFIG}database_url = {}\n", toml_str(u)),
        Err(_) => format!("{DEFAULT_CONFIG}{NO_URL}"),
    };
    if let Err(e) = write_private(&target, &body) {
        return CommandResult::fail(vec![format!("could not write {target}: {e}")]);
    }
    out.push(format!("wrote {target} (mode 600)"));
    match ensure_worker_config(&sys.home, DEFAULT_LISTEN_PORT, force) {
        Ok(Some(wp)) => out.push(format!("wrote {wp} (mode 600)")),
        Ok(None) => {}
        Err(e) => return CommandResult::fail(vec![e]),
    }
    match url {
        Ok(_) => out.push(
            "next: edit bfm.toml if needed, then run `superaligned service install` or `superaligned serve`"
                .to_owned(),
        ),
        Err(e) => {
            out.push(format!("no local database: {e}"));
            out.push(format!(
                "next: set database_url in {target} to a PostgreSQL URL"
            ));
        }
    }
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn init_refuses_mutually_exclusive_docker_and_database_url() {
        let sys = Sys {
            home: "/tmp".to_owned(),
            cwd: "/tmp".to_owned(),
            env: bfm_engine::core::compat::Env::new(),
        };
        let argv = vec![
            "--docker".to_owned(),
            "--database-url".to_owned(),
            "postgres://u@127.0.0.1:5432/bfm".to_owned(),
        ];
        let res = run_init(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 1);
        assert!(
            res.err
                .iter()
                .any(|l| l.contains("--docker and --database-url cannot be used together")),
            "{:?}",
            res.err
        );
    }

    #[tokio::test]
    async fn init_yes_keeps_existing_config_and_refuses_removed_path_flag() {
        let dir = std::env::temp_dir().join(format!(
            "sa-init-idempotent-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cfg_path = dir.join("bfm.toml");
        let original = "listen_port = 8787\ndatabase_url = \"postgres://u@127.0.0.1:5432/bfm\"\n";
        std::fs::write(&cfg_path, original).unwrap_or_else(|e| panic!("{e}"));
        let target = cfg_path.to_string_lossy().into_owned();
        let sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env: bfm_engine::core::compat::Env::new(),
        };

        let kept = run_init(&["--yes".to_owned()], Some(&target), &sys).await;
        assert_eq!(kept.exit_code, 0, "{:?}", kept.err);
        assert_eq!(kept.out[0], format!("keeping existing {target}"));
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap_or_default(),
            original
        );
        let worker_cfg = crate::harness::aclp::worker_config_path(&sys.home);
        assert!(worker_cfg.exists(), "init --yes should create worker.toml");
        let worker_raw = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert_eq!(
            worker_raw,
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 8788\ndefault_graph = \"default\"\n"
        );

        let custom_worker =
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 9999\ndefault_graph = \"ops\"\n";
        std::fs::write(&worker_cfg, custom_worker).unwrap_or_else(|e| panic!("{e}"));
        let kept_again = run_init(&["--yes".to_owned()], Some(&target), &sys).await;
        assert_eq!(kept_again.exit_code, 0, "{:?}", kept_again.err);
        assert_eq!(kept_again.out, vec![format!("keeping existing {target}")]);
        assert_eq!(
            std::fs::read_to_string(&worker_cfg).unwrap_or_default(),
            custom_worker
        );

        let forced = run_init(
            &[
                "--force".to_owned(),
                "--database-url".to_owned(),
                "postgres://u@127.0.0.1:5432/bfm".to_owned(),
            ],
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(forced.exit_code, 0, "{:?}", forced.err);
        assert_eq!(
            std::fs::read_to_string(&worker_cfg).unwrap_or_default(),
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 8788\ndefault_graph = \"default\"\n"
        );

        let refused = run_init(&[], Some(&target), &sys).await;
        assert_eq!(refused.exit_code, 1);
        assert!(
            refused
                .err
                .iter()
                .any(|l| l.contains("already exists; pass --force to overwrite")),
            "{:?}",
            refused.err
        );

        let removed = run_init(&["--path".to_owned(), target], None, &sys).await;
        assert_eq!(removed.exit_code, 1);
        assert!(
            removed
                .err
                .iter()
                .any(|l| l.contains("unknown flag: --path")),
            "{:?}",
            removed.err
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
