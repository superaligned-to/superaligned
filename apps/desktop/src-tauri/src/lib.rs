mod config;
mod daemon;
mod health;
mod recall;
mod uiserver;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use url::Url;

use config::Config;
use health::{State as Health, Status};

const DOCS_URL: &str = "https://github.com/superaligned-to/bfm";

const GPU_SCRIPT: &str = r#"(() => {
  if (!location.protocol.startsWith("http")) return;
  const check = () => {
    if ("gpu" in navigator || document.getElementById("bfm-desktop-gpu")) return;
    const bar = document.createElement("div");
    bar.id = "bfm-desktop-gpu";
    bar.setAttribute("role", "status");
    bar.style.cssText = "position:fixed;left:12px;right:12px;bottom:12px;z-index:2147483647;padding:10px 14px;border-radius:10px;font:13px system-ui;background:#2a1c1c;color:#ffd9d9;border:1px solid #6b3a3a;display:flex;gap:12px;align-items:center;justify-content:space-between";
    const text = document.createElement("span");
    const webkit = (navigator.userAgent.match(/Version\/[\d.]+/) || ["unknown WebKit"])[0];
    text.textContent = "WebGPU is not available in this webview (" + webkit + "), so the 3D graph cannot render. The other pages work.";
    const close = document.createElement("button");
    close.textContent = "Dismiss";
    close.onclick = () => bar.remove();
    bar.append(text, close);
    document.documentElement.append(bar);
  };
  if (document.readyState === "loading") addEventListener("DOMContentLoaded", check);
  else check();
})();"#;

const DESKTOP_SCRIPT: &str = r#"(() => {
  const mark = () => { document.documentElement.dataset.desktop = ""; };
  if (document.documentElement) mark();
  else addEventListener("DOMContentLoaded", mark);
})();"#;

#[cfg(target_os = "macos")]
const TITLEBAR_SCRIPT: &str = r#"(() => {
  const mark = () => { document.documentElement.dataset.titlebar = "overlay"; };
  if (document.documentElement) mark();
  else addEventListener("DOMContentLoaded", mark);
})();"#;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Gpu {
    supported: bool,
    adapter: String,
    agent: String,
    secure: bool,
}

struct Shared {
    cfg: Config,
    cfg_path: PathBuf,
    cfg_error: Option<String>,
    agent: ureq::Agent,
    ui_port: Option<u16>,
    status: Mutex<Status>,
    on_dashboard: AtomicBool,
    gpu: Mutex<Option<Gpu>>,
    log: Mutex<String>,
    shortcut_error: Mutex<Option<String>>,
}

#[derive(Serialize)]
struct Info {
    version: &'static str,
    status: Status,
    api: String,
    dashboard: String,
    config_path: String,
    config_error: Option<String>,
    binary: Option<String>,
    shortcut: String,
    shortcut_error: Option<String>,
    gpu: Option<Gpu>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn local_page(name: &str) -> Url {
    let base = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };

    Url::parse(&format!("{base}/{name}")).expect("static url is valid")
}

fn dashboard_url(s: &Shared) -> Option<Url> {
    if !s.cfg.dashboard.is_empty() {
        return Url::parse(&s.cfg.dashboard).ok();
    }

    s.ui_port
        .and_then(|p| Url::parse(&format!("http://127.0.0.1:{p}/")).ok())
}

fn tray_icon(state: Health) -> Option<Image<'static>> {
    let bytes: &[u8] = match state {
        Health::Healthy => include_bytes!("../icons/tray-healthy.png"),
        Health::Degraded => include_bytes!("../icons/tray-degraded.png"),
        Health::Down => include_bytes!("../icons/tray-down.png"),
    };

    Image::from_bytes(bytes).ok()
}

fn status_label(s: &Status) -> String {
    match s.state {
        Health::Healthy => "BFM is running".to_owned(),
        Health::Degraded => format!("BFM: {}", s.detail),
        Health::Down => "BFM is not running".to_owned(),
    }
}

