use std::path::Path;
use std::time::Duration;

use bfm_engine::service::config::read_config_path;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use url::Url;

use crate::args::{has, last_of, parse_long};
use crate::commands::init::{
    DEFAULT_LISTEN_PORT, WorkerProviderChoice, listen_port_from_config,
    write_worker_config_preserving,
};
use crate::commands::worker::load_worker_config_summary_in;
use crate::inference::{
    AuthorizeUrlParams, CALLBACK_PATH, ChatGptEndpoints, ChatGptProfile, DiscoveredModel,
    active_chatgpt_profile, build_authorize_url, ct_eq, disconnect_chatgpt,
    discover_chatgpt_models, ensure_host_id, exchange_authorization_code, inference_store_path,
    load_store, persist_issued_client_id, pkce_challenge, random_token_32,
    save_verified_chatgpt_profile, validate_endpoint_url, validate_issued_client_id,
    verify_id_token,
};
use crate::result::CommandResult;
use crate::sys::Sys;

const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(300);
const CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);

pub fn inference_usage() -> Vec<String> {
    crate::help::for_topic("inference")
}

pub fn inference_status_usage() -> Vec<String> {
    crate::help::for_topic("inference status")
}

pub fn inference_connect_usage() -> Vec<String> {
    crate::help::for_topic("inference connect")
}

pub fn inference_models_usage() -> Vec<String> {
    crate::help::for_topic("inference models")
}

