use std::path::Path;

use bfm_service::config::{Config, StorageDriver, load_config_file, read_config_path};

use crate::backend::{Backend, open_backend};
use crate::commands::{
    alias, doctor, embeddings, export, ingest, ingest_log, ingest_queue, init, install, memories,
    openapi, postgres, purge, serve, service, sources,
};
use crate::pg_embedded;
use crate::result::CommandResult;
use crate::server_guard::{locked, serve_lock_path};
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    [
        "usage: bfm <command> [options]",
        "",
        "  init                 interactive setup, writes bfm.toml",
        "  serve [--no-worker]  run HTTP/MCP server in foreground",
        "  start|stop|restart   manage background daemon",
        "  status               check background server health",
        "  service <action>     manage launchd agent (install|uninstall|restart|status)",
        "  doctor               check config, models (--verify), hooks (--probe-hooks)",
        "  install <harness>    register BFM and aclp hook with a harness",
        "  memories             list memories visible to local access",
        "  alias <action>       list or remove entity aliases",
        "  ingest               enqueue JSON/NDJSON items (--file, --stream)",
        "  ingest-log           print ingest log as JSONL",
        "  ingest-queue         inspect, retry, or purge extraction queue",
        "  embeddings rebuild   re-embed records in current model space",
        "  sources backfill     rebuild source turns from ingest log",
        "  export               stream memories and ledgers as JSONL",
        "  purge                remove expired invisible records",
        "  backup <action>      snapshot, list, verify, or restore store",
        "  postgres <action>    manage embedded Postgres (install|status|upgrade)",
        "  openapi              print or write OpenAPI spec (--write <path>)",
        "",
        "  --config <path>      config file (default ./bfm.toml, ~/.bfm/bfm.toml)",
        "  --version            print bfm version",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

const STORE_BOUND: [&str; 6] = [
    "purge",
    "ingest-log",
    "ingest-queue",
    "export",
    "embeddings",
    "sources",
];
fn resolved(cwd: &str, target: &str) -> std::path::PathBuf {
    let p = Path::new(target);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

pub async fn main_fn(argv: &[String], sys: &Sys) -> CommandResult {
    let Some(command) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if command == "--help" || command == "-h" {
        return CommandResult::ok(usage());
    }
    if command == "--version" {
        return CommandResult::ok(vec![format!("bfm {}", env!("CARGO_PKG_VERSION"))]);
    }
    if command == "init" {
        return init::run_init(&argv[1..], sys).await;
    }
    let rest: Vec<String> = argv[1..].to_vec();
    if command == "openapi" {
        return openapi::run_openapi(&rest);
    }
    if command == "memories" {
        return memories::run_memories(&rest, sys).await;
    }
    let owned;
    let sys = if matches!(command, "service" | "status" | "stop" | "restart") {
        match service::sudo_sys(sys) {
            Ok(Some(s)) => {
                owned = s;
                &owned
            }
            Ok(None) => sys,
            Err(e) => return CommandResult::fail(vec![e]),
        }
    } else {
        sys
    };
    let explicit = argv.iter().any(|a| a == "--config");
    let config_path = match read_config_path(argv, &sys.cwd, &sys.home) {
        Ok(p) => p,
        Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
    };
    if !explicit && !resolved(&sys.cwd, &config_path).exists() {
        if command == "install" {
            return install::run_install(None, &rest, sys);
        }
        if command == "doctor" {
            return doctor::run_harness_doctor(sys).await;
        }
        if command == "postgres" {
            return match bfm_service::config::parse_config(
                &serde_json::Value::Object(Vec::new().into_iter().collect()),
                &sys.env,
                &sys.home,
            ) {
                Ok(c) => postgres::run_postgres(&rest, &c.data_dir, sys).await,
                Err(e) => CommandResult::fail(vec![e.text().to_owned()]),
            };
        }
        if command == "alias" {
            return match bfm_service::config::parse_config(
                &serde_json::Value::Object(Vec::new().into_iter().collect()),
                &sys.env,
                &sys.home,
            ) {
                Ok(c) => alias::run_alias(&c, &rest).await,
                Err(e) => CommandResult::fail(vec![e.text().to_owned()]),
            };
        }
    }
    let mut cfg = match load_config_file(&config_path, &sys.env, &sys.home, true) {
        Ok(c) => c,
        Err(err) => {
            let mut e = vec![err.text().to_owned()];
            if !explicit {
                e.push("Run `bfm init`, or pass --config <path>.".to_owned());
            }
            return CommandResult::fail(e);
        }
    };
    if command == "postgres" {
        return postgres::run_postgres(&rest, &cfg.data_dir, sys).await;
    }
    let bound = STORE_BOUND.contains(&command);
    let (backend, pg) = match open_store(&mut cfg, &sys.home, bound).await {
        Ok(s) => s,
        Err(err) => return CommandResult::fail(vec![err]),
    };
    let res = run_bound(command, &rest, &cfg, &config_path, backend.as_ref(), sys).await;
    close_store(backend, pg.as_ref(), &sys.home).await;
    res
}

pub async fn open_store(
    cfg: &mut Config,
    home: &str,
    bound: bool,
) -> Result<(Option<Backend>, Option<pg_embedded::Running>), String> {
    let pg = if bound && cfg.storage_driver == StorageDriver::PostgresEmbedded {
        pg_embedded::resolve(cfg, home).await?
    } else {
        None
    };
    if !(cfg.storage_driver == StorageDriver::Postgres && bound) {
        return Ok((None, pg));
    }
    match open_backend(cfg).await {
        Ok(b) => Ok((Some(b), pg)),
        Err(err) => {
            stop_unless_served(pg.as_ref(), home).await;
            Err(err)
        }
    }
}

pub async fn close_store(backend: Option<Backend>, pg: Option<&pg_embedded::Running>, home: &str) {
    if let Some(b) = backend {
        b.close().await;
    }
    stop_unless_served(pg, home).await;
}

async fn stop_unless_served(pg: Option<&pg_embedded::Running>, home: &str) {
    let Some(r) = pg else {
        return;
    };
    if locked(&serve_lock_path(home)) {
        return;
    }
    if let Err(e) = r.stop_if_started().await {
        eprintln!("bfm: could not stop the embedded PostgreSQL: {e}");
    }
}

fn serve_opts(rest: &[String], config_path: &str, sys: &Sys) -> serve::ServeOpts {
    serve::ServeOpts {
        serve_lock: Some(serve_lock_path(&sys.home)),
        embedded_home: Some(sys.home.clone()),
        config_path: Some(config_path.to_owned()),
        no_worker: crate::args::has(rest, "--no-worker"),
        ..serve::ServeOpts::default()
    }
}

async fn run_bound(
    command: &str,
    rest: &[String],
    cfg: &Config,
    config_path: &str,
    backend: Option<&Backend>,
    sys: &Sys,
) -> CommandResult {
    match command {
        "install" => install::run_install(Some(cfg), rest, sys),
        "serve" => serve::run_serve(cfg, &serve_opts(rest, config_path, sys)).await,
        "start" | "stop" | "restart" | "status" => {
            crate::daemon::run_daemon_command(cfg, command, config_path, sys).await
        }
        "service" => service::run_service(cfg, rest, config_path, sys).await,
        "purge" => purge::run_purge(cfg, rest, backend).await,
        "ingest" => ingest::run_ingest(cfg, rest).await,
        "ingest-log" => ingest_log::run_ingest_log(cfg, rest).await,
        "ingest-queue" => ingest_queue::run_ingest_queue(cfg, rest).await,
        "export" => export::run_export(cfg, rest, backend).await,
        "backup" => crate::commands::backup::run_backup(cfg, rest, sys).await,
        "alias" => alias::run_alias(cfg, rest).await,
        "embeddings" => embeddings::run(cfg, rest, backend, &sys.home).await,
        "sources" => sources::run(cfg, rest, backend).await,
        "doctor" => doctor::run_doctor_cli(cfg, rest, sys).await,
        _ => {
            let mut e = vec![format!("unknown command: {command}")];
            e.extend(usage());
            CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: e,
                linger: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn version_flag_prints_the_crate_version() {
        let res = main_fn(&["--version".to_owned()], &Sys::process()).await;
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, vec![format!("bfm {}", env!("CARGO_PKG_VERSION"))]);
    }

    #[test]
    fn serve_parses_no_worker() {
        let sys = Sys::process();
        let on = serve_opts(&["--no-worker".to_owned()], "bfm.toml", &sys);
        assert!(on.no_worker);
        assert!(!serve_opts(&[], "bfm.toml", &sys).no_worker);
        assert!(usage().iter().any(|l| l.contains("--no-worker")));
    }

    #[test]
    fn container_is_not_a_command() {
        assert!(!usage().iter().any(|l| l.contains("container")));
    }

    use super::*;
}