fn build_menu(app: &AppHandle, s: &Status, shortcut: &str) -> tauri::Result<Menu<tauri::Wry>> {
    let status = MenuItem::with_id(app, "status", status_label(s), false, None::<&str>)?;
    let dashboard = MenuItem::with_id(app, "dashboard", "Open dashboard", true, None::<&str>)?;
    let recall = MenuItem::with_id(
        app,
        "recall",
        format!("Quick recall ({shortcut})"),
        true,
        None::<&str>,
    )?;
    let start_text = if s.state == Health::Down {
        "Start BFM"
    } else {
        "Restart BFM"
    };
    let start = MenuItem::with_id(app, "start", start_text, true, None::<&str>)?;
    let probe = MenuItem::with_id(app, "probe", "Hook probe", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit BFM", true, None::<&str>)?;
    let line = PredefinedMenuItem::separator(app)?;

    Menu::with_items(
        app,
        &[
            &status, &line, &dashboard, &recall, &line, &start, &probe, &settings, &line, &quit,
        ],
    )
}

fn update_tray(app: &AppHandle, s: &Status) {
    let shared = app.state::<Shared>();
    let Some(tray) = app.tray_by_id("bfm") else {
        return;
    };

    if let Some(icon) = tray_icon(s.state) {
        let _ = tray.set_icon(Some(icon));
    }

    let _ = tray.set_tooltip(Some(status_label(s)));

    if let Ok(menu) = build_menu(app, s, &shared.cfg.shortcut) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn on_local_settings(win: &WebviewWindow) -> bool {
    win.url().is_ok_and(|u| u.path().ends_with("settings.html"))
}

fn route_main(app: &AppHandle, s: &Status) {
    let shared = app.state::<Shared>();
    let Some(win) = main_window(app) else { return };

    if on_local_settings(&win) {
        return;
    }

    let on_dash = shared.on_dashboard.load(Ordering::SeqCst);

    if s.state == Health::Down {
        if on_dash
            || win.url().is_ok_and(|u| {
                u.scheme().starts_with("http") && u.host_str() != Some("tauri.localhost")
            })
        {
            shared.on_dashboard.store(false, Ordering::SeqCst);
            let _ = win.navigate(local_page("offline.html"));
        }

        return;
    }

    if !on_dash && let Some(url) = dashboard_url(&shared) {
        shared.on_dashboard.store(true, Ordering::SeqCst);
        let _ = win.navigate(url);
    }
}

fn apply(app: &AppHandle, next: Status) {
    let shared = app.state::<Shared>();
    let changed = {
        let mut g = lock(&shared.status);
        let changed = *g != next;

        g.clone_from(&next);

        changed
    };

    if changed {
        update_tray(app, &next);
        route_main(app, &next);
    }
}

fn refresh(app: &AppHandle) -> Status {
    let shared = app.state::<Shared>();
    let next = health::fetch(&shared.agent, &config::api_base(&shared.cfg));

    apply(app, next.clone());
    dump(app);

    next
}

fn env_os(name: &str) -> Option<std::ffi::OsString> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    set(name).or_else(|| {
        name.strip_prefix("BFM_")
            .and_then(|rest| set(&format!("MEMORY_{rest}")))
    })
}

fn dump(app: &AppHandle) {
    let Some(path) = env_os("BFM_DESKTOP_DUMP") else {
        return;
    };
    let shared = app.state::<Shared>();
    let visible = |label: &str| {
        app.get_webview_window(label)
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false)
    };
    let main_url = main_window(app)
        .and_then(|w| w.url().ok())
        .map(|u| u.to_string());
    let body = serde_json::json!({
        "status": lock(&shared.status).clone(),
        "gpu": lock(&shared.gpu).clone(),
        "main_url": main_url,
        "main_visible": visible("main"),
        "recall_visible": visible("recall"),
        "ui_port": shared.ui_port,
        "shortcut": shared.cfg.shortcut,
        "shortcut_error": lock(&shared.shortcut_error).clone(),
        "config_error": shared.cfg_error,
    });

    let _ = std::fs::write(path, body.to_string());
}

pub fn selftest(prompt: &str) -> bool {
    let cfg = Config::default();
    let api = config::api_base(&cfg);
    let agent = health::agent(5);
    let status = health::fetch(&agent, &api);
    let recall = recall::run(&agent, &api, "", prompt);

    println!(
        "{}",
        serde_json::json!({
            "status": status,
            "recall": recall.as_ref().ok(),
            "recall_error": recall.as_ref().err(),
        })
    );

    status.state != Health::Down && recall.is_ok()
}

fn show_window(w: &WebviewWindow) {
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

fn show_main(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        show_window(&w);
    }
}

fn show_settings(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.navigate(local_page("settings.html"));
        show_window(&w);
    }
}

fn toggle_recall(app: &AppHandle) {
    let Some(w) = app.get_webview_window("recall") else {
        return;
    };

    if w.is_visible().unwrap_or(false) {
        let _ = w.hide();

        return;
    }

    let _ = w.center();
    show_window(&w);
    let _ = w.emit("recall-open", ());
}

