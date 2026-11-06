use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_server::boot::{BootOpts, boot};
use memory_service::config::Config;
use memory_service::env_compat::{Env, process_env};

use super::ui_dir::{resolve_ui_dir, ui_app_dir};
use crate::harness::credential::iso_time;
use crate::harness::credential::now_ms;
use crate::harness::plan::path_join;
use crate::pg_embedded::resolve;
use crate::result::CommandResult;
use crate::server_guard::hold_serve_lock;

#[derive(Clone, Debug, Default)]
pub struct ServeOpts {
    pub container: bool,
    pub env: Option<Env>,
    pub ui_dir: Option<String>,
    pub serve_lock: Option<std::path::PathBuf>,
    pub embedded_home: Option<String>,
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

pub fn ui_dir_for_in(argv: &[String], env: &Env, fallback: &str) -> Result<String, String> {
    let dir = resolve_ui_dir(argv, "--ui-dir", fallback, env);
    if Path::new(&dir).join("index.html").exists() {
        return Ok(dir);
    }
    Err(warn_line(
        "no built UI to serve; pass --ui-dir or set MEMORY_UI_DIR",
        vec![("dir", JsonValue::String(dir))],
    ))
}

pub fn ui_dir_for(argv: &[String], env: &Env) -> Option<String> {
    match ui_dir_for_in(argv, env, &path_join(&[&ui_app_dir(), "dist"])) {
        Ok(d) => Some(d),
        Err(line) => {
            eprintln!("{line}");
            None
        }
    }
}

pub async fn run_serve(cfg: &Config, argv: &[String], opts: &ServeOpts) -> CommandResult {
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
    let pg = match opts.embedded_home.as_deref() {
        Some(home) => match resolve(&mut cfg, home).await {
            Ok(r) => r,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => None,
    };
    let res = serve_booted(&cfg, argv, opts).await;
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

async fn serve_booted(cfg: &Config, argv: &[String], opts: &ServeOpts) -> CommandResult {
    let env = opts.env.clone().unwrap_or_else(process_env);
    let ui_dir = ui_dir_for(argv, &env).map(std::path::PathBuf::from);
    let boot_opts = BootOpts {
        ui_dir,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use memory_service::env_compat::env_of;

    fn dir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("nm-serve-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    #[test]
    fn a_built_ui_directory_is_served() {
        let d = dir();
        let _ = std::fs::write(d.join("index.html"), "<html>");
        let got = ui_dir_for_in(
            &strs(&["--ui-dir", &d.to_string_lossy()]),
            &Env::new(),
            "/nonexistent",
        );
        assert_eq!(got, Ok(d.to_string_lossy().into_owned()));
        let env = env_of([("MEMORY_UI_DIR", &*d.to_string_lossy())]);
        assert_eq!(
            ui_dir_for_in(&[], &env, "/nonexistent"),
            Ok(d.to_string_lossy().into_owned())
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_build_warns_with_the_resolved_directory() {
        let line = match ui_dir_for_in(&[], &Env::new(), "/nonexistent/dist") {
            Err(l) => l,
            Ok(d) => panic!("{d}"),
        };
        let v = JsonValue::from_json_str(&line).unwrap_or(JsonValue::Null);
        assert_eq!(v.get("level").and_then(JsonValue::as_str), Some("warn"));
        assert_eq!(
            v.get("msg").and_then(JsonValue::as_str),
            Some("no built UI to serve; pass --ui-dir or set MEMORY_UI_DIR")
        );
        assert_eq!(
            v.get("dir").and_then(JsonValue::as_str),
            Some("/nonexistent/dist")
        );
    }
}
