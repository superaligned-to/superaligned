use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::config::Config;
use memory_service::env_compat::Env;
use url::Url;

use crate::args::read_flag;
use crate::harness::credential::{
    CLI_CLIENT_ID, Credential, CredentialRead, DEFAULT_OAUTH_SCOPE, credential_path_for,
    read_credential_file, write_credential_file,
};
use crate::harness::settings::{parse_settings, settings_path};
use crate::http::{client, failure_text};
use crate::install_paths::{default_url, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::{Sys, now_ms};

pub fn auth_usage() -> Vec<String> {
    crate::args::strs(&[
        "usage: memory auth <login|logout|status> [options]",
        "",
        "  login [--url <url>] [--settings-file <path>]",
        "                            authenticate this client with a remote server",
        "  logout [--settings-file <path>]",
        "                            remove this client's cached credential",
        "  status [--settings-file <path>]",
        "                            show the cached client credential status",
    ])
}

fn form(values: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in values {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

async fn post_form(url: &Url, values: &[(&str, &str)]) -> Result<(u16, JsonValue), String> {
    let response = client()?
        .post(url.as_str())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(values))
        .timeout(Duration::from_millis(5000))
        .send()
        .await
        .map_err(|e| {
            format!(
                "could not reach {} ({})",
                url.origin().ascii_serialization(),
                failure_text(&e)
            )
        })?;
    let status = response.status().as_u16();
    let text = response.text().await.map_err(|e| e.to_string())?;
    let body = JsonValue::from_json_str(&text)
        .map_err(|_| format!("the server answered HTTP {status} with invalid JSON"))?;
    Ok((status, body))
}

fn field<'a>(body: &'a JsonValue, name: &str) -> Option<&'a str> {
    body.get(name).and_then(JsonValue::as_str)
}

