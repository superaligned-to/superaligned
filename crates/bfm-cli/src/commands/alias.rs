use std::time::Duration;

use bfm_core::access::GraphName;
use bfm_core::entity_alias::{
    AliasBook, AliasEntry, Stamp, Verdict, build_alias_table, normalize_entity,
};
use bfm_service::config::Config;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::store_write::now_iso;
use crate::http::{client, failure_text};
use crate::result::CommandResult;

const USAGE: &str =
    "usage: bfm alias list|remove <name> [--graph <name>] [--url <base>] [--token <t>]";
const TIMEOUT: Duration = Duration::from_secs(30);

struct ParsedArgs {
    positional: Vec<String>,
    graph: GraphName,
    url: Option<String>,
    token: Option<String>,
}

fn parse_alias_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut positional = Vec::new();
    let mut graph = GraphName::default();
    let mut url = None;
    let mut token = None;
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if !tok.starts_with("--") {
            positional.push(tok.to_owned());
            i += 1;
            continue;
        }
        let (name, val) = match tok.split_once('=') {
            Some((n, v)) => (n, v.to_owned()),
            None => match args.get(i + 1) {
                Some(v) if !v.starts_with("--") => {
                    i += 1;
                    (tok, v.clone())
                }
                _ => return Err(format!("{tok} requires a value")),
            },
        };
        if val.trim().is_empty() {
            return Err(format!("{name} requires a value"));
        }
        match name {
            "--graph" => {
                graph =
                    GraphName::parse(&val).ok_or_else(|| format!("invalid graph name: {val}"))?;
            }
            "--url" => url = Some(val),
            "--token" => token = Some(val),
            "--config" => {}
            _ => return Err(format!("unknown flag: {name}")),
        }
        i += 1;
    }
    Ok(ParsedArgs {
        positional,
        graph,
        url,
        token,
    })
}

fn base_of(cfg: &Config, given: Option<&str>) -> String {
    given.map_or_else(
        || {
            let host = match cfg.listen_address.as_str() {
                "0.0.0.0" | "::" | "" => "127.0.0.1",
                other => other,
            };
            format!("http://{host}:{}", cfg.listen_port)
        },
        |u| u.trim_end_matches('/').to_owned(),
    )
}

#[derive(Deserialize)]
struct AliasLogBody {
    entries: Vec<AliasEntry>,
}

fn error_message(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("HTTP {status}: {body}"))
}

async fn fetch_log(
    base: &str,
    token: Option<&str>,
    graph: &str,
) -> Result<Vec<AliasEntry>, String> {
    let http = client()?;
    let url = format!("{base}/v1/graphs/{graph}/aliases");
    let mut req = http.get(&url).timeout(TIMEOUT);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let res = req.send().await.map_err(|e| failure_text(&e))?;
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| failure_text(&e))?;
    if status != 200 {
        return Err(error_message(status, &body));
    }
    serde_json::from_str::<AliasLogBody>(&body)
        .map(|b| b.entries)
        .map_err(|e| format!("invalid response from {url}: {e}"))
}

async fn commit_staged(
    base: &str,
    token: Option<&str>,
    graph: &str,
    entries: &[AliasEntry],
) -> Result<(), String> {
    let http = client()?;
    let url = format!("{base}/v1/graphs/{graph}/aliases");
    let mut req = http
        .post(&url)
        .header("content-type", "application/json")
        .timeout(TIMEOUT)
        .json(&json!({ "entries": entries }));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let res = req.send().await.map_err(|e| failure_text(&e))?;
    let status = res.status().as_u16();
    let body = res.text().await.map_err(|e| failure_text(&e))?;
    if status != 200 {
        return Err(error_message(status, &body));
    }
    Ok(())
}

