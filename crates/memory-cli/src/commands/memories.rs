use memory_core::js_json::JsonValue;
use memory_service::doctor::{ProbeOutcome, ProbeRequest, ReqwestProbeFetch, error_of, probe_once};
use memory_service::env_compat::Env;
use url::Url;

use crate::harness::credential::{AccessRequest, AccessResolution, resolve_access};
use crate::harness::settings::{parse_settings, settings_path};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

struct Opts {
    namespace: Option<String>,
    cursor: Option<String>,
    limit: Option<String>,
    search: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        namespace: None,
        cursor: None,
        limit: None,
        search: None,
    };
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let slot = match flag {
            "--namespace" => &mut o.namespace,
            "--cursor" => &mut o.cursor,
            "--limit" => &mut o.limit,
            "--search" => &mut o.search,
            _ => return Err(format!("unknown option: {flag}")),
        };
        match args.get(i + 1) {
            Some(v) if !v.starts_with("--") => *slot = Some(v.clone()),
            _ => return Err(format!("{flag} requires a value")),
        }
        i += 2;
    }
    Ok(o)
}
pub async fn run_memories(argv: &[String], sys: &Sys) -> CommandResult {
    run_with(argv, &sys.home, &sys.env).await
}

pub async fn run_with(argv: &[String], home: &str, env: &Env) -> CommandResult {
    let parsed = match parse_args(argv) {
        Ok(p) => p,
        Err(e) => return fail(vec![e]),
    };
    let configured = settings_path(env, home);
    let raw = std::fs::read_to_string(&configured).ok();
    let settings = parse_settings(env, raw.as_deref());
    let Some(base) = settings.url.clone() else {
        return fail(vec![format!(
            "{configured} carries no url; run `memory install <harness>` first"
        )]);
    };
    let target = match Url::parse(&base).and_then(|u| u.join("/v1/memories")) {
        Ok(t) => t,
        Err(_) => {
            return fail(vec![format!(
                "{configured} carries url {}, which is not a URL",
                JsonValue::String(base).to_json_string()
            )]);
        }
    };
    let resolution = resolve_access(&AccessRequest {
        url: base,
        client_id: settings.client_id.clone(),
        legacy_token: settings.token.clone(),
        settings_file: configured,
        timeout_ms: None,
        now_ms: None,
    })
    .await;
    let headers = match resolution {
        AccessResolution::Refused { message, .. } => return fail(vec![message]),
        AccessResolution::Token(t) => vec![("authorization".to_owned(), format!("Bearer {t}"))],
        AccessResolution::None => Vec::new(),
    };
    let mut target = target;
    {
        let mut q = target.query_pairs_mut();
        q.append_pair(
            "namespace",
            parsed.namespace.as_deref().unwrap_or(&settings.namespace),
        );
        for (k, v) in [
            ("cursor", &parsed.cursor),
            ("limit", &parsed.limit),
            ("search", &parsed.search),
        ] {
            if let Some(v) = v {
                q.append_pair(k, v);
            }
        }
    }
    memory_service::tls::install_crypto_provider();
    let fetch = match ReqwestProbeFetch::new() {
        Ok(f) => f,
        Err(e) => return fail(vec![e.message]),
    };
    let res = match probe_once(
        &fetch,
        target.as_str(),
        &ProbeRequest {
            method: None,
            headers,
            body: None,
        },
        5000,
    )
    .await
    {
        ProbeOutcome::Unreachable(m) => return fail(vec![m]),
        ProbeOutcome::Answered(r) => r,
    };
    if !res.ok {
        let detail = error_of(&res);
        return fail(vec![format!(
            "{target} refused the hook's credential (HTTP {}){}",
            res.status,
            detail.map_or_else(String::new, |d| format!(" - {d}"))
        )]);
    }
    let Some(Ok(listing)) = res.json else {
        return fail(vec![format!("{target} answered without a body")]);
    };
    let strs_of = |v: Option<&JsonValue>| -> Vec<String> {
        match v {
            Some(JsonValue::Array(a)) => a.iter().map(JsonValue::to_display_string).collect(),
            _ => Vec::new(),
        }
    };
    let field = |m: &JsonValue, k: &str| {
        m.get(k)
            .map(JsonValue::to_display_string)
            .unwrap_or_else(|| "undefined".to_owned())
    };
    let rows: Vec<String> = match listing.get("memories") {
        Some(JsonValue::Array(a)) => a
            .iter()
            .map(|m| {
                format!(
                    "{}  {}  {}",
                    field(m, "id"),
                    field(m, "namespace"),
                    field(m, "title")
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut out = vec![format!(
        "read set: {}",
        strs_of(listing.get("namespaces")).join(", ")
    )];
    if rows.is_empty() {
        out.push("no memories".to_owned());
    } else {
        out.extend(rows);
    }
    if let Some(JsonValue::String(c)) = listing.get("nextCursor")
        && !c.is_empty()
    {
        out.push(format!("next cursor: {c}"));
        out.push(
            "Pass --cursor with the same namespace and search to load the next page.".to_owned(),
        );
    }
    ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use crate::commands::test_http::serve;
    use memory_service::env_compat::env_of;

    fn home_with(url: Option<&str>) -> std::path::PathBuf {
        let h = std::env::temp_dir().join(format!("nm-mem-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(h.join(".memory"));
        if let Some(u) = url {
            let _ = std::fs::write(
                h.join(".memory/harness.json"),
                format!(r#"{{"url":"{u}","namespace":"team"}}"#),
            );
        }
        h
    }

    #[tokio::test]
    async fn argument_errors() {
        let h = home_with(None).to_string_lossy().into_owned();
        let env = Env::new();
        assert_eq!(
            run_with(&strs(&["--bogus", "x"]), &h, &env).await.err[0],
            "unknown option: --bogus"
        );
        for flag in ["--scope", "--force-owner"] {
            assert_eq!(
                run_with(&strs(&[flag, "value"]), &h, &env).await.err[0],
                format!("unknown option: {flag}")
            );
        }
        let none = run_with(&[], &h, &env).await;
        assert!(none.err[0].ends_with("carries no url; run `memory install <harness>` first"));
    }

    #[tokio::test]
    async fn lists_the_read_set_and_pages() {
        let stub = serve(|_| {
            (
                200,
                r#"{"namespaces":["team"],"memories":[{"id":"m1","namespace":"team","title":"One"}],"nextCursor":"c2"}"#.to_owned(),
            )
        })
        .await;
        let h = home_with(Some(&stub.url)).to_string_lossy().into_owned();
        let r = run_with(&strs(&["--search", "a b"]), &h, &env_of([])).await;
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert_eq!(
            r.out,
            vec![
                "read set: team".to_owned(),
                "m1  team  One".to_owned(),
                "next cursor: c2".to_owned(),
                "Pass --cursor with the same namespace and search to load the next page."
                    .to_owned(),
            ]
        );
        let req = stub.requests().remove(0);
        assert!(req.starts_with("GET /v1/memories?namespace=team&search=a+b "));
    }

    #[tokio::test]
    async fn a_refusal_and_an_empty_listing() {
        let denied = serve(|_| (403, r#"{"error":"no owner"}"#.to_owned())).await;
        let h = home_with(Some(&denied.url)).to_string_lossy().into_owned();
        let r = run_with(&[], &h, &Env::new()).await;
        assert!(r.err[0].contains("refused the hook's credential (HTTP 403) - no owner"));
        let empty = serve(|_| (200, r#"{"namespaces":["team"],"memories":[]}"#.to_owned())).await;
        let h = home_with(Some(&empty.url)).to_string_lossy().into_owned();
        let r = run_with(&[], &h, &Env::new()).await;
        assert_eq!(
            r.out,
            vec!["read set: team".to_owned(), "no memories".to_owned()]
        );
    }
}
