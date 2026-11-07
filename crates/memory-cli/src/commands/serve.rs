use memory_core::js_json::JsonValue;
use memory_server::boot::{BootOpts, boot};
use memory_service::config::Config;
use memory_service::env_compat::Env;

use crate::pg_embedded::resolve;
use crate::result::CommandResult;
use crate::server_guard::hold_serve_lock;
use crate::sys::{iso_time, now_ms};

#[derive(Clone, Debug, Default)]
pub struct ServeOpts {
    pub container: bool,
    pub env: Option<Env>,
    pub serve_lock: Option<std::path::PathBuf>,
    pub embedded_home: Option<String>,
    pub config_path: Option<String>,
}

fn warn_line(msg: &str, fields: Vec<(&str, JsonValue)>) -> String {
    let mut m = vec![
        ("ts".to_owned(), JsonValue::String(iso_time(now_ms()))),
        ("level".to_owned(), JsonValue::String("warn".to_owned())),
        ("msg".to_owned(), JsonValue::String(msg.to_owned())),
    ];
    m.extend(fields.into_iter().map(|(k, v)| (k.to_owned(), v)));
    JsonValue::Object(m).to_json_string()
}

pub async fn run_serve(cfg: &Config, opts: &ServeOpts) -> CommandResult {
    let _lock = match opts.serve_lock.as_deref().map(hold_serve_lock) {
        Some(Ok(Some(f))) => Some(f),
        Some(Ok(None)) => {
            return CommandResult::fail(vec![
                "a home migration into ~/.memory is running; serve again once it finishes"
                    .to_owned(),
            ]);
        }
        Some(Err(e)) => {
            eprintln!(
                "{}",
                warn_line(
                    "serve.lock is unavailable, so a home migration cannot see this server",
                    vec![("error", JsonValue::String(e.to_string()))],
                )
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
        memory_server::log::info(
            "startup phase",
            &[
                ("phase", JsonValue::String("embedded cluster".to_owned())),
                (
                    "ms",
                    JsonValue::Number((started.elapsed().as_secs_f64() * 1000.0).round()),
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
        eprintln!(
            "{}",
            warn_line(
                "could not stop the embedded PostgreSQL",
                vec![("error", JsonValue::String(e))],
            )
        );
    }
    res
}

async fn serve_booted(cfg: &Config, opts: &ServeOpts) -> CommandResult {
    let boot_opts = BootOpts {
        container: opts.container,
        env: opts.env.clone(),
        ..BootOpts::default()
    };
    match boot(cfg.clone(), boot_opts).await {
        Ok(booted) => {
            println!(
                "memory listening on {}:{}",
                cfg.listen_address, cfg.listen_port
            );
            booted.wait_for_signal().await;
            CommandResult::ok(Vec::new())
        }
        Err(e) => CommandResult::fail(vec![e.0]),
    }
}
