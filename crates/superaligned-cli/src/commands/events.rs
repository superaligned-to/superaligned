use std::time::Duration;

use serde_json::{Map, Value, json};
use url::Url;

use crate::args::{has, last_of, parse_mixed};
use crate::http::client as http_client;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::memory::{non_empty_flag, resolve_graph};
use super::tool::{HELP, JSON_OUT, base_of, token_of};

const EVENTS_TIMEOUT: Duration = Duration::from_secs(30);

fn build_url(base_url: &str, segments: &[&str], query: &[(&str, String)]) -> Result<Url, String> {
    let mut url =
        Url::parse(base_url).map_err(|e| format!("invalid server url {base_url}: {e}"))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|()| format!("server url {base_url} cannot be a base"))?;
        path.pop_if_empty();
        for seg in segments {
            path.push(seg);
        }
    }
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(url)
}

fn format_http_error(status: reqwest::StatusCode, val: &Value) -> String {
    if let Some(msg) = val
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("HTTP {status}: {msg}");
    }
    format!("HTTP {status}: {val}")
}

async fn send_json_request(
    method: reqwest::Method,
    url: Url,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = http_client()?;
    let mut req = client.request(method, url.clone()).timeout(EVENTS_TIMEOUT);
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }
    if let Some(payload) = body {
        req = req.json(&payload);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON from {url}: {e}"))?;
    if !status.is_success() {
        return Err(format_http_error(status, &val));
    }
    Ok(val)
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn i64_field(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn parse_i64_min(raw: &str, flag: &str, min: i64) -> Result<i64, String> {
    match raw.trim().parse::<i64>() {
        Ok(n) if n >= min => Ok(n),
        _ => Err(format!("{flag} must be an integer >= {min}")),
    }
}

fn parse_usize_range(raw: &str, flag: &str, min: usize, max: usize) -> Result<usize, String> {
    match raw.trim().parse::<usize>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(format!("{flag} must be an integer in [{min}, {max}]")),
    }
}

fn resolve_token(
    flags: &[(String, String)],
    base: &str,
    sys: &Sys,
) -> Result<Option<String>, String> {
    match non_empty_flag(flags, "--token")? {
        Some(t) => Ok(Some(t)),
        None => Ok(token_of(base, sys)),
    }
}

fn format_events_list(graph: &str, doc: &Value) -> Vec<String> {
    let events = doc
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next_cursor = i64_field(doc, "nextCursor");
    if events.is_empty() {
        return vec![format!(
            "No events found in graph \"{graph}\" (nextCursor: {next_cursor})."
        )];
    }
    let mut lines = vec![format!(
        "Events in {graph} (count: {}, nextCursor: {next_cursor}):",
        events.len()
    )];
    for ev in &events {
        let id = i64_field(ev, "id");
        let at = str_field(ev, "at").unwrap_or("");
        let kind = str_field(ev, "kind").unwrap_or("unknown");
        let actor = str_field(ev, "actor").unwrap_or("unknown");
        let mut meta = vec![format!("actor: {actor}")];
        if let Some(agent) = str_field(ev, "agent") {
            meta.push(format!("agent: {agent}"));
        }
        if let Some(ws) = str_field(ev, "workspace") {
            meta.push(format!("workspace: {ws}"));
        }
        if let Some(targets) = ev.get("targets").and_then(Value::as_array) {
            let names: Vec<&str> = targets.iter().filter_map(Value::as_str).collect();
            if !names.is_empty() {
                meta.push(format!("targets: {}", names.join(", ")));
            }
        }
        lines.push(format!("- #{id} {at} [{kind}] | {}", meta.join(" | ")));
    }
    lines
}

async fn run_emit(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned events emit --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &[
            "--target",
            "--item",
            "--agent",
            "--session-key",
            "--workspace",
            "--payload",
            "--graph",
            "--url",
            "--token",
        ],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("events emit"));
    }
    let [kind] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned events emit requires <kind>".to_owned(),
            hint(),
        ]);
    };
    let kind = kind.trim();
    if kind.is_empty() {
        return CommandResult::fail(vec![
            "superaligned events emit requires a non-empty <kind>".to_owned(),
            hint(),
        ]);
    }

    let mut targets = Vec::new();
    for (k, v) in &flags {
        if k == "--target" {
            let t = v.trim();
            if t.is_empty() {
                return CommandResult::fail(vec!["--target must not be blank".to_owned(), hint()]);
            }
            targets.push(t.to_owned());
        }
    }
    let item_id = match non_empty_flag(&flags, "--item") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let agent = match non_empty_flag(&flags, "--agent") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let session_key = match non_empty_flag(&flags, "--session-key") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let workspace = match non_empty_flag(&flags, "--workspace") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let payload: Value = match last_of(&flags, "--payload") {
        None => Value::Object(Map::new()),
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return CommandResult::fail(vec![
                    "--payload must be a JSON object".to_owned(),
                    hint(),
                ]);
            }
            Err(e) => {
                return CommandResult::fail(vec![format!("invalid --payload JSON: {e}"), hint()]);
            }
        },
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = match resolve_token(&flags, &base, sys) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut body = Map::new();
    body.insert("kind".to_owned(), json!(kind));
    if !targets.is_empty() {
        body.insert("targets".to_owned(), json!(targets));
    }
    if let Some(item) = item_id {
        body.insert("itemId".to_owned(), json!(item));
    }
    if let Some(a) = agent {
        body.insert("agent".to_owned(), json!(a));
    }
    if let Some(s) = session_key {
        body.insert("sessionKey".to_owned(), json!(s));
    }
    if let Some(ws) = workspace {
        body.insert("workspace".to_owned(), json!(ws));
    }
    if payload.as_object().is_some_and(|m| !m.is_empty()) {
        body.insert("payload".to_owned(), payload);
    }

    let url = match build_url(&base, &["v1", "graphs", &graph, "events"], &[]) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(
        reqwest::Method::POST,
        url,
        token.as_deref(),
        Some(Value::Object(body)),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    let ev = doc.get("event").unwrap_or(&Value::Null);
    let id = i64_field(ev, "id");
    let ev_kind = str_field(ev, "kind").unwrap_or(kind);
    let updated = doc
        .get("updatedNodes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    CommandResult::ok(vec![format!(
        "emitted event #{id} [{ev_kind}] on graph \"{graph}\" ({updated} updated)"
    )])
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned events list --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &[
            "--after",
            "--kind",
            "--workspace",
            "--target",
            "--limit",
            "--graph",
            "--url",
            "--token",
        ],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("events list"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned events list takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let after = match last_of(&flags, "--after") {
        Some(raw) => match parse_i64_min(raw, "--after", 0) {
            Ok(n) => Some(n),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => None,
    };
    let kind = match non_empty_flag(&flags, "--kind") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let workspace = match non_empty_flag(&flags, "--workspace") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let target = match non_empty_flag(&flags, "--target") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let limit = match last_of(&flags, "--limit") {
        Some(raw) => match parse_usize_range(raw, "--limit", 1, 200) {
            Ok(n) => Some(n),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => None,
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = match resolve_token(&flags, &base, sys) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut query = Vec::new();
    if let Some(a) = after {
        query.push(("after", a.to_string()));
    }
    if let Some(k) = kind {
        query.push(("kind", k));
    }
    if let Some(ws) = workspace {
        query.push(("workspace", ws));
    }
    if let Some(t) = target {
        query.push(("target", t));
    }
    if let Some(lim) = limit {
        query.push(("limit", lim.to_string()));
    }
    let url = match build_url(&base, &["v1", "graphs", &graph, "events"], &query) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, token.as_deref(), None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    CommandResult::ok(format_events_list(&graph, &doc))
}

const USAGE_KIND: &str = "session.usage";
const USAGE_PAGE: usize = 200;
const TOKEN_KEYS: [&str; 4] = ["input", "cacheRead", "cacheWrite", "output"];

fn p50(vals: &mut [u64]) -> Option<u64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    Some(vals[(vals.len() - 1) / 2])
}

fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn latest_snapshots<'a>(events: &'a [Value], since: &str) -> Vec<(String, &'a Value)> {
    let mut latest: std::collections::BTreeMap<String, &Value> = std::collections::BTreeMap::new();
    for ev in events {
        let key = str_field(ev, "sessionKey")
            .map_or_else(|| format!("#{}", i64_field(ev, "id")), str::to_owned);
        let newer = latest
            .get(&key)
            .is_none_or(|prev| i64_field(ev, "id") >= i64_field(prev, "id"));
        if newer {
            latest.insert(key, ev);
        }
    }
    latest
        .values()
        .filter_map(|ev| {
            let p = ev.get("payload").unwrap_or(&Value::Null);
            let day: String = str_field(p, "startedAt")
                .or_else(|| str_field(ev, "at"))
                .unwrap_or("")
                .chars()
                .take(10)
                .collect();
            (day.as_str() >= since).then_some((day, p))
        })
        .collect()
}

fn harness_of(p: &Value) -> String {
    str_field(p, "harness").unwrap_or("unknown").to_owned()
}

pub(crate) fn aggregate_usage(events: &[Value], since: &str) -> Vec<Value> {
    let mut groups: std::collections::BTreeMap<(String, String), Vec<&Value>> =
        std::collections::BTreeMap::new();
    for (day, p) in latest_snapshots(events, since) {
        groups.entry((day, harness_of(p))).or_default().push(p);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|((da, ha), _), ((db, hb), _)| db.cmp(da).then_with(|| ha.cmp(hb)));
    groups
        .into_iter()
        .map(|((day, harness), ps)| {
            let mut explore: Vec<u64> = ps.iter().map(|p| u64_at(p, "explorationCalls")).collect();
            let mut ttfa: Vec<u64> = ps
                .iter()
                .filter_map(|p| p.get("timeToFirstActionMs").and_then(Value::as_u64))
                .collect();
            let sum = |k: &str| ps.iter().map(|p| u64_at(p, k)).sum::<u64>();
            let with_tokens: Vec<&Value> = ps
                .iter()
                .filter_map(|p| p.get("tokens").filter(|t| t.is_object()))
                .collect();
            let mut tokens = Map::new();
            for k in TOKEN_KEYS {
                tokens.insert(
                    k.to_owned(),
                    json!(with_tokens.iter().map(|t| u64_at(t, k)).sum::<u64>()),
                );
            }
            json!({
                "day": day,
                "harness": harness,
                "sessions": ps.len(),
                "turns": sum("turns"),
                "toolCalls": sum("toolCalls"),
                "edits": sum("edits"),
                "failedToolCalls": sum("failedToolCalls"),
                "explorationCallsP50": p50(&mut explore),
                "timeToFirstActionMsP50": p50(&mut ttfa),
                "sessionsWithTokens": with_tokens.len(),
                "tokens": tokens,
            })
        })
        .collect()
}

fn token_total(p: &Value) -> Option<u64> {
    let t = p.get("tokens").filter(|t| t.is_object())?;
    Some(TOKEN_KEYS.iter().map(|k| u64_at(t, k)).sum())
}

pub(crate) fn aggregate_holdout(events: &[Value], since: &str) -> Vec<Value> {
    let mut groups: std::collections::BTreeMap<(String, bool), Vec<&Value>> =
        std::collections::BTreeMap::new();
    for (_, p) in latest_snapshots(events, since) {
        if let Some(holdout) = p.get("holdout").and_then(Value::as_bool) {
            groups.entry((harness_of(p), !holdout)).or_default().push(p);
        }
    }
    groups
        .into_iter()
        .map(|((harness, treated), ps)| {
            let med = |k: &str| p50(&mut ps.iter().map(|p| u64_at(p, k)).collect::<Vec<_>>());
            let mut ttfa: Vec<u64> = ps
                .iter()
                .filter_map(|p| p.get("timeToFirstActionMs").and_then(Value::as_u64))
                .collect();
            let mut tokens: Vec<u64> = ps.iter().filter_map(|p| token_total(p)).collect();
            json!({
                "harness": harness,
                "arm": if treated { "treated" } else { "holdout" },
                "sessions": ps.len(),
                "toolCallsP50": med("toolCalls"),
                "explorationCallsP50": med("explorationCalls"),
                "editsP50": med("edits"),
                "failedToolCallsP50": med("failedToolCalls"),
                "sessionsWithFirstAction": ttfa.len(),
                "timeToFirstActionMsP50": p50(&mut ttfa),
                "sessionsWithTokens": tokens.len(),
                "tokensP50": p50(&mut tokens),
            })
        })
        .collect()
}

fn format_holdout(rows: &[Value]) -> Vec<String> {
    if rows.is_empty() {
        return Vec::new();
    }
    let opt = |r: &Value, k: &str| {
        r.get(k)
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_owned(), |n| n.to_string())
    };
    let mut lines = vec![
        String::new(),
        "Holdout comparison (measured; per-session medians; holdout sessions received no injected context; (n) = sessions with that value):".to_owned(),
        format!(
            "{:<14} {:<8} {:>5} {:>9} {:>8} {:>9} {:>10} {:>14} {:>16}",
            "harness",
            "arm",
            "sess",
            "tools.p50",
            "expl.p50",
            "edits.p50",
            "failed.p50",
            "ttfa.p50 (n)",
            "tokens.p50 (n)"
        ),
    ];
    for r in rows {
        let ttfa = r
            .get("timeToFirstActionMsP50")
            .and_then(Value::as_u64)
            .map_or_else(
                || "-".to_owned(),
                |ms| format!("{:.1}s", ms as f64 / 1000.0),
            );
        lines.push(format!(
            "{:<14} {:<8} {:>5} {:>9} {:>8} {:>9} {:>10} {:>14} {:>16}",
            str_field(r, "harness").unwrap_or(""),
            str_field(r, "arm").unwrap_or(""),
            u64_at(r, "sessions"),
            opt(r, "toolCallsP50"),
            opt(r, "explorationCallsP50"),
            opt(r, "editsP50"),
            opt(r, "failedToolCallsP50"),
            format!("{ttfa} ({})", u64_at(r, "sessionsWithFirstAction")),
            format!(
                "{} ({})",
                opt(r, "tokensP50"),
                u64_at(r, "sessionsWithTokens")
            ),
        ));
    }
    lines
}