fn show_log(app: &AppHandle, text: String) {
    *lock(&app.state::<Shared>().log) = text;

    if let Some(w) = app.get_webview_window("log") {
        show_window(&w);
        let _ = w.emit("log-update", ());
    }
}

fn start_in_background(app: &AppHandle) {
    let app = app.clone();

    thread::spawn(move || {
        let configured = app.state::<Shared>().cfg.memory_bin.clone();
        let res = daemon::start(&configured);

        thread::sleep(Duration::from_secs(3));
        refresh(&app);

        if let Err(e) = res {
            show_log(&app, format!("could not start BFM\n\n{e}"));
        }
    });
}

fn probe_in_background(app: &AppHandle) {
    let app = app.clone();

    show_log(&app, "running bfm doctor --probe-hooks ...".to_owned());

    thread::spawn(move || {
        let configured = app.state::<Shared>().cfg.memory_bin.clone();
        let text = daemon::probe(&configured).unwrap_or_else(|e| e);

        show_log(&app, text);
    });
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "dashboard" => show_main(app),
        "recall" => toggle_recall(app),
        "start" => start_in_background(app),
        "probe" => probe_in_background(app),
        "settings" => show_settings(app),
        "quit" => app.exit(0),
        _ => {}
    }
}

#[tauri::command]
fn info(app: State<'_, Shared>) -> Info {
    Info {
        version: env!("CARGO_PKG_VERSION"),
        status: lock(&app.status).clone(),
        api: config::api_base(&app.cfg),
        dashboard: dashboard_url(&app)
            .map(|u| u.to_string())
            .unwrap_or_default(),
        config_path: app.cfg_path.display().to_string(),
        config_error: app.cfg_error.clone(),
        binary: daemon::find(&app.cfg.memory_bin).map(|p| p.display().to_string()),
        shortcut: app.cfg.shortcut.clone(),
        shortcut_error: lock(&app.shortcut_error).clone(),
        gpu: lock(&app.gpu).clone(),
    }
}

#[tauri::command]
async fn start_daemon(app: AppHandle) -> Result<String, String> {
    let configured = app.state::<Shared>().cfg.memory_bin.clone();
    let out = tauri::async_runtime::spawn_blocking(move || daemon::start(&configured))
        .await
        .map_err(|e| e.to_string())??;

    thread::sleep(Duration::from_secs(2));
    refresh(&app);

    Ok(out)
}

#[tauri::command]
async fn retry(app: AppHandle) -> Status {
    tauri::async_runtime::spawn_blocking(move || refresh(&app))
        .await
        .unwrap_or_else(|e| Status::down(e.to_string()))
}

