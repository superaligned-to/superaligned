use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use bfm_engine::core::compat::{Env, env_value};
use bfm_engine::core::json::num;
use bfm_engine::server::boot::{BootOpts, boot};
use bfm_engine::service::config::Config;
use bfm_engine::store::schema::{DEFAULT_SCHEMA, schema_name_is_valid};
use serde_json::Value;
use tokio::process::{Child, Command};

use crate::pg_embedded::resolve;
use crate::result::CommandResult;
use crate::server_guard::hold_serve_lock;

/// The default PostgreSQL schema owned by the standalone `bfm-worker` binary.
pub const WORKER_SCHEMA: &str = "bfm_worker";

const WORKER_BIN_NAME: &str = if cfg!(windows) {
    "bfm-worker.exe"
} else {
    "bfm-worker"
};

#[derive(Clone, Debug, Default)]
pub struct ServeOpts {
    pub env: Option<Env>,
    pub serve_lock: Option<std::path::PathBuf>,
    pub embedded_home: Option<String>,
    pub config_path: Option<String>,
    pub no_worker: bool,
}

pub async fn run_serve(cfg: &Config, opts: &ServeOpts) -> CommandResult {
    bfm_engine::core::log::set_level(
        bfm_engine::core::log::Level::parse(cfg.log_level.as_str())
            .unwrap_or(bfm_engine::core::log::Level::Info),
    );
    let _lock = match opts.serve_lock.as_deref().map(hold_serve_lock) {
        Some(Ok(Some(f))) => Some(f),
        Some(Ok(None)) => {
            return CommandResult::fail(vec![
                "a home migration into ~/.bfm is running; serve again once it finishes".to_owned(),
            ]);
        }
        Some(Err(e)) => {
            bfm_engine::core::log::warn(
                "cli",
                "serve.lock is unavailable, so a home migration cannot see this server",
                &[("error", Value::String(e.to_string()))],
            );
            None
        }
        None => None,
    };
    let mut cfg = cfg.clone();
    let started = std::time::Instant::now();
    let pg = match opts.embedded_home.as_deref() {
        Some(home) => match resolve(&mut cfg, home).await {
            Ok(r) => r,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => None,
    };
    if pg.is_some() {
        bfm_engine::core::log::info(
            "cli",
            "startup phase",
            &[
                ("phase", Value::String("embedded cluster".to_owned())),
                (
                    "ms",
                    num((started.elapsed().as_secs_f64() * 1000.0).round()),
                ),
            ],
        );
    }
    let backups = opts
        .config_path
        .clone()
        .and_then(|p| crate::commands::backup::schedule::spawn(cfg.clone(), p));
    let res = serve_booted(&cfg, opts).await;
    if let Some(t) = backups {
        t.abort();
    }
    if let Some(r) = pg
        && let Err(e) = r.stop_if_started().await
    {
        bfm_engine::core::log::warn(
            "cli",
            "could not stop the embedded PostgreSQL",
            &[("error", Value::String(e))],
        );
    }
    res
}

async fn serve_booted(cfg: &Config, opts: &ServeOpts) -> CommandResult {
    let boot_opts = BootOpts {
        env: opts.env.clone(),
        no_worker: opts.no_worker,
        ..BootOpts::default()
    };
    match boot(cfg.clone(), boot_opts).await {
        Ok(booted) => {
            println!(
                "BFM listening on {}:{}",
                cfg.listen_address, cfg.listen_port
            );
            let mut worker_child = if opts.no_worker {
                None
            } else {
                spawn_worker_binary(cfg, booted.addr, opts.env.as_ref())
            };
            booted.wait_for_signal().await;
            if let Some(child) = worker_child.as_mut() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            CommandResult::ok(Vec::new())
        }
        Err(e) => CommandResult::fail(vec![e.0]),
    }
}

/// Locates `bfm-worker` via `BFM_WORKER_BIN`, beside `current_exe`, or on `PATH`.
#[must_use]
pub fn locate_worker_binary(env: Option<&Env>, current_exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(explicit) = env
        .and_then(|e| env_value(e, "BFM_WORKER_BIN"))
        .or_else(|| std::env::var("BFM_WORKER_BIN").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(WORKER_BIN_NAME))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    let path_var = env
        .and_then(|e| env_value(e, "PATH"))
        .or_else(|| std::env::var("PATH").ok())?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(WORKER_BIN_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[must_use]
fn worker_server_url(addr: SocketAddr) -> String {
    let ip = match addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    let sock = SocketAddr::new(ip, addr.port());
    format!("http://{sock}")
}

#[must_use]
fn worker_spawn_args(cfg: &Config, addr: SocketAddr, env: Option<&Env>) -> Option<Vec<String>> {
    let db_url = cfg.database_url.as_deref()?;
    let worker_schema = env
        .and_then(|e| env_value(e, "BFM_WORKER_SCHEMA"))
        .or_else(|| std::env::var("BFM_WORKER_SCHEMA").ok())
        .filter(|s| schema_name_is_valid(s))
        .unwrap_or_else(|| WORKER_SCHEMA.to_owned());
    let mut args = vec![
        "--server-url".to_owned(),
        worker_server_url(addr),
        "--database-url".to_owned(),
        db_url.to_owned(),
        "--engine-schema".to_owned(),
        DEFAULT_SCHEMA.to_owned(),
        "--worker-schema".to_owned(),
        worker_schema,
    ];
    let model = cfg
        .extraction_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.model_fast.trim());
    if !cfg.llm_base_url.trim().is_empty() && !model.is_empty() {
        args.push("--llm-base-url".to_owned());
        args.push(cfg.llm_base_url.clone());
        args.push("--llm-model".to_owned());
        args.push(model.to_owned());
    }
    let provider = cfg.llm_provider.as_str().trim();
    if !provider.is_empty() {
        args.push("--provider".to_owned());
        args.push(provider.to_owned());
    }
    if let Some(bin) = cfg
        .llm_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--harness-bin".to_owned());
        args.push(bin.to_owned());
    }
    Some(args)
}

fn spawn_worker_binary(cfg: &Config, addr: SocketAddr, env: Option<&Env>) -> Option<Child> {
    let exe = std::env::current_exe().ok();
    let Some(bin) = locate_worker_binary(env, exe.as_deref()) else {
        bfm_engine::core::log::info(
            "cli",
            "standalone bfm-worker binary not found beside bfm or on PATH",
            &[],
        );
        return None;
    };
    let args = worker_spawn_args(cfg, addr, env)?;
    let mut cmd = Command::new(&bin);
    cmd.args(&args).kill_on_drop(true);
    if let Some(tok) = env
        .and_then(|e| env_value(e, "BFM_WORKER_TOKEN"))
        .or_else(|| std::env::var("BFM_WORKER_TOKEN").ok())
        .filter(|s| !s.trim().is_empty())
    {
        cmd.env("BFM_WORKER_TOKEN", tok);
    }
    if let Some(key) = &cfg.llm_api_key {
        cmd.env("BFM_LLM_API_KEY", key);
    }
    match cmd.spawn() {
        Ok(child) => {
            bfm_engine::core::log::info(
                "cli",
                "spawned standalone bfm-worker",
                &[
                    ("binary", Value::String(bin.display().to_string())),
                    ("pid", child.id().map_or(Value::Null, |p| num(f64::from(p)))),
                ],
            );
            Some(child)
        }
        Err(e) => {
            bfm_engine::core::log::warn(
                "cli",
                "could not spawn standalone bfm-worker",
                &[
                    ("binary", Value::String(bin.display().to_string())),
                    ("error", Value::String(e.to_string())),
                ],
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_server_url_maps_unspecified_bind_to_loopback() {
        let v4: SocketAddr = "0.0.0.0:8787".parse().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(worker_server_url(v4), "http://127.0.0.1:8787");
        let v6: SocketAddr = "[::]:8787".parse().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(worker_server_url(v6), "http://[::1]:8787");
        let local: SocketAddr = "127.0.0.1:9123".parse().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(worker_server_url(local), "http://127.0.0.1:9123");
    }

    #[test]
    fn locate_worker_binary_checks_sibling_and_env() {
        let dir = std::env::temp_dir().join(format!("bfm-locate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let fake_bfm = dir.join("bfm");
        let fake_worker = dir.join(WORKER_BIN_NAME);
        std::fs::write(&fake_bfm, b"").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&fake_worker, b"").unwrap_or_else(|e| panic!("{e}"));

        let empty_env = Env::new();
        assert_eq!(
            locate_worker_binary(Some(&empty_env), Some(&fake_bfm)),
            Some(fake_worker.clone())
        );

        let mut env = Env::new();
        env.insert(
            "BFM_WORKER_BIN".to_owned(),
            fake_worker.display().to_string(),
        );
        assert_eq!(locate_worker_binary(Some(&env), None), Some(fake_worker));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_spawn_args_forwards_provider_and_harness_bin() {
        let cfg = bfm_engine::service::config::parse_config(
            &serde_json::json!({
                "database_url": "postgres://u:p@127.0.0.1:5432/bfm",
                "llm_provider": "claude-code",
                "llm_command": "/opt/bin/claude-custom"
            }),
            &Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("parse config: {}", e.text()));
        let addr: SocketAddr = "0.0.0.0:8787".parse().unwrap_or_else(|e| panic!("{e}"));
        let args = worker_spawn_args(&cfg, addr, Some(&Env::new()))
            .unwrap_or_else(|| panic!("expected worker spawn args"));

        let has_pair = |flag: &str, val: &str| {
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == val)
        };
        assert!(has_pair("--provider", "claude-code"), "args: {args:?}");
        assert!(
            has_pair("--harness-bin", "/opt/bin/claude-custom"),
            "args: {args:?}"
        );

        let openai_cfg = bfm_engine::service::config::parse_config(
            &serde_json::json!({
                "database_url": "postgres://u:p@127.0.0.1:5432/bfm"
            }),
            &Env::new(),
            "/nonexistent-home",
        )
        .unwrap_or_else(|e| panic!("parse openai config: {}", e.text()));
        let openai_args = worker_spawn_args(&openai_cfg, addr, Some(&Env::new()))
            .unwrap_or_else(|| panic!("expected openai worker spawn args"));
        assert!(
            openai_args
                .windows(2)
                .any(|pair| pair[0] == "--provider" && pair[1] == "openai"),
            "args: {openai_args:?}"
        );
        assert!(
            !openai_args.iter().any(|a| a == "--harness-bin"),
            "args: {openai_args:?}"
        );
    }
}