pub async fn run_alias(cfg: &Config, args: &[String]) -> CommandResult {
    let parsed = match parse_alias_args(args) {
        Ok(p) => p,
        Err(err) => return CommandResult::fail(vec![err, USAGE.to_owned()]),
    };
    let base = base_of(cfg, parsed.url.as_deref());
    let token = parsed.token.as_deref();
    let ns = parsed.graph.as_str();

    match parsed.positional.first().map(String::as_str) {
        Some("list") if parsed.positional.len() == 1 => list(&base, token, ns).await,
        Some("remove") if parsed.positional.len() == 2 => {
            remove(&base, token, ns, &parsed.positional[1]).await
        }
        _ => CommandResult::fail(vec![USAGE.to_owned()]),
    }
}

fn show(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<char>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

async fn list(base: &str, token: Option<&str>, ns: &str) -> CommandResult {
    let log = match fetch_log(base, token, ns).await {
        Ok(log) => log,
        Err(err) => return CommandResult::fail(vec![err]),
    };
    let table = build_alias_table(&log);
    let lines: Vec<String> = table
        .entries()
        .iter()
        .filter(|e| e.verdict == Verdict::Same)
        .filter(|e| {
            table.direct_target(&e.from).as_deref() == Some(normalize_entity(&e.to).as_str())
        })
        .map(|e| {
            format!(
                "{} -> {}\t{}\t{}",
                show(&e.from),
                show(&e.to),
                show(&e.at),
                show(e.reason.as_deref().unwrap_or(""))
            )
        })
        .collect();

    if lines.is_empty() {
        return CommandResult::ok(vec![format!("no aliases in {ns}")]);
    }

    CommandResult::ok(lines)
}

async fn remove(base: &str, token: Option<&str>, ns: &str, name: &str) -> CommandResult {
    let log = match fetch_log(base, token, ns).await {
        Ok(log) => log,
        Err(err) => return CommandResult::fail(vec![err]),
    };
    let mut book = AliasBook::new(log);
    let stamp = Stamp {
        at: now_iso(),
        batch: "cli".to_owned(),
        note: "bfm alias remove".to_owned(),
    };
    let prev = match book.remove(name, &stamp) {
        Ok(prev) => prev,
        Err(err) => return CommandResult::fail(vec![err.to_string()]),
    };

    if let Err(err) = commit_staged(base, token, ns, book.staged()).await {
        return CommandResult::fail(vec![err]);
    }

    CommandResult::ok(vec![match prev {
        Some(prev) => format!("removed {name}; restored {name} -> {prev}"),
        None => format!("removed {name}"),
    }])
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::commands::test_http::serve;
    use bfm_core::compat::Env;
    use bfm_service::config::parse_config;
    use serde_json::{Map, Value};

    fn cfg_default() -> Config {
        parse_config(&Value::Object(Map::new()), &Env::new(), "/home/x")
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn stamp(batch: &str) -> Stamp {
        Stamp {
            at: "2026-11-09T12:00:00.000Z".to_owned(),
            batch: batch.to_owned(),
            note: "n1".to_owned(),
        }
    }

    async fn mock_alias_server(
        initial: &[(&str, Vec<AliasEntry>)],
    ) -> crate::commands::test_http::Stub {
        let store: Arc<Mutex<HashMap<String, Vec<AliasEntry>>>> = Arc::new(Mutex::new(
            initial
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        ));
        serve(move |raw| {
            let mut lines = raw.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            let Some(rest) = target.strip_prefix("/v1/graphs/") else {
                return (404, json!({"error": {"message": "not found"}}).to_string());
            };
            let Some(graph) = rest.strip_suffix("/aliases") else {
                return (404, json!({"error": {"message": "not found"}}).to_string());
            };
            let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            match method {
                "GET" => {
                    let guard = store.lock().unwrap_or_else(|p| p.into_inner());
                    let entries = guard.get(graph).cloned().unwrap_or_default();
                    (200, json!({"graph": graph, "entries": entries}).to_string())
                }
                "POST" => {
                    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                    let entries: Vec<AliasEntry> =
                        serde_json::from_value(parsed["entries"].clone()).unwrap_or_default();
                    let committed = entries.len();
                    let mut guard = store.lock().unwrap_or_else(|p| p.into_inner());
                    guard
                        .entry(graph.to_owned())
                        .or_default()
                        .extend(entries.clone());
                    (
                        200,
                        json!({"graph": graph, "committed": committed, "entries": entries})
                            .to_string(),
                    )
                }
                _ => (
                    405,
                    json!({"error": {"message": "method not allowed"}}).to_string(),
                ),
            }
        })
        .await
    }

    fn seeded_entries() -> Vec<AliasEntry> {
        let mut book = AliasBook::new(Vec::new());
        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        book.staged().to_vec()
    }

    #[tokio::test]
    async fn list_shows_the_current_alias_with_its_origin() {
        let srv = mock_alias_server(&[("default", seeded_entries())]).await;
        let cfg = cfg_default();

        let res = run_alias(&cfg, &args(&["list", "--url", &srv.url])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out.len(), 1);
        assert!(
            res.out[0].starts_with("auth -> library:auth0\t"),
            "{:?}",
            res.out
        );
        assert!(res.out[0].contains("batch b2; note n1"));
    }

    #[tokio::test]
    async fn list_with_no_aliases_says_so() {
        let srv = mock_alias_server(&[]).await;
        let cfg = cfg_default();

        let res = run_alias(&cfg, &args(&["list", "--url", &srv.url])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, ["no aliases in default"]);
    }

    #[tokio::test]
    async fn remove_restores_the_previous_target() {
        let srv = mock_alias_server(&[("default", seeded_entries())]).await;
        let cfg = cfg_default();

        let res = run_alias(&cfg, &args(&["remove", "auth", "--url", &srv.url])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, ["removed auth; restored auth -> module:auth"]);

        let after = run_alias(&cfg, &args(&["list", "--url", &srv.url])).await;

        assert!(
            after.out[0].starts_with("auth -> module:auth\t"),
            "{:?}",
            after.out
        );

        let again = run_alias(&cfg, &args(&["remove", "auth", "--url", &srv.url])).await;

        assert_eq!(again.out, ["removed auth"]);
        assert_eq!(
            run_alias(&cfg, &args(&["list", "--url", &srv.url]))
                .await
                .out,
            ["no aliases in default"]
        );
    }

    #[tokio::test]
    async fn remove_ignores_aliases_outside_the_pool() {
        let srv = mock_alias_server(&[("team", seeded_entries())]).await;
        let cfg = cfg_default();

        let res = run_alias(&cfg, &args(&["remove", "auth", "--url", &srv.url])).await;

        assert_eq!(res.exit_code, 1);
        assert_eq!(res.err, ["auth is not an alias"]);

        let on_team = run_alias(
            &cfg,
            &args(&[
                "list", "--graph", "team", "--url", &srv.url, "--token", "tok",
            ]),
        )
        .await;
        assert_eq!(on_team.exit_code, 0);
        assert!(on_team.out[0].starts_with("auth -> library:auth0\t"));
        assert!(
            srv.reqs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|r| r.to_ascii_lowercase().contains("authorization: bearer tok"))
        );
    }

    #[tokio::test]
    async fn a_bad_command_prints_the_usage() {
        let cfg = cfg_default();

        assert_eq!(run_alias(&cfg, &args(&[])).await.exit_code, 1);
        assert_eq!(run_alias(&cfg, &args(&["remove"])).await.err, [USAGE]);
        assert_eq!(run_alias(&cfg, &args(&["merge"])).await.err, [USAGE]);
        assert_eq!(
            run_alias(&cfg, &args(&["list", "--graph", "Bad-Name"]))
                .await
                .exit_code,
            1
        );
    }

    #[test]
    fn control_characters_are_escaped_in_a_listing() {
        assert_eq!(show("a\u{1b}[2Jb\nc"), "a\\u{1b}[2Jb\\nc");
    }
}