fn format_usage(graph: &str, since: &str, rows: &[Value]) -> Vec<String> {
    if rows.is_empty() {
        return vec![format!(
            "No {USAGE_KIND} events in graph \"{graph}\" since {since}."
        )];
    }
    let mut lines = vec![
        format!("Session usage in {graph} since {since}:"),
        format!(
            "{:<10}  {:<14} {:>5} {:>8} {:>8} {:>6} {:>6} {:>6} {:>10} {:>12} {:>11} {:>9}",
            "day",
            "harness",
            "sess",
            "expl.p50",
            "ttfa.p50",
            "tools",
            "edits",
            "failed",
            "input",
            "cache_read",
            "cache_write",
            "output"
        ),
    ];
    for r in rows {
        let ttfa = r
            .get("timeToFirstActionMsP50")
            .and_then(Value::as_u64)
            .map_or_else(
                || "-".to_owned(),
                |ms| format!("{:.1}s", ms as f64 / 1000.0),
            );
        let expl = r
            .get("explorationCallsP50")
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_owned(), |n| n.to_string());
        let t = r.get("tokens").unwrap_or(&Value::Null);
        lines.push(format!(
            "{:<10}  {:<14} {:>5} {:>8} {:>8} {:>6} {:>6} {:>6} {:>10} {:>12} {:>11} {:>9}",
            str_field(r, "day").unwrap_or(""),
            str_field(r, "harness").unwrap_or(""),
            u64_at(r, "sessions"),
            expl,
            ttfa,
            u64_at(r, "toolCalls"),
            u64_at(r, "edits"),
            u64_at(r, "failedToolCalls"),
            u64_at(t, "input"),
            u64_at(t, "cacheRead"),
            u64_at(t, "cacheWrite"),
            u64_at(t, "output"),
        ));
    }
    lines
}