async fn login(url: &str, settings_file: &str, client_id: &str) -> Result<(), String> {
    let base = Url::parse(url).map_err(|e| e.to_string())?;
    let device_url = base
        .join("/oauth/device_authorization")
        .map_err(|e| e.to_string())?;
    let (status, started) = post_form(
        &device_url,
        &[("client_id", client_id), ("scope", DEFAULT_OAUTH_SCOPE)],
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(field(&started, "error_description")
            .or_else(|| field(&started, "error"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("device authorization refused (HTTP {status})")));
    }
    let device_code =
        field(&started, "device_code").ok_or("device response omitted device_code")?;
    let user_code = field(&started, "user_code").ok_or("device response omitted user_code")?;
    let verify_url = field(&started, "verification_uri_complete")
        .or_else(|| field(&started, "verification_uri"))
        .ok_or("device response omitted verification_uri")?;
    let interval = started
        .get("interval")
        .and_then(JsonValue::as_f64)
        .filter(|n| n.is_finite() && *n >= 1.0)
        .unwrap_or(5.0) as u64;
    let lifetime = started
        .get("expires_in")
        .and_then(JsonValue::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(600.0) as u64;
    println!("Open {verify_url} and enter code {user_code}.");
    let token_url = base.join("/oauth/token").map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(lifetime);
    loop {
        if std::time::Instant::now() >= deadline {
            return Err("device code expired before authorization completed".to_owned());
        }
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let (status, answer) = post_form(
            &token_url,
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
                ("client_id", client_id),
            ],
        )
        .await?;
        if (200..300).contains(&status) {
            let access =
                field(&answer, "access_token").ok_or("token response omitted access_token")?;
            let refresh =
                field(&answer, "refresh_token").ok_or("token response omitted refresh_token")?;
            let mut credential = Credential::new(url, client_id);
            credential.set("accessToken", JsonValue::String(access.to_owned()));
            credential.set("refreshToken", JsonValue::String(refresh.to_owned()));
            let expires = answer
                .get("expires_in")
                .and_then(JsonValue::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(300.0);
            credential.set(
                "accessExpiresAtMs",
                JsonValue::Number(now_ms() + expires * 1000.0),
            );
            credential.set("renewedAtMs", JsonValue::Number(now_ms()));
            if let Some(subject) = field(&answer, "sub") {
                credential.set("subject", JsonValue::String(subject.to_owned()));
            }
            write_credential_file(&credential_path_for(settings_file), &credential)
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        match field(&answer, "error") {
            Some("authorization_pending") => {}
            Some("slow_down") => tokio::time::sleep(Duration::from_secs(5)).await,
            Some(error) => return Err(format!("device authorization failed: {error}")),
            None => return Err(format!("token endpoint answered HTTP {status}")),
        }
    }
}

fn chosen_url(cfg: Option<&Config>, argv: &[String], env: &Env) -> Result<String, String> {
    let configured = read_flag(argv, "url")?
        .or_else(|| env.get("MEMORY_URL").cloned())
        .or_else(|| cfg.map(default_url))
        .ok_or_else(|| {
            "--url is required when no config file or MEMORY_URL is available".to_owned()
        })?;
    normalize_server_url(&configured)
}

fn chosen_settings(argv: &[String], env: &Env, home: &str) -> Result<String, String> {
    let file = read_flag(argv, "settings-file")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| settings_path(env, home));
    if !std::path::Path::new(&file).is_absolute() {
        return Err("--settings-file must be an absolute path".to_owned());
    }
    Ok(file)
}

async fn auth_login(
    cfg: Option<&Config>,
    argv: &[String],
    sys: &Sys,
) -> Result<CommandResult, String> {
    let url = chosen_url(cfg, argv, &sys.env)?;
    let settings = chosen_settings(argv, &sys.env, &sys.home)?;
    let client_id = parse_settings(&sys.env, None)
        .client_id
        .unwrap_or_else(|| CLI_CLIENT_ID.to_owned());
    login(&url, &settings, &client_id).await?;
    Ok(ok(vec![format!("credential saved for {url}")]))
}

fn auth_logout(argv: &[String], sys: &Sys) -> Result<CommandResult, String> {
    let settings = chosen_settings(argv, &sys.env, &sys.home)?;
    let file = credential_path_for(&settings);
    let existed = std::fs::remove_file(&file).is_ok();
    Ok(ok(vec![if existed {
        format!("removed credential: {file}")
    } else {
        format!("no credential at {file}")
    }]))
}

fn auth_status(argv: &[String], sys: &Sys) -> Result<CommandResult, String> {
    let settings = chosen_settings(argv, &sys.env, &sys.home)?;
    let file = credential_path_for(&settings);
    let text = match read_credential_file(&file) {
        CredentialRead::Missing => return Ok(ok(vec![format!("no credential at {file}")])),
        CredentialRead::Loose(mode) => {
            return Ok(fail(vec![format!(
                "{file} is readable beyond its owner (mode {mode:03o})"
            )]));
        }
        CredentialRead::Malformed => {
            return Ok(fail(vec![format!(
                "{file} is not a usable client credential"
            )]));
        }
        CredentialRead::Ok(credential) => credential,
    };
    let subject = text.str("subject").unwrap_or("unknown");
    let server = text.str("server").unwrap_or("unknown server");
    let expires = text
        .num("accessExpiresAtMs")
        .map(|at| {
            if at > now_ms() {
                "access token cached"
            } else {
                "access token needs renewal"
            }
        })
        .unwrap_or("access token needs renewal");
    Ok(ok(vec![format!(
        "client credential for {subject} at {server}: {expires}"
    )]))
}

pub async fn run_auth(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    let Some(sub) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: auth_usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if sub == "--help" || sub == "-h" {
        return ok(auth_usage());
    }
    let rest = &argv[1..];
    let result = match sub {
        "login" => auth_login(cfg, rest, sys).await,
        "logout" => auth_logout(rest, sys),
        "status" => auth_status(rest, sys),
        _ => {
            let mut error = vec![format!("unknown auth command: {sub}")];
            error.extend(auth_usage());
            return fail(error);
        }
    };
    result.unwrap_or_else(|error| fail(vec![error]))
}
