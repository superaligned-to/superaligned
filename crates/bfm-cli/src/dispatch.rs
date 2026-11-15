use std::path::Path;

use bfm_core::compat::{Env, env_value};
use bfm_core::js_json::JsonValue;
use bfm_service::config::{
    Config, ConfigError, StorageDriver, load_config_file, parse_config, read_config_path,
};

use crate::backend::{Backend, open_backend};
use crate::commands::{
    alias, container, doctor, embeddings, export, ingest, ingest_log, ingest_queue, init, install,
    login, memories, migrate_store, openapi, postgres, purge, replay, serve, service, sources,
    stats, upgrade,
};
use crate::harness::plan::is_harness_id;
use crate::pg_embedded;
use crate::result::CommandResult;
use crate::server_guard::{locked, serve_lock_path};
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    let mut v: Vec<String> = [
        "usage: bfm <command> [options]",
        "",
        "  init                      interactive setup, writes bfm.toml",
        "  serve                     start the local HTTP and MCP server in the foreground",
        "  container                 run the local service in a container",
        "  start|stop|restart        run that server as a background daemon",
        "  status                    is the background server up, and is it answering",
        "  service install|uninstall|restart|status",
        "                            run that server as a macOS launchd agent that survives reboots",
        "  doctor [--probe-hooks [--with-prompt]]",
        "                            check local service and model configuration; --probe-hooks sends a synthetic event through each installed aclp hook",
        "  memories [--namespace <ns>]",
        "                            list memories available to the local access context",
        "  install <harness>         install the aclp hook and register BFM with it",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.extend(
        [
            "  purge                     remove confirmed, long-invisible records from disk",
            "  stats rebuild [--namespace <name>]  rebuild the overview counts",
            "  login chatgpt [--status]  sign in with a ChatGPT subscription; logout chatgpt signs out",
            "  alias list|remove <name> [--namespace <ns>]",
            "                            list entity aliases, or remove one and restore the previous target",
            "  embeddings rebuild [--namespace <ns>]... [--batch <n>] [--dry-run] [--prune-old]",
            "                            embed every memory in the configured embedding model's space",
            "  sources backfill [--namespace <ns>]... [--batch <n>] [--dry-run]",
            "                            rebuild source turns from the ingest log and link memories to them",
            "  replay-transcripts [--apply]",
            "                            replay Claude Code and Codex transcripts into BFM; dry-run unless --apply",
            "  ingest [--file <path>] [--stream]",
            "                            send JSON or NDJSON items to the ingest queue of the running daemon",
            "  ingest-log              print ingest log entries, newest first, as JSONL",
            "  openapi [--write <path>]",
            "                            print the OpenAPI document generated from the route table",
            "  ingest-queue [list|stats|retry|purge]",
            "                            show the work queue that feeds extraction, retry the failed items or purge done ones",
            "  export                    stream memories and ledgers as JSONL",
            "  backup now|list|verify <id>|restore <id> [--into <config>] [--dry-run]",
            "                            snapshot the store, list or check snapshots, or restore one",
            "  upgrade [--dry-run] [--no-backup]",
            "                            move an earlier memory install to the bfm names: data dir, service, registrations, desktop folders and database",
            "  postgres install|status|upgrade",
            "                            manage the pinned embedded PostgreSQL",
            "  migrate-store --to <sqlite|postgres|postgres-embedded> | --from-tree <dir> [--resume] [--verify-only] [--dry-run] [--no-switch]",
            "                            move the store to another driver",
            "",
            "  --config <path>           config file (default ./bfm.toml, then ~/.bfm/bfm.toml)",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    v
}

const STORE_BOUND: [&str; 8] = [
    "purge",
    "ingest-log",
    "ingest-queue",
    "export",
    "stats",
    "alias",
    "embeddings",
    "sources",
];
const COMMANDS: [&str; 28] = [
    "openapi",
    "init",
    "container",
    "memories",
    "postgres",
    "install",
    "serve",
    "start",
    "stop",
    "restart",
    "status",
    "service",
    "purge",
    "ingest",
    "ingest-log",
    "ingest-queue",
    "export",
    "migrate-store",
    "backup",
    "doctor",
    "stats",
    "alias",
    "login",
    "logout",
    "embeddings",
    "sources",
    "replay-transcripts",
    "upgrade",
];

fn usage_only(command: &str, rest: &[String]) -> bool {
    !COMMANDS.contains(&command)
        || rest.iter().any(|a| a == "--help" || a == "-h")
        || (command == "install" && !rest.first().is_some_and(|h| is_harness_id(h)))
}

pub fn cli_config_for(
    config_path: &str,
    explicit: bool,
    env: &Env,
    home: &str,
) -> Result<Config, ConfigError> {
    match load_config_file(config_path, env, home, true) {
        Ok(cfg) => Ok(cfg),
        Err(err) => {
            let not_found = err.text().starts_with("config file not found");
            if !explicit
                && not_found
                && env_value(env, "BFM_STORAGE_DRIVER").as_deref() == Some("postgres")
            {
                let data_dir = env_value(env, "BFM_DATA_DIR")
                    .map(|d| d.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| "/data".to_owned());
                let raw: JsonValue = bfm_service::config::env_config(env, &data_dir, "sqlite");
                return parse_config(&raw, env, home);
            }
            Err(err)
        }
    }
}

fn resolved(cwd: &str, target: &str) -> std::path::PathBuf {
    let p = Path::new(target);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

fn has_tree(dir: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| e.path().join("memories").is_dir()))
}

pub fn legacy_tree_notice(config_path: &Path, env: &Env, home: &str) -> Option<String> {
    if env.get("BFM_STORAGE_DRIVER").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let path = std::fs::canonicalize(config_path).ok()?;
    let v = bfm_core::toml_json::parse(&std::fs::read_to_string(&path).ok()?).ok()?;
    if !matches!(v, JsonValue::Object(_)) || v.get("storage_driver").is_some() {
        return None;
    }
    let cfg = parse_config(&v, env, home).ok()?;
    if !has_tree(&cfg.data_dir) {
        return None;
    }
    Some(format!(
        "bfm: {} holds a filesystem store, which is no longer supported: set storage_driver in {} to sqlite or postgres-embedded, then run bfm migrate-store --from-tree {}",
        cfg.data_dir,
        path.display(),
        cfg.data_dir
    ))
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
    let usage = usage_only(command, &argv[1..]);
    if command == "init" {
        return init::run_init(&argv[1..], sys).await;
    }
    let rest: Vec<String> = argv[1..].to_vec();
    if command == "upgrade" {
        return upgrade::run_upgrade(&rest, sys).await;
    }
    if command == "openapi" {
        return openapi::run_openapi(&rest);
    }
    if command == "container" {
        return container::run_container(sys).await;
    }
    if command == "memories" {
        return memories::run_memories(&rest, sys).await;
    }
    if command == "replay-transcripts" {
        return replay::run_replay(&rest, sys).await;
    }
    let explicit = argv.iter().any(|a| a == "--config");
    let config_path = match read_config_path(argv, &sys.cwd, &sys.home) {
        Ok(p) => p,
        Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
    };
    if !explicit && !resolved(&sys.cwd, &config_path).exists() {
        if command == "install" {
            return install::run_install(None, &rest, sys).await;
        }
        if command == "doctor" {
            return doctor::run_harness_doctor(sys).await;
        }
        if command == "postgres" {
            return match bfm_service::config::parse_config(
                &bfm_core::js_json::JsonValue::Object(Vec::new()),
                &sys.env,
                &sys.home,
            ) {
                Ok(c) => postgres::run_postgres(&rest, &c.data_dir, sys).await,
                Err(e) => CommandResult::fail(vec![e.text().to_owned()]),
            };
        }
    }
    if !usage
        && let Some(line) =
            legacy_tree_notice(&resolved(&sys.cwd, &config_path), &sys.env, &sys.home)
    {
        eprintln!("{line}");
    }
    let mut cfg = match cli_config_for(&config_path, explicit, &sys.env, &sys.home) {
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
    let pg = if bound && cfg.storage_driver == StorageDriver::PostgresEmbedded {
        match pg_embedded::resolve(&mut cfg, &sys.home).await {
            Ok(r) => r,
            Err(err) => return CommandResult::fail(vec![err]),
        }
    } else {
        None
    };
    let db = matches!(
        cfg.storage_driver,
        StorageDriver::Postgres | StorageDriver::Sqlite
    );
    let backend: Option<Backend> = if db && bound {
        match open_backend(&cfg).await {
            Ok(b) => Some(b),
            Err(err) => {
                stop_unless_served(pg.as_ref(), &sys.home).await;
                return CommandResult::fail(vec![err]);
            }
        }
    } else {
        None
    };
    let res = run_bound(command, &rest, &cfg, &config_path, backend.as_ref(), sys).await;
    if let Some(b) = backend {
        b.close().await;
    }
    stop_unless_served(pg.as_ref(), &sys.home).await;
    res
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

async fn run_bound(
    command: &str,
    rest: &[String],
    cfg: &Config,
    config_path: &str,
    backend: Option<&Backend>,
    sys: &Sys,
) -> CommandResult {
    match command {
        "install" => install::run_install(Some(cfg), rest, sys).await,
        "serve" => {
            let opts = serve::ServeOpts {
                serve_lock: Some(serve_lock_path(&sys.home)),
                embedded_home: Some(sys.home.clone()),
                config_path: Some(config_path.to_owned()),
                ..serve::ServeOpts::default()
            };
            serve::run_serve(cfg, &opts).await
        }
        "start" | "stop" | "restart" | "status" => {
            crate::daemon::run_daemon_command(cfg, command, config_path).await
        }
        "service" => service::run_service(cfg, rest, config_path, sys).await,
        "purge" => purge::run_purge(cfg, rest, backend).await,
        "ingest" => ingest::run_ingest(cfg, rest).await,
        "ingest-log" => ingest_log::run_ingest_log(cfg, rest).await,
        "ingest-queue" => ingest_queue::run_ingest_queue(cfg, rest).await,
        "export" => export::run_export(cfg, rest, backend).await,
        "migrate-store" => migrate_store::run_migrate_store(cfg, rest, config_path, sys).await,
        "backup" => crate::commands::backup::run_backup(cfg, rest, sys).await,
        "stats" => stats::run(cfg, rest, backend).await,
        "alias" => alias::run_alias(cfg, rest).await,
        "login" => login::run_login(cfg, rest).await,
        "logout" => login::run_logout(cfg, rest),
        "embeddings" => embeddings::run(cfg, rest, backend, &sys.home).await,
        "sources" => sources::run(cfg, rest, backend).await,
        "doctor" => doctor::run_doctor_cli(cfg, rest, config_path, sys).await,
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
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    use super::*;

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Home {
        fn p(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }

        fn put(&self, rel: &str, body: &str, mode: u32) {
            let p = self.p(rel);
            if let Some(d) = p.parent() {
                assert!(std::fs::create_dir_all(d).is_ok());
            }
            assert!(std::fs::write(&p, body).is_ok());
            assert!(std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).is_ok());
        }

        fn s(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    #[test]
    fn a_leftover_filesystem_store_is_named_and_others_are_left_alone() {
        let h = Home(std::env::temp_dir().join(format!("nm-home-{}", uuid::Uuid::new_v4())));
        assert!(std::fs::create_dir_all(&h.0).is_ok());
        let env = Env::new();
        let write = |data: &str, extra: &str| {
            h.put(
                "cfg/memory.toml",
                &format!(
                    r#"data_dir = "{data}"
embedding_api_key = "sk-test"
{extra}"#
                ),
                0o600,
            );
            h.p("cfg/memory.toml")
        };
        let data = h.p("data").to_string_lossy().into_owned();
        let cfg = write(&data, "");
        assert_eq!(legacy_tree_notice(&cfg, &env, &h.s()), None);
        h.put("data/logs/server.log", "", 0o600);
        h.put("data/postgres/PG_VERSION", "18", 0o600);
        assert_eq!(legacy_tree_notice(&cfg, &env, &h.s()), None);
        h.put("data/team/memories/a.md", "x", 0o600);
        let mut drv = Env::new();
        drv.insert("BFM_STORAGE_DRIVER".to_owned(), "sqlite".to_owned());
        assert_eq!(legacy_tree_notice(&cfg, &drv, &h.s()), None);
        let note = legacy_tree_notice(&cfg, &env, &h.s()).unwrap_or_default();
        assert!(note.contains("migrate-store --from-tree"), "{note}");
        let cfg = write(
            &data,
            r#"storage_driver = "postgres"
database_url = "postgres://x@y/z""#,
        );
        assert_eq!(legacy_tree_notice(&cfg, &env, &h.s()), None);
    }
}