async fn run_usage(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned events usage --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--days", "--graph", "--url", "--token"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("events usage"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned events usage takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let days = match last_of(&flags, "--days") {
        Some(raw) => match parse_i64_min(raw, "--days", 1) {
            Ok(n) => n,
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => 7,
    };
    let since = (chrono::Utc::now() - chrono::Duration::days(days - 1))
        .format("%Y-%m-%d")
        .to_string();
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = match resolve_token(&flags, &base, sys) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let mut events = Vec::new();
    let mut after = 0i64;
    loop {
        let query = [
            ("after", after.to_string()),
            ("kind", USAGE_KIND.to_owned()),
            ("limit", USAGE_PAGE.to_string()),
        ];
        let url = match build_url(&base, &["v1", "graphs", &graph, "events"], &query) {
            Ok(u) => u,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let doc = match send_json_request(reqwest::Method::GET, url, token.as_deref(), None).await {
            Ok(v) => v,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let page = doc
            .get("events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let next = i64_field(&doc, "nextCursor");
        let done = page.len() < USAGE_PAGE || next <= after;
        events.extend(page);
        if done {
            break;
        }
        after = next;
    }
    let rows = aggregate_usage(&events, &since);
    let holdout = aggregate_holdout(&events, &since);
    if flags.iter().any(|(k, _)| k == JSON_OUT) {
        let doc = json!({ "graph": graph, "since": since, "rows": rows, "holdout": holdout });
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    let mut lines = format_usage(&graph, &since, &rows);
    lines.extend(format_holdout(&holdout));
    CommandResult::ok(lines)
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let Some(first) = rest.first().map(String::as_str) else {
        return run_list(&[], explicit_config, sys).await;
    };
    if first == "--help" || first == "-h" {
        return CommandResult::ok(crate::help::for_topic("events"));
    }
    if first == "help" {
        let topic = if let Some(sub) = rest.get(1) {
            format!("events {sub}")
        } else {
            "events".to_owned()
        };
        if let Some(pg) = crate::help::page(&topic) {
            return CommandResult::ok(crate::help::render_page(&pg));
        }
        return CommandResult::ok(crate::help::for_topic("events"));
    }
    let tail = &rest[1..];
    match first {
        "emit" => run_emit(tail, explicit_config, sys).await,
        "list" => run_list(tail, explicit_config, sys).await,
        "usage" => run_usage(tail, explicit_config, sys).await,
        s if s.starts_with('-') => {
            if has(rest, "--help") || has(rest, "-h") {
                return CommandResult::ok(crate::help::for_topic("events"));
            }
            run_list(rest, explicit_config, sys).await
        }
        other => CommandResult::fail(vec![
            format!("unknown events action: {other}"),
            "see superaligned events --help".to_owned(),
        ]),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::args::strs;
    use crate::commands::test_http::serve;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-events-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    #[test]
    fn usage_aggregates_latest_snapshot_per_session_by_day_and_harness() {
        let ev = |id: i64, key: &str, payload: Value| json!({"id": id, "at": "2026-12-16T10:00:00Z", "kind": "session.usage", "sessionKey": key, "payload": payload});
        let snap = |harness: &str, day: &str, explore: u64, ttfa: Option<u64>, tokens: Value| {
            json!({
                "harness": harness,
                "startedAt": format!("{day}T09:00:00+00:00"),
                "turns": 2,
                "toolCalls": 10,
                "explorationCalls": explore,
                "edits": 3,
                "failedToolCalls": 1,
                "timeToFirstActionMs": ttfa,
                "tokens": tokens,
            })
        };
        let tok = json!({"input": 10, "cacheRead": 100, "cacheWrite": 20, "output": 5});
        let events = vec![
            ev(
                1,
                "a",
                snap("claude-code", "2026-12-16", 99, Some(1), tok.clone()),
            ),
            ev(
                2,
                "b",
                snap("claude-code", "2026-12-16", 2, Some(4000), Value::Null),
            ),
            ev(
                3,
                "a",
                snap("claude-code", "2026-12-16", 6, Some(9000), tok.clone()),
            ),
            ev(
                4,
                "c",
                snap("claude-code", "2026-12-16", 10, None, tok.clone()),
            ),
            ev(
                5,
                "d",
                snap("codex", "2026-12-16", 1, Some(500), Value::Null),
            ),
            ev(
                6,
                "e",
                snap("codex", "2026-12-01", 1, Some(500), Value::Null),
            ),
            ev(7, "f", json!({"explorationCalls": 3})),
        ];
        let rows = aggregate_usage(&events, "2026-12-10");
        assert_eq!(rows.len(), 3, "{rows:?}");
        let claude = &rows[0];
        assert_eq!(claude["day"], "2026-12-16");
        assert_eq!(claude["harness"], "claude-code");
        assert_eq!(claude["sessions"], 3);
        assert_eq!(claude["explorationCallsP50"], 6);
        assert_eq!(claude["timeToFirstActionMsP50"], 4000);
        assert_eq!(claude["toolCalls"], 30);
        assert_eq!(claude["edits"], 9);
        assert_eq!(claude["sessionsWithTokens"], 2);
        assert_eq!(
            claude["tokens"],
            json!({"input": 20, "cacheRead": 200, "cacheWrite": 40, "output": 10})
        );
        assert_eq!(rows[1]["harness"], "codex");
        assert_eq!(rows[1]["sessionsWithTokens"], 0);
        assert_eq!(rows[2]["harness"], "unknown");
        let text = format_usage("default", "2026-12-10", &rows).join("\n");
        assert!(text.contains("claude-code"), "{text}");
        assert!(text.contains("4.0s"), "{text}");
        assert!(format_usage("g", "2026-12-10", &[])[0].contains("No session.usage events"));
    }

    #[test]
    fn holdout_compares_arms_per_harness_with_session_counts_and_medians() {
        let ev = |id: i64, key: &str, payload: Value| json!({"id": id, "at": "2026-12-16T10:00:00Z", "kind": "session.usage", "sessionKey": key, "payload": payload});
        let snap = |harness: &str,
                    holdout: Option<bool>,
                    tools: u64,
                    explore: u64,
                    ttfa: Option<u64>,
                    out: Option<u64>| {
            json!({
                "harness": harness,
                "holdout": holdout,
                "startedAt": "2026-12-16T09:00:00+00:00",
                "toolCalls": tools,
                "explorationCalls": explore,
                "edits": 2,
                "failedToolCalls": 1,
                "timeToFirstActionMs": ttfa,
                "tokens": out.map(|o| json!({"input": 10, "cacheRead": 100, "cacheWrite": 0, "output": o})),
            })
        };
        let events = vec![
            ev(
                1,
                "h1",
                snap("claude-code", Some(true), 1, 1, Some(1), Some(1)),
            ),
            ev(
                2,
                "h1",
                snap("claude-code", Some(true), 30, 12, Some(60_000), Some(90)),
            ),
            ev(3, "h2", snap("claude-code", Some(true), 20, 8, None, None)),
            ev(
                4,
                "t1",
                snap("claude-code", Some(false), 10, 3, Some(20_000), Some(40)),
            ),
            ev(
                5,
                "t2",
                snap("claude-code", Some(false), 14, 5, Some(30_000), Some(50)),
            ),
            ev(
                6,
                "t3",
                snap("claude-code", Some(false), 12, 4, Some(10_000), None),
            ),
            ev(
                7,
                "c1",
                snap("codex", Some(false), 9, 2, Some(5_000), Some(10)),
            ),
            ev(8, "x1", snap("claude-code", None, 99, 99, Some(1), Some(1))),
        ];
        let rows = aggregate_holdout(&events, "2026-12-10");
        assert_eq!(rows.len(), 3, "{rows:?}");
        let held = &rows[0];
        assert_eq!(held["harness"], "claude-code");
        assert_eq!(held["arm"], "holdout");
        assert_eq!(held["sessions"], 2);
        assert_eq!(held["toolCallsP50"], 20);
        assert_eq!(held["explorationCallsP50"], 8);
        assert_eq!(held["sessionsWithFirstAction"], 1);
        assert_eq!(held["timeToFirstActionMsP50"], 60_000);
        assert_eq!(held["sessionsWithTokens"], 1);
        assert_eq!(held["tokensP50"], 200);
        let treated = &rows[1];
        assert_eq!(treated["arm"], "treated");
        assert_eq!(treated["sessions"], 3);
        assert_eq!(treated["toolCallsP50"], 12);
        assert_eq!(treated["explorationCallsP50"], 4);
        assert_eq!(treated["timeToFirstActionMsP50"], 20_000);
        assert_eq!(treated["sessionsWithTokens"], 2);
        assert_eq!(treated["tokensP50"], 150);
        assert_eq!(rows[2]["harness"], "codex");
        assert_eq!(rows[2]["arm"], "treated");
        assert!(aggregate_holdout(&events[7..], "2026-12-10").is_empty());
        assert!(aggregate_holdout(&events, "2026-12-17").is_empty());
        let text = format_holdout(&rows).join("\n");
        assert!(text.contains("measured"), "{text}");
        assert!(text.contains("60.0s (1)"), "{text}");
        assert!(text.contains("200 (1)"), "{text}");
        assert!(format_holdout(&[]).is_empty());
    }

    #[tokio::test]
    async fn emit_and_list_send_expected_requests_and_render_output() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let stub = serve(move |req| {
            let line = req.lines().next().unwrap_or_default().to_owned();
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
            if let Ok(mut g) = seen_srv.lock() {
                g.push(format!("{line}|{body}"));
            }
            if line.starts_with("POST ") {
                (
                    200,
                    json!({
                        "event": {
                            "id": 7,
                            "at": "2026-12-15T12:00:00Z",
                            "kind": "style.approved",
                            "actor": "local",
                            "agent": "codex",
                            "workspace": "ui",
                            "targets": ["n_1", "n_2"],
                            "payload": {"note": "clean"}
                        },
                        "updatedNodes": ["n_1"]
                    })
                    .to_string(),
                )
            } else {
                (
                    200,
                    json!({
                        "graph": "default",
                        "events": [{
                            "id": 7,
                            "at": "2026-12-15T12:00:00Z",
                            "kind": "style.approved",
                            "actor": "local",
                            "agent": "codex",
                            "workspace": "ui",
                            "targets": ["n_1"],
                            "payload": {}
                        }],
                        "nextCursor": 7
                    })
                    .to_string(),
                )
            }
        })
        .await;

        let sys = temp_sys("emit-list");
        let emitted = run(
            &strs(&[
                "emit",
                "style.approved",
                "--target",
                "n_1",
                "--target",
                "n_2",
                "--item",
                "step_1",
                "--agent",
                "codex",
                "--workspace",
                "ui",
                "--payload",
                r#"{"note":"clean"}"#,
                "--url",
                &stub.url,
            ]),
            None,
            &sys,
        )
        .await;
        assert_eq!(emitted.exit_code, 0, "{:?}", emitted.err);
        assert!(emitted.out.join("\n").contains("event #7 [style.approved]"));

        let listed = run(
            &strs(&[
                "list",
                "--after",
                "0",
                "--kind",
                "style.approved",
                "--workspace",
                "ui",
                "--limit",
                "10",
                "--url",
                &stub.url,
            ]),
            None,
            &sys,
        )
        .await;
        assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
        let text = listed.out.join("\n");
        assert!(text.contains("nextCursor: 7"), "{text}");
        assert!(text.contains("[style.approved]"), "{text}");

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].starts_with("POST /v1/graphs/default/events "));
        assert!(calls[0].contains("\"itemId\":\"step_1\""));
        assert!(calls[1].starts_with(
            "GET /v1/graphs/default/events?after=0&kind=style.approved&workspace=ui&limit=10 "
        ));

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
