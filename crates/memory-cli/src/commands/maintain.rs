use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_service::config::Config;

use crate::args::{read_flag, strs};
use crate::install_paths::{default_url, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub const RUN_TIMEOUT_MS: u64 = 60_000;

pub fn maintain_usage() -> Vec<String> {
    strs(&[
        "usage: memory maintain [--url <url>] [--propose]",
        "",
        "  --url <url>  local service base URL (default: from the config file)",
        "  --propose    propose instead of applying",
    ])
}

pub async fn run_maintain(cfg: Option<&Config>, argv: &[String], _sys: &Sys) -> CommandResult {
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        return ok(maintain_usage());
    }
    inner(cfg, argv).await.unwrap_or_else(|e| fail(vec![e]))
}

async fn inner(cfg: Option<&Config>, argv: &[String]) -> Result<CommandResult, String> {
    for arg in argv.iter().filter(|arg| arg.starts_with("--")) {
        if !matches!(arg.as_str(), "--url" | "--propose") {
            return Err(format!("unknown maintain option: {arg}"));
        }
    }
    let raw_url = read_flag(argv, "url")?
        .or_else(|| cfg.map(default_url))
        .ok_or_else(|| "--url is required when no config file is present".to_owned())?;
    let address = normalize_server_url(&raw_url)?;
    let apply = !argv.iter().any(|a| a == "--propose");
    let body = JsonValue::Object(vec![
        ("apply".to_owned(), JsonValue::Bool(apply)),
        ("trigger".to_owned(), JsonValue::String("cli".to_owned())),
    ]);
    let target = format!("{address}/v1/maintain");
    let sent = crate::http::client()?
        .post(&target)
        .header("content-type", "application/json")
        .body(body.to_json_string())
        .timeout(Duration::from_millis(RUN_TIMEOUT_MS))
        .send()
        .await;
    let response = match sent {
        Ok(response) => response,
        Err(error) => {
            let detail = if error.is_timeout() {
                format!("no answer within {RUN_TIMEOUT_MS}ms")
            } else {
                crate::http::failure_text(&error)
            };
            return Ok(fail(vec![format!("maintenance failed: {detail}")]));
        }
    };
    let answer = crate::http::read_answer(response).await;
    if !answer.ok {
        let detail = answer
            .body
            .get("error")
            .and_then(JsonValue::as_str)
            .map_or_else(|| format!("HTTP {}", answer.status), str::to_owned);
        return Ok(fail(vec![format!("maintenance refused: {detail}")]));
    }
    let applied = matches!(answer.body.get("applied"), Some(JsonValue::Bool(true)));
    let counts: Vec<String> = [
        "duplicates",
        "contradictions",
        "entityMerges",
        "derivations",
    ]
    .iter()
    .filter_map(|key| match answer.body.get(key) {
        Some(JsonValue::Array(items)) if !items.is_empty() => {
            Some(format!("{key} {}", items.len()))
        }
        _ => None,
    })
    .collect();
    let mut out = vec![format!(
        "maintenance {}",
        if applied {
            "applied"
        } else if !apply {
            "proposed"
        } else {
            "completed"
        }
    )];
    if !counts.is_empty() {
        out.push(counts.join(", "));
    }
    Ok(ok(out))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_http::serve;

    #[tokio::test]
    async fn maintain_uses_local_route_without_auth_or_namespace_selector() {
        let server = serve(|_| (200, r#"{"applied":false}"#.to_owned())).await;
        let args = vec![
            "--url".to_owned(),
            server.url.clone(),
            "--propose".to_owned(),
        ];
        let result = inner(None, &args).await;
        assert!(result.is_ok());
        let requests = server.requests();
        let request = requests
            .first()
            .unwrap_or_else(|| panic!("maintenance request was not captured"));
        assert!(request.starts_with("POST /v1/maintain "));
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        assert!(request.ends_with(r#"{"apply":false,"trigger":"cli"}"#));
    }
}