#[tauri::command]
async fn quick_recall(app: State<'_, Shared>, prompt: String) -> Result<recall::Recall, String> {
    let agent = app.agent.clone();
    let api = config::api_base(&app.cfg);
    let ns = app.cfg.namespace.clone();

    tauri::async_runtime::spawn_blocking(move || recall::run(&agent, &api, &ns, &prompt))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn hide_recall(app: AppHandle) {
    if let Some(w) = app.get_webview_window("recall") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn report_gpu(app: AppHandle, state: State<'_, Shared>, gpu: Gpu) {
    *lock(&state.gpu) = Some(gpu);

    let s = lock(&state.status).clone();

    update_tray(&app, &s);
    dump(&app);
}

#[tauri::command]
fn get_log(state: State<'_, Shared>) -> String {
    lock(&state.log).clone()
}

#[tauri::command]
fn open_dashboard(app: AppHandle) {
    let shared = app.state::<Shared>();
    let healthy = lock(&shared.status).state != Health::Down;

    if let Some(w) = main_window(&app) {
        shared.on_dashboard.store(false, Ordering::SeqCst);

        let target = if healthy {
            dashboard_url(&shared)
        } else {
            None
        };

        let _ = w.navigate(target.unwrap_or_else(|| local_page("offline.html")));

        if healthy {
            shared.on_dashboard.store(true, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
fn reveal_config(app: AppHandle, state: State<'_, Shared>) -> Result<(), String> {
    let path = state.cfg_path.clone();

    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }

        std::fs::write(&path, config::TEMPLATE).map_err(|e| e.to_string())?;
    }

    app.opener()
        .reveal_item_in_dir(&path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_docs(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(DOCS_URL, None::<&str>)
        .map_err(|e| e.to_string())
}

fn dashboard_dir(app: &AppHandle) -> Option<PathBuf> {
    let bundled = app.path().resource_dir().ok().map(|d| d.join("dashboard"));
    let dev = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist"));

    [bundled, Some(dev)]
        .into_iter()
        .flatten()
        .find(|p| p.join("index.html").is_file())
}

fn build_windows(app: &AppHandle) -> tauri::Result<()> {
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("offline.html".into()))
        .title("BFM")
        .inner_size(1280.0, 860.0)
        .min_inner_size(720.0, 520.0)
        .initialization_script(GPU_SCRIPT)
        .initialization_script(DESKTOP_SCRIPT);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .initialization_script(TITLEBAR_SCRIPT);

    let main = builder.build()?;

    let hide_on_close = |w: WebviewWindow| {
        let handle = w.clone();

        w.on_window_event(move |e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = handle.hide();
            }
        });
    };

    hide_on_close(main);

    let recall = WebviewWindowBuilder::new(app, "recall", WebviewUrl::App("recall.html".into()))
        .title("BFM recall")
        .inner_size(620.0, 460.0)
        .decorations(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .center()
        .build()?;

    let handle = recall.clone();

    recall.on_window_event(move |e| {
        if let WindowEvent::Focused(false) = e {
            let _ = handle.hide();
        }
    });

    let log = WebviewWindowBuilder::new(app, "log", WebviewUrl::App("log.html".into()))
        .title("BFM hook probe")
        .inner_size(760.0, 520.0)
        .visible(false)
        .center()
        .build()?;

    hide_on_close(log);

    WebviewWindowBuilder::new(app, "gpu", WebviewUrl::App("gpu.html".into()))
        .title("BFM webgpu check")
        .inner_size(1.0, 1.0)
        .skip_taskbar(true)
        .visible(false)
        .build()?;

    Ok(())
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app)
        }))
        .plugin(tauri_plugin_opener::init());

    #[cfg(feature = "updater")]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());

    let app = builder
        .setup(|app| {
            let handle = app.handle().clone();
            let cfg_path = match env_os("BFM_DESKTOP_CONFIG") {
                Some(p) => PathBuf::from(p),
                None => app.path().app_config_dir()?.join("desktop.toml"),
            };
            let (cfg, cfg_error) = match config::load_or_legacy(&cfg_path) {
                Ok(c) => (c, None),
                Err(e) => (Config::default(), Some(e)),
            };

            #[cfg(target_os = "macos")]
            if !cfg.show_dock {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }

            let ui_port = if cfg.dashboard.is_empty() {
                dashboard_dir(&handle)
                    .and_then(|dir| uiserver::start(dir, config::api_base(&cfg)).ok())
            } else {
                None
            };

            let shortcut = cfg.shortcut.clone();
            let secs = cfg.poll_secs;
            let auto_start = cfg.start_daemon;

            app.manage(Shared {
                cfg,
                cfg_path,
                cfg_error,
                agent: health::agent(3),
                ui_port,
                status: Mutex::new(Status::down("starting")),
                on_dashboard: AtomicBool::new(false),
                gpu: Mutex::new(None),
                log: Mutex::new(String::new()),
                shortcut_error: Mutex::new(None),
            });

            build_windows(&handle)?;

            if let Some(w) = main_window(&handle) {
                let _ = w.show();
                let _ = w.set_focus();
            }

            let menu = build_menu(&handle, &Status::down("starting"), &shortcut)?;
            let mut tray = TrayIconBuilder::with_id("bfm")
                .tooltip("BFM")
                .menu(&menu)
                .on_menu_event(|app, event| on_menu(app, event.id().as_ref()));

            if let Some(icon) = tray_icon(Health::Down) {
                tray = tray.icon(icon);
            }

            tray.build(&handle)?;

            handle.plugin(
                tauri_plugin_global_shortcut::Builder::new()
                    .with_handler(|app, _shortcut, event| {
                        if event.state() == ShortcutState::Pressed {
                            toggle_recall(app);
                        }
                    })
                    .build(),
            )?;

            if let Err(e) = handle.global_shortcut().register(shortcut.as_str()) {
                *lock(&handle.state::<Shared>().shortcut_error) = Some(e.to_string());
            }

            thread::spawn(move || {
                let first = refresh(&handle);

                if auto_start && first.state == Health::Down {
                    start_in_background(&handle);
                }

                loop {
                    thread::sleep(Duration::from_secs(secs));
                    refresh(&handle);
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            info,
            start_daemon,
            retry,
            quick_recall,
            hide_recall,
            report_gpu,
            get_log,
            open_dashboard,
            reveal_config,
            open_docs
        ])
        .build(tauri::generate_context!())
        .expect("error while building the BFM desktop app");

    app.run(|_app, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event
            && code.is_none()
        {
            api.prevent_exit();
        }
    });
}