pub fn inference_disconnect_usage() -> Vec<String> {
    crate::help::for_topic("inference disconnect")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoopbackCallback {
    code: String,
    client_id: Option<String>,
}

fn open_browser(url: &str) -> bool {
    if url.chars().any(char::is_control) || validate_endpoint_url("browser URL", url).is_err() {
        return false;
    }
    let cmd = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("rundll32.exe", vec!["url.dll,FileProtocolHandler", url])
    } else {
        ("xdg-open", vec![url])
    };
    std::process::Command::new(cmd.0)
        .args(cmd.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

fn callback_html(status_line: &str, title: &str, body: &str) -> String {
    let doc = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head><body style=\"font-family:system-ui,sans-serif;max-width:460px;margin:64px auto;padding:0 16px\"><h1>{title}</h1><p>{body}</p></body></html>"
    );
    format!(
        "HTTP/1.1 {status_line}\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\nreferrer-policy: no-referrer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{doc}",
        doc.len()
    )
}

async fn await_chatgpt_callback(
    listener: TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> Result<LoopbackCallback, String> {
    tokio::time::timeout(timeout, async {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| format!("loopback accept failed: {e}"))?;
            let mut buf = [0u8; 8192];
            let Ok(Ok(n)) = tokio::time::timeout(CONN_READ_TIMEOUT, stream.read(&mut buf)).await
            else {
                let _ = stream.shutdown().await;
                continue;
            };
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]);
            let Some(first_line) = raw.lines().next() else {
                continue;
            };
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            let parsed = if method == "GET" && target.starts_with('/') {
                Url::parse(&format!("http://127.0.0.1{target}")).ok()
            } else {
                None
            };
            let Some(parsed) = parsed.filter(|u| u.path() == CALLBACK_PATH) else {
                let not_found =
                    "HTTP/1.1 404 Not Found\r\ncache-control: no-store\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = stream.write_all(not_found.as_bytes()).await;
                let _ = stream.shutdown().await;
                continue;
            };
            let mut code: Option<String> = None;
            let mut state: Option<String> = None;
            let mut client_id: Option<String> = None;
            let mut err_param: Option<String> = None;
            let mut err_desc: Option<String> = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "client_id" => client_id = Some(v.into_owned()),
                    "error" => err_param = Some(v.into_owned()),
                    "error_description" => err_desc = Some(v.into_owned()),
                    _ => {}
                }
            }
            if !ct_eq(state.as_deref().unwrap_or(""), expected_state) {
                let _ = stream
                    .write_all(
                        callback_html(
                            "400 Bad Request",
                            "Connection failed",
                            "State mismatch. Return to the browser tab started by Superaligned.",
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                continue;
            }
            if let Some(err_val) = err_param {
                let detail = err_desc
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| err_val.clone(), |d| format!("{err_val}: {d}"));
                let _ = stream
                    .write_all(
                        callback_html(
                            "200 OK",
                            "ChatGPT connection cancelled",
                            "Authorization was not completed. You can close this tab.",
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                return Err(format!("ChatGPT sign-in cancelled: {detail}"));
            }
            let Some(auth_code) = code.filter(|s| !s.trim().is_empty()) else {
                let _ = stream
                    .write_all(
                        callback_html(
                            "400 Bad Request",
                            "Connection failed",
                            "Missing authorization code.",
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.shutdown().await;
                return Err("callback did not include an authorization code".to_owned());
            };
            let _ = stream
                .write_all(
                    callback_html(
                        "200 OK",
                        "ChatGPT connected to Superaligned",
                        "Local inference authorization succeeded. You can close this tab and return to your terminal.",
                    )
                    .as_bytes(),
                )
                .await;
            let _ = stream.shutdown().await;
            return Ok(LoopbackCallback {
                code: auth_code,
                client_id: client_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            });
        }
    })
    .await
    .map_err(|_| "timed out waiting for ChatGPT browser callback".to_owned())?
}

fn detected_api_key_envs(sys: &Sys) -> Vec<(&'static str, &'static str, bool)> {
    let present = |key: &str| {
        sys.env
            .get(key)
            .map(String::as_str)
            .is_some_and(|v| !v.trim().is_empty())
    };
    vec![
        ("openai", "OPENAI_API_KEY", present("OPENAI_API_KEY")),
        (
            "anthropic",
            "ANTHROPIC_API_KEY",
            present("ANTHROPIC_API_KEY"),
        ),
        (
            "google",
            "GEMINI_API_KEY / GOOGLE_API_KEY",
            present("GEMINI_API_KEY") || present("GOOGLE_API_KEY"),
        ),
        (
            "custom",
            "SUPERALIGNED_LLM_API_KEY",
            present("SUPERALIGNED_LLM_API_KEY") || present("BFM_LLM_API_KEY"),
        ),
    ]
}

fn resolved_listen_port(explicit_config: Option<&str>, sys: &Sys) -> u16 {
    if let Some(p) = explicit_config {
        return listen_port_from_config(Path::new(p));
    }
    read_config_path(&[], &sys.cwd, &sys.home)
        .ok()
        .map(|p| listen_port_from_config(Path::new(&p)))
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

pub async fn run_inference(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let Some(sub) = argv.first().map(String::as_str) else {
        return run_status(&[], sys).await;
    };
    if sub == "--help" || sub == "-h" {
        return CommandResult::ok(inference_usage());
    }
    let rest = &argv[1..];
    match sub {
        "status" => run_status(rest, sys).await,
        "connect" => run_connect(rest, explicit_config, sys).await,
        "models" => run_models(rest, sys).await,
        "disconnect" => run_disconnect(rest, sys).await,
        other => {
            let mut err = vec![format!("unknown inference command: {other}")];
            err.extend(inference_usage());
            CommandResult::fail(err)
        }
    }
}

async fn run_status(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(inference_status_usage());
    }
    let parsed = match parse_long(argv, &[], &["--json"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(inference_status_usage());
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let store = load_store(&sys.home);
    let profile = active_chatgpt_profile(&store);
    let worker_cfg = load_worker_config_summary_in(&sys.home, &sys.env).ok();
    let api_keys = detected_api_key_envs(sys);
    let store_path = inference_store_path(&sys.home);

    if as_json {
        let chatgpt_json = match profile {
            Some(p) => json!({
                "connected": p.is_connected(),
                "registered": true,
                "client_id": p.client_id,
                "email": p.email,
                "plan": p.plan,
                "sharing_eligible": p.sharing_eligible,
                "eligibility_reason": p.eligibility_reason(),
                "expires_at": p.expires_at,
                "updated_at": p.updated_at,
            }),
            None => json!({
                "connected": false,
                "registered": false,
                "sharing_eligible": false,
            }),
        };
        let keys_json: Vec<serde_json::Value> = api_keys
            .iter()
            .map(|(provider, env_var, configured)| {
                json!({
                    "provider": provider,
                    "env": env_var,
                    "configured": configured,
                })
            })
            .collect();
        let payload = json!({
            "storage": store_path.display().to_string(),
            "credentials_local_only": true,
            "chatgpt": chatgpt_json,
            "worker": worker_cfg.as_ref().map(|w| json!({
                "provider": w.provider,
                "model": w.llm_model,
                "base_url": w.llm_base_url,
                "api_key_set": w.llm_api_key.is_some(),
            })),
            "api_keys": keys_json,
            "anthropic_policy": "Use an Anthropic Console API key or the unmodified local Claude Code CLI harness (`--provider claude-code`). Consumer claude.ai OAuth tokens are not collected or reused.",
        });
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }

    let mut out = vec![format!(
        "inference store: {} (local only)",
        store_path.display()
    )];
    match profile {
        Some(p) if p.is_connected() => {
            let acct = p.email.as_deref().unwrap_or("connected account");
            let plan = p.plan.as_deref().unwrap_or("unknown");
            let elig = if p.sharing_eligible {
                "eligible for direct plan usage"
            } else {
                "not eligible for plan usage"
            };
            out.push(format!(
                "chatgpt: connected as {acct} (plan: {plan}, {elig})"
            ));
            if let Some(reason) = p.eligibility_reason() {
                out.push(format!("chatgpt warning: {reason}"));
            }
            if let Some(exp) = &p.expires_at {
                out.push(format!("chatgpt token expires: {exp}"));
            }
        }
        Some(p) => {
            out.push(format!(
                "chatgpt: disconnected (saved registration {}; run `superaligned inference connect chatgpt`)",
                p.client_id
            ));
        }
        None => {
            out.push(
                "chatgpt: not connected (run `superaligned inference connect chatgpt`)".to_owned(),
            );
        }
    }
    if let Some(w) = worker_cfg {
        out.push(format!("worker provider: {}", w.provider_display()));
    }
    let configured_keys: Vec<String> = api_keys
        .iter()
        .filter(|(_, _, ok)| *ok)
        .map(|(provider, env_var, _)| format!("{provider} ({env_var})"))
        .collect();
    if configured_keys.is_empty() {
        out.push("api keys in env: none detected (OpenAI, Anthropic, Google, and compatible endpoints remain supported)".to_owned());
    } else {
        out.push(format!("api keys in env: {}", configured_keys.join(", ")));
    }
    out.push(
        "anthropic: use ANTHROPIC_API_KEY or `--provider claude-code` (official local CLI); consumer claude.ai OAuth tokens are never reused"
            .to_owned(),
    );
    CommandResult::ok(out)
}

async fn run_connect(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(inference_connect_usage());
    }
    let Some(provider_raw) = argv.first().filter(|a| !a.starts_with('-')) else {
        let mut err = vec![
            "inference connect requires a provider name (currently supported: chatgpt)".to_owned(),
        ];
        err.extend(inference_connect_usage());
        return CommandResult::fail(err);
    };
    let provider = provider_raw.trim().to_ascii_lowercase();
    if provider == "claude" || provider == "anthropic" {
        return CommandResult::fail(vec![
            "Anthropic does not permit third-party apps to reuse consumer claude.ai OAuth tokens (https://code.claude.com/docs/en/legal-and-compliance).".to_owned(),
            "Supported official options: use an Anthropic Console API key (`superaligned worker setup --provider openai --llm-base-url <compatible-url> ...`) or run the unmodified local Claude Code CLI (`superaligned worker setup --provider claude-code`).".to_owned(),
        ]);
    }
    if provider != "chatgpt" && provider != "openai-chatgpt" {
        return CommandResult::fail(vec![format!(
            "unsupported inference OAuth provider {provider_raw:?}: use `chatgpt` for Sign in with ChatGPT, or configure API keys via `superaligned worker setup --provider openai`"
        )]);
    }

    let parsed = match parse_long(
        &argv[1..],
        &["--model"],
        &["--new", "--no-browser", "--no-worker"],
    ) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(inference_connect_usage());
            return CommandResult::fail(err);
        }
    };
    let force_new = parsed.iter().any(|(k, _)| k == "--new");
    let no_browser = parsed.iter().any(|(k, _)| k == "--no-browser");
    let no_worker = parsed.iter().any(|(k, _)| k == "--no-worker");
    let explicit_model = last_of(&parsed, "--model")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let endpoints = match ChatGptEndpoints::from_env(&sys.env) {
        Ok(eps) => eps,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let profile = match connect_chatgpt_flow(
        &sys.home,
        &endpoints,
        force_new,
        !no_browser,
        LOOPBACK_TIMEOUT,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let discovered: Vec<DiscoveredModel> = if profile.sharing_eligible {
        discover_chatgpt_models(&sys.home, &endpoints)
            .await
            .map(|(_, models)| models)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let selected_model = explicit_model.or_else(|| discovered.first().map(|m| m.slug.clone()));

    let mut out =
        vec!["Connected ChatGPT inference account (credentials stored locally).".to_owned()];
    if let Some(email) = &profile.email {
        out.push(format!("account: {email}"));
    }
    if let Some(plan) = &profile.plan {
        out.push(format!("plan: {plan}"));
    }
    out.push(format!(
        "plan usage eligible: {}",
        if profile.sharing_eligible {
            "yes"
        } else {
            "no"
        }
    ));
    if let Some(reason) = profile.eligibility_reason() {
        out.push(format!("warning: {reason}"));
    }
    if !discovered.is_empty() {
        let preview: Vec<&str> = discovered.iter().take(6).map(|m| m.slug.as_str()).collect();
        out.push(format!(
            "models ({} available): {}",
            discovered.len(),
            preview.join(", ")
        ));
    }
    out.push(format!(
        "credentials: {} (mode 600, local only)",
        inference_store_path(&sys.home).display()
    ));

    if !no_worker && profile.sharing_eligible {
        let port = resolved_listen_port(explicit_config, sys);
        let choice = WorkerProviderChoice::ChatGpt {
            model: selected_model.clone(),
        };
        match write_worker_config_preserving(
            &sys.home,
            port,
            Some(&choice),
            selected_model.as_deref(),
            None,
            None,
        ) {
            Ok(wp) => {
                let model_note = selected_model
                    .as_deref()
                    .map_or_else(String::new, |m| format!(" (model: {m})"));
                out.push(format!("worker configured: chatgpt{model_note} in {wp}"));
                out.push(
                    "next: run `superaligned service restart` (or `superaligned worker check`) to verify extraction."
                        .to_owned(),
                );
            }
            Err(e) => {
                out.push(format!("warning: could not update worker.toml: {e}"));
            }
        }
    } else if !profile.sharing_eligible {
        out.push(
            "worker config was not changed because this account is not eligible for direct ChatGPT plan usage."
                .to_owned(),
        );
    }
    CommandResult::ok(out)
}

async fn connect_chatgpt_flow(
    home: &str,
    endpoints: &ChatGptEndpoints,
    force_new: bool,
    launch_browser: bool,
    timeout: Duration,
) -> Result<ChatGptProfile, String> {
    let host_id = ensure_host_id(home)?;
    let existing = if force_new {
        None
    } else {
        let store = load_store(home);
        active_chatgpt_profile(&store).cloned()
    };

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind loopback callback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed to read loopback address: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");

    let verifier = random_token_32();
    let challenge = pkce_challenge(&verifier);
    let state = random_token_32();
    let nonce = random_token_32();

    let id_token_hint = if launch_browser {
        existing.as_ref().and_then(|p| p.id_token.as_deref())
    } else {
        None
    };
    let auth_url = build_authorize_url(&AuthorizeUrlParams {
        endpoints,
        issued_client_id: existing.as_ref().map(|p| p.client_id.as_str()),
        host_id: &host_id,
        redirect_uri: &redirect_uri,
        state: &state,
        nonce: &nonce,
        code_challenge: &challenge,
        id_token_hint,
        login_hint: existing.as_ref().and_then(|p| p.email.as_deref()),
    })?;

    if launch_browser {
        let _ = open_browser(&auth_url);
        let safe_display = if id_token_hint.is_some() {
            build_authorize_url(&AuthorizeUrlParams {
                endpoints,
                issued_client_id: existing.as_ref().map(|p| p.client_id.as_str()),
                host_id: &host_id,
                redirect_uri: &redirect_uri,
                state: &state,
                nonce: &nonce,
                code_challenge: &challenge,
                id_token_hint: None,
                login_hint: existing.as_ref().and_then(|p| p.email.as_deref()),
            })
            .unwrap_or_else(|_| auth_url.clone())
        } else {
            auth_url.clone()
        };
        eprintln!("Open this URL in your browser to connect ChatGPT:\n  {safe_display}");
    } else {
        eprintln!("Open this URL in your browser to connect ChatGPT:\n  {auth_url}");
    }

    let cb = await_chatgpt_callback(listener, &state, timeout).await?;
    let (issued_client_id, profile_id) = match existing.as_ref() {
        Some(prev) => (prev.client_id.clone(), prev.id.clone()),
        None => {
            let raw_cid = cb.client_id.as_deref().ok_or_else(|| {
                "ChatGPT callback did not include an issued client_id for dynamic registration"
                    .to_owned()
            })?;
            let valid_cid = validate_issued_client_id(raw_cid)?;
            let pid = persist_issued_client_id(home, None, &valid_cid)?;
            (valid_cid, pid)
        }
    };

    let tokens = exchange_authorization_code(
        endpoints,
        &issued_client_id,
        &cb.code,
        &verifier,
        &redirect_uri,
    )
    .await?;
    let Some(id_token) = tokens.id_token.as_deref() else {
        return Err(
            "ChatGPT did not return an ID token; retry `superaligned inference connect chatgpt`."
                .to_owned(),
        );
    };
    let identity = verify_id_token(endpoints, id_token, &issued_client_id, &nonce).await?;
    save_verified_chatgpt_profile(
        home,
        &profile_id,
        &issued_client_id,
        &endpoints.issuer,
        &identity,
        &tokens,
    )
}

async fn run_models(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(inference_models_usage());
    }
    let parsed = match parse_long(argv, &["--provider"], &["--json"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(inference_models_usage());
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let provider = last_of(&parsed, "--provider")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "chatgpt".to_owned());
    if provider != "chatgpt" {
        return CommandResult::fail(vec![format!(
            "unsupported --provider {provider:?} for model discovery (supported: chatgpt)"
        )]);
    }

    let endpoints = match ChatGptEndpoints::from_env(&sys.env) {
        Ok(eps) => eps,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let (profile, models) = match discover_chatgpt_models(&sys.home, &endpoints).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    if as_json {
        let payload = json!({
            "provider": "chatgpt",
            "account": profile.email,
            "plan": profile.plan,
            "sharing_eligible": profile.sharing_eligible,
            "models": models,
        });
        let rendered = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }

    if models.is_empty() {
        return CommandResult::ok(vec![
            "No eligible models returned for the connected ChatGPT account.".to_owned(),
        ]);
    }
    let mut out = vec![format!("ChatGPT models ({} available):", models.len())];
    for m in models {
        if m.display_name == m.slug {
            out.push(format!("  {}", m.slug));
        } else {
            out.push(format!("  {}  ({})", m.slug, m.display_name));
        }
    }
    CommandResult::ok(out)
}

async fn run_disconnect(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(inference_disconnect_usage());
    }
    let Some(provider_raw) = argv.first().filter(|a| !a.starts_with('-')) else {
        let mut err = vec![
            "inference disconnect requires a provider name (currently supported: chatgpt)"
                .to_owned(),
        ];
        err.extend(inference_disconnect_usage());
        return CommandResult::fail(err);
    };
    let provider = provider_raw.trim().to_ascii_lowercase();
    if provider != "chatgpt" {
        return CommandResult::fail(vec![format!(
            "unsupported inference provider {provider_raw:?}: expected chatgpt"
        )]);
    }
    let parsed = match parse_long(&argv[1..], &[], &["--forget"]) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(inference_disconnect_usage());
            return CommandResult::fail(err);
        }
    };
    let forget = parsed.iter().any(|(k, _)| k == "--forget");
    let endpoints = match ChatGptEndpoints::from_env(&sys.env) {
        Ok(eps) => eps,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let outcome = match disconnect_chatgpt(&sys.home, &endpoints, forget).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    if !outcome.had_connection && !outcome.profile_removed {
        return CommandResult::ok(vec!["ChatGPT is not connected.".to_owned()]);
    }
    let mut out = vec!["Disconnected local ChatGPT inference tokens.".to_owned()];
    match outcome.remote_revoked {
        Some(true) => out.push("Remote ChatGPT refresh session revoked.".to_owned()),
        Some(false) => out.push(
            "Warning: remote revocation could not be confirmed; you can also disconnect Superaligned in ChatGPT Settings."
                .to_owned(),
        ),
        None => {}
    }
    if outcome.profile_removed {
        out.push("Removed saved ChatGPT dynamic client registration.".to_owned());
    } else {
        out.push(
            "Saved client registration kept for faster reconnection (pass --forget to remove it)."
                .to_owned(),
        );
    }
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::commands::test_http::serve;
    use crate::inference::{CHATGPT_SCOPES, base64url_encode, ensure_fresh_chatgpt_token};

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-inf-cmd-{tag}-{}-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            cwd: h.clone(),
            home: h,
            env: bfm_engine::core::compat::Env::new(),
        }
    }

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn es256_signer() -> (EcdsaKeyPair, Value) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap_or_else(|e| panic!("{e}"));
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap_or_else(|e| panic!("{e}"));
        let pub_bytes = pair.public_key().as_ref();
        let jwk = json!({
            "kty": "EC",
            "crv": "P-256",
            "use": "sig",
            "alg": "ES256",
            "kid": "k1",
            "x": base64url_encode(&pub_bytes[1..33]),
            "y": base64url_encode(&pub_bytes[33..65]),
        });
        (pair, jwk)
    }

    fn make_jwt(pair: &EcdsaKeyPair, claims: &Value) -> String {
        let rng = SystemRandom::new();
        let h = base64url_encode(json!({"alg": "ES256", "kid": "k1"}).to_string().as_bytes());
        let p = base64url_encode(claims.to_string().as_bytes());
        let input = format!("{h}.{p}");
        let sig = pair
            .sign(&rng, input.as_bytes())
            .unwrap_or_else(|e| panic!("{e}"));
        format!("{input}.{}", base64url_encode(sig.as_ref()))
    }

    #[tokio::test]
    async fn full_siwc_connect_refresh_models_and_disconnect_lifecycle() {
        let (pair, jwk) = es256_signer();
        let nonce_box: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let nonce_srv = Arc::clone(&nonce_box);
        let issuer_box: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let issuer_srv = Arc::clone(&issuer_box);
        let refresh_count: Arc<Mutex<u32>> = Arc::new(Mutex::new(0));
        let refresh_srv = Arc::clone(&refresh_count);
        let revoked: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
        let revoked_srv = Arc::clone(&revoked);
        let pair_arc = Arc::new(pair);

        let stub = serve(move |req| {
            if req.starts_with("GET /.well-known/jwks.json ") {
                return (200, json!({ "keys": [jwk.clone()] }).to_string());
            }
            if req.starts_with("POST /api/accounts/oauth/token ") {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
                if body.contains("grant_type=authorization_code") {
                    let iss = issuer_srv.lock().map(|g| g.clone()).unwrap_or_default();
                    let nonce = nonce_srv.lock().map(|g| g.clone()).unwrap_or_default();
                    let now = chrono::Utc::now().timestamp();
                    let id_tok = make_jwt(
                        &pair_arc,
                        &json!({
                            "iss": iss,
                            "aud": "oaiapp_dyn_99",
                            "sub": "sub-alice",
                            "email": "alice@openai.test",
                            "name": "Alice",
                            "nonce": nonce,
                            "exp": now + 3600,
                            "https://api.openai.com/auth": {
                                "chatgpt_plan_type": "pro"
                            }
                        }),
                    );
                    return (
                        200,
                        json!({
                            "access_token": "at_initial_1",
                            "refresh_token": "rt_initial_1",
                            "id_token": id_tok,
                            "expires_in": 3600,
                            "scope": CHATGPT_SCOPES,
                        })
                        .to_string(),
                    );
                }
                if body.contains("grant_type=refresh_token") {
                    if let Ok(mut n) = refresh_srv.lock() {
                        *n += 1;
                    }
                    assert!(body.contains("refresh_token=rt_initial_1"), "{body}");
                    assert!(body.contains("client_id=oaiapp_dyn_99"), "{body}");
                    return (
                        200,
                        json!({
                            "access_token": "at_rotated_2",
                            "refresh_token": "rt_rotated_2",
                            "expires_in": 3600,
                            "scope": CHATGPT_SCOPES,
                        })
                        .to_string(),
                    );
                }
            }
            if req.starts_with("GET /models ") {
                if req.contains("Bearer at_initial_1") {
                    return (401, json!({"error": "expired"}).to_string());
                }
                if req.contains("Bearer at_rotated_2") {
                    return (
                        200,
                        json!({
                            "models": [
                                {"slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list"},
                                {"slug": "hidden-m", "display_name": "Hidden", "visibility": "hide"}
                            ]
                        })
                        .to_string(),
                    );
                }
                return (401, "{}".to_owned());
            }
            if req.starts_with("POST /api/accounts/oauth/revoke ") {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
                if body.contains("token=rt_rotated_2")
                    && body.contains("token_type_hint=refresh_token")
                    && body.contains("client_id=oaiapp_dyn_99")
                {
                    if let Ok(mut r) = revoked_srv.lock() {
                        *r = true;
                    }
                    return (200, String::new());
                }
                return (400, "{}".to_owned());
            }
            (404, "{}".to_owned())
        })
        .await;

        if let Ok(mut g) = issuer_box.lock() {
            *g = stub.url.clone();
        }
        let mut sys = temp_sys("siwc-e2e");
        sys.env
            .insert("SUPERALIGNED_CHATGPT_ISSUER".to_owned(), stub.url.clone());
        sys.env
            .insert("SUPERALIGNED_CHATGPT_API_BASE".to_owned(), stub.url.clone());
        let eps = ChatGptEndpoints::from_env(&sys.env).unwrap_or_else(|e| panic!("{e}"));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let port = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("{e}"))
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let verifier = random_token_32();
        let state = random_token_32();
        let nonce = random_token_32();
        if let Ok(mut g) = nonce_box.lock() {
            *g = nonce.clone();
        }
        let state_send = state.clone();
        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let http = crate::http::client().unwrap_or_else(|e| panic!("{e}"));
            let stray = http
                .get(format!(
                    "http://127.0.0.1:{port}{CALLBACK_PATH}?code=evil&state=wrong-state"
                ))
                .send()
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(stray.status().as_u16(), 400);
            let ok = http
                .get(format!(
                    "http://127.0.0.1:{port}{CALLBACK_PATH}?code=auth_code_1&state={state_send}&client_id=oaiapp_dyn_99"
                ))
                .send()
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(ok.status().as_u16(), 200);
            assert_eq!(
                ok.headers()
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            assert_eq!(
                ok.headers()
                    .get("referrer-policy")
                    .and_then(|v| v.to_str().ok()),
                Some("no-referrer")
            );
        });
        let cb = await_chatgpt_callback(listener, &state, Duration::from_secs(5))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = sender.await;
        assert_eq!(cb.code, "auth_code_1");
        assert_eq!(cb.client_id.as_deref(), Some("oaiapp_dyn_99"));

        let pid = persist_issued_client_id(&sys.home, None, "oaiapp_dyn_99")
            .unwrap_or_else(|e| panic!("{e}"));
        let tokens =
            exchange_authorization_code(&eps, "oaiapp_dyn_99", &cb.code, &verifier, &redirect_uri)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        let id = verify_id_token(
            &eps,
            tokens.id_token.as_deref().unwrap_or(""),
            "oaiapp_dyn_99",
            &nonce,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let saved = save_verified_chatgpt_profile(
            &sys.home,
            &pid,
            "oaiapp_dyn_99",
            &eps.issuer,
            &id,
            &tokens,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(saved.sharing_eligible);
        assert_eq!(saved.plan.as_deref(), Some("pro"));

        let models_res = run_models(&strs(&["--json"]), &sys).await;
        assert_eq!(models_res.exit_code, 0, "{:?}", models_res.err);
        let parsed: Value = serde_json::from_str(&models_res.out.join("\n")).unwrap_or_default();
        assert_eq!(parsed["models"][0]["slug"], "gpt-6.2-sol");
        assert_eq!(parsed["models"].as_array().map(Vec::len), Some(1));
        assert_eq!(*refresh_count.lock().unwrap_or_else(|e| panic!("{e}")), 1);

        let after_refresh = ensure_fresh_chatgpt_token(&sys.home, &eps, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(after_refresh.access_token.as_deref(), Some("at_rotated_2"));
        assert_eq!(after_refresh.refresh_token.as_deref(), Some("rt_rotated_2"));

        let dedup = ensure_fresh_chatgpt_token(&sys.home, &eps, Some("at_initial_1"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(dedup.access_token.as_deref(), Some("at_rotated_2"));
        assert_eq!(*refresh_count.lock().unwrap_or_else(|e| panic!("{e}")), 1);

        let status_res = run_status(&strs(&["--json"]), &sys).await;
        assert_eq!(status_res.exit_code, 0);
        let status_json: Value =
            serde_json::from_str(&status_res.out.join("\n")).unwrap_or_default();
        assert_eq!(status_json["chatgpt"]["connected"], true);
        assert_eq!(status_json["chatgpt"]["email"], "alice@openai.test");
        assert!(!status_res.out.join("\n").contains("at_rotated_2"));
        assert!(!status_res.out.join("\n").contains("rt_rotated_2"));

        let disc = run_disconnect(&strs(&["chatgpt"]), &sys).await;
        assert_eq!(disc.exit_code, 0, "{:?}", disc.err);
        assert!(*revoked.lock().unwrap_or_else(|e| panic!("{e}")));
        let store_after = load_store(&sys.home);
        assert_eq!(store_after.chatgpt.profiles.len(), 1);
        assert!(!store_after.chatgpt.profiles[0].is_connected());
        assert_eq!(store_after.chatgpt.profiles[0].client_id, "oaiapp_dyn_99");

        let anthropic_reject = run_connect(&strs(&["claude"]), None, &sys).await;
        assert_eq!(anthropic_reject.exit_code, 1);
        assert!(
            anthropic_reject
                .err
                .join("\n")
                .contains("legal-and-compliance")
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
