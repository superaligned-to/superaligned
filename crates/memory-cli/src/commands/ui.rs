use std::future::Future;
use std::path::Path;

use memory_service::config::Config;
use memory_service::env_compat::process_env;
use tokio::signal::unix::{SignalKind, signal};

use super::ui_dir::{flag_value, resolve_ui_dir, ui_app_dir};
use crate::result::CommandResult;

pub async fn run_pnpm(args: Vec<String>, cwd: String, url: String) -> Result<i32, String> {
    let mut child = tokio::process::Command::new("pnpm")
        .args(&args)
        .current_dir(&cwd)
        .env("MEMORY_URL", &url)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut int = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
    let mut term = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let pid = child.id();
    loop {
        tokio::select! {
            status = child.wait() => {
                let s = status.map_err(|e| e.to_string())?;
                return Ok(s.code().unwrap_or(0));
            }
            _ = int.recv() => {}
            _ = term.recv() => {
                if let Some(p) = pid {
                    let _ = std::process::Command::new("kill").arg("-TERM").arg(p.to_string()).status();
                }
            }
        }
    }
}

pub async fn run_ui(cfg: &Config, argv: &[String]) -> CommandResult {
    run_ui_with(cfg, argv, run_pnpm).await
}

pub async fn run_ui_with<F, Fut>(cfg: &Config, argv: &[String], run: F) -> CommandResult
where
    F: FnOnce(Vec<String>, String, String) -> Fut,
    Fut: Future<Output = Result<i32, String>>,
{
    let dir = resolve_ui_dir(argv, "--dir", &ui_app_dir(), &process_env());
    if !Path::new(&dir).join("package.json").exists() {
        return CommandResult::fail(vec![
            format!("no UI found at {dir}"),
            "Pass --dir <path>, or set MEMORY_UI_DIR.".to_owned(),
        ]);
    }
    let url = flag_value(argv, "--url")
        .unwrap_or_else(|| format!("http://{}:{}", cfg.listen_address, cfg.listen_port));
    let port = flag_value(argv, "--port").unwrap_or_else(|| "5273".to_owned());
    let wants_dev = argv.iter().any(|a| a == "--dev");
    let built = Path::new(&dir).join("dist").join("index.html").exists();
    let mut args: Vec<String> = vec!["vite".to_owned()];
    if built && !wants_dev {
        args.push("preview".to_owned());
    }
    args.push("--port".to_owned());
    args.push(port);
    match run(args, dir, url).await {
        Ok(code) => CommandResult {
            exit_code: u32::try_from(code).unwrap_or(1),
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        },
        Err(e) => CommandResult::fail(vec![format!("could not start the UI: {e}")]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use memory_core::js_json::JsonValue;
    use memory_service::env_compat::Env;
    use std::sync::{Arc, Mutex};

    fn cfg() -> Config {
        let v = JsonValue::from_json_str(r#"{"dataDir":"/tmp/nm-ui-none","embeddingApiKey":"sk"}"#)
            .unwrap_or(JsonValue::Null);
        match memory_service::config::parse_config(&v, &Env::new(), "/h") {
            Ok(c) => c,
            Err(e) => panic!("{}", e.text()),
        }
    }

    fn app(built: bool) -> String {
        let d = std::env::temp_dir().join(format!("nm-ui-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(d.join("dist"));
        let _ = std::fs::write(d.join("package.json"), "{}");
        if built {
            let _ = std::fs::write(d.join("dist/index.html"), "x");
        }
        d.to_string_lossy().into_owned()
    }

    type Seen = Arc<Mutex<Vec<(Vec<String>, String, String)>>>;

    async fn go(argv: &[&str], result: Result<i32, String>) -> (CommandResult, Seen) {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let r = run_ui_with(&cfg(), &strs(argv), move |a, d, u| {
            if let Ok(mut g) = s.lock() {
                g.push((a, d, u));
            }
            std::future::ready(result)
        })
        .await;
        (r, seen)
    }

    #[tokio::test]
    async fn a_missing_ui_names_the_directory() {
        let (r, _) = go(&["--dir", "/nonexistent/ui"], Ok(0)).await;
        assert_eq!(r.exit_code, 1);
        assert_eq!(
            r.err,
            vec![
                "no UI found at /nonexistent/ui".to_owned(),
                "Pass --dir <path>, or set MEMORY_UI_DIR.".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn a_built_app_previews_and_dev_forces_the_dev_server() {
        let d = app(true);
        let (r, seen) = go(
            &["--dir", &d, "--port", "9000", "--url", "http://x:1"],
            Ok(3),
        )
        .await;
        assert_eq!(r.exit_code, 3);
        let got = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(got[0].0, strs(&["vite", "preview", "--port", "9000"]));
        assert_eq!(got[0].2, "http://x:1");
        let (_, seen) = go(&["--dir", &d, "--dev"], Ok(0)).await;
        let got = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(got[0].0, strs(&["vite", "--port", "5273"]));
        assert_eq!(got[0].2, "http://127.0.0.1:8787");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn an_unbuilt_app_runs_the_dev_server_and_a_spawn_failure_is_reported() {
        let d = app(false);
        let (r, seen) = go(&["--dir", &d], Err("spawn pnpm ENOENT".to_owned())).await;
        assert_eq!(r.exit_code, 1);
        assert_eq!(
            r.err,
            vec!["could not start the UI: spawn pnpm ENOENT".to_owned()]
        );
        let got = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(got[0].0, strs(&["vite", "--port", "5273"]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
