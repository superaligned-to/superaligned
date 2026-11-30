use std::path::Path;
use std::process::Output;
use std::time::Duration;

use bfm_engine::core::compat::state_dir;
use bfm_engine::service::config::read_config_path;
use tokio::process::Command;

use crate::args::{has, index_of};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

const USAGE: &str = "usage: bfm init [--path <file>] [--force] [--database-url <url>]";

const CONTAINER: &str = "bfm-postgres";
const IMAGE: &str = "pgvector/pgvector:pg18@sha256:c29f30688a9ad961691bdf0ec1650717cc132a5814619d80f80463d6e4c42e47";
const VOLUME: &str = "bfm-pg";
const PORT: u16 = 54329;
const PASSWORD_FILE: &str = "postgres.password";

const DEFAULT_CONFIG: &str = r#"data_dir = "~/.bfm/data"
listen_address = "127.0.0.1"
listen_port = 8787
embedding_driver = "none"
"#;

const NO_URL: &str = "# database_url = \"postgres://user:password@host:5432/db\"\n";

fn value_of(argv: &[String], flag: &str) -> Result<Option<String>, ()> {
    let Some(i) = index_of(argv, flag) else {
        return Ok(None);
    };
    argv.get(i + 1).cloned().map(Some).ok_or(())
}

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

fn dsn(pw: &str) -> Result<String, String> {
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

async fn local_db(home: &str, out: &mut Vec<String>) -> Result<String, String> {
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
        return dsn(pw.trim());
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
    dsn(&pw)
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub async fn run_init(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(vec![USAGE.to_owned()]);
    }
    let force = has(argv, "--force");
    let (Ok(path), Ok(given)) = (value_of(argv, "--path"), value_of(argv, "--database-url")) else {
        return CommandResult::fail(vec![USAGE.to_owned()]);
    };
    let target = match path {
        Some(p) => p,
        None => match read_config_path(argv, &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
        },
    };

    let target_path = Path::new(&target);
    if target_path.exists() && !force {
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
    let url = match given {
        Some(u) => Ok(u),
        None => local_db(&sys.home, &mut out).await,
    };
    let body = match &url {
        Ok(u) => format!("{DEFAULT_CONFIG}database_url = {}\n", toml_str(u)),
        Err(_) => format!("{DEFAULT_CONFIG}{NO_URL}"),
    };
    if let Err(e) = write_private(&target, &body) {
        return CommandResult::fail(vec![format!("could not write {target}: {e}")]);
    }
    out.push(format!("wrote {target} (mode 600)"));
    match url {
        Ok(_) => out.push(
            "next: edit bfm.toml if needed, then run `bfm service install` or `bfm serve`"
                .to_owned(),
        ),
        Err(e) => {
            out.push(format!("no local database: {e}"));
            out.push(format!(
                "next: set database_url in {target} to a PostgreSQL URL whose server has pgvector"
            ));
        }
    }
    CommandResult::ok(out)
}
