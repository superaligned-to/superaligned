use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat};
use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_service::doctor::{ProbeOutcome, ProbeRequest, ReqwestProbeFetch, error_of, probe_once};
use memory_service::sanitize::screen_content;
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

use crate::harness::settings::{parse_settings, read_text_or_legacy, settings_path};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;
use memory_service::env_compat::Env;

mod parse;

use parse::{Kind, Turn, Want};

const BATCH_TURNS: usize = 16;
const CALLS_PER_BATCH: usize = 3;
const TOKENS_PER_BATCH: usize = 10_000;
const SECS_PER_BATCH: usize = 20;
const PAGE: usize = 200;
const GUARD_MS: i64 = 3_600_000;

struct Opts {
    apply: bool,
    json: bool,
    skip_ingest_log: bool,
    claude: bool,
    codex: bool,
    since: Option<i64>,
    until: Option<i64>,
    want: Want,
    claude_dir: Option<String>,
    codex_dir: Option<String>,
    rate: usize,
    conc: usize,
}

fn instant(flag: &str, v: &str) -> Result<i64, String> {
    DateTime::parse_from_rfc3339(v)
        .map(|d| d.timestamp_millis())
        .map_err(|_| format!("{flag} must be an ISO-8601 instant"))
}

fn count(flag: &str, v: &str, max: usize) -> Result<usize, String> {
    match v.parse::<usize>() {
        Ok(n) if (1..=max).contains(&n) => Ok(n),
        _ => Err(format!("{flag} must be an integer from 1 to {max}")),
    }
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        apply: false,
        json: false,
        skip_ingest_log: false,
        claude: true,
        codex: true,
        since: None,
        until: None,
        want: Want {
            tools: false,
            replies: false,
        },
        claude_dir: None,
        codex_dir: None,
        rate: 4,
        conc: 4,
    };
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--apply" => o.apply = true,
            "--json" => o.json = true,
            "--skip-ingest-log" => o.skip_ingest_log = true,
            "--include-tools" => o.want.tools = true,
            "--include-replies" => o.want.replies = true,
            "--source" | "--since" | "--until" | "--claude-dir" | "--codex-dir" | "--rate"
            | "--concurrency" => {
                let Some(v) = args.get(i + 1).filter(|v| !v.starts_with("--")) else {
                    return Err(format!("{flag} requires a value"));
                };
                match flag {
                    "--source" => {
                        let names: Vec<&str> = v.split(',').collect();
                        if names.iter().any(|n| !matches!(*n, "claude" | "codex")) {
                            return Err("--source takes claude, codex or both".to_owned());
                        }
                        o.claude = names.contains(&"claude");
                        o.codex = names.contains(&"codex");
                    }
                    "--since" => o.since = Some(instant(flag, v)?),
                    "--until" => o.until = Some(instant(flag, v)?),
                    "--claude-dir" => o.claude_dir = Some(v.clone()),
                    "--codex-dir" => o.codex_dir = Some(v.clone()),
                    "--rate" => o.rate = count(flag, v, 100)?,
                    _ => o.conc = count(flag, v, 8)?,
                }
                i += 1;
            }
            _ => return Err(format!("unknown option: {flag}")),
        }
        i += 1;
    }
    if o.since.is_none() {
        return Err("--since <ISO instant> is required".to_owned());
    }
    Ok(o)
}

fn walk(dir: &Path, min: SystemTime, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 {
                walk(&p, min, depth - 1, out);
            }
            continue;
        }
        let fresh = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t >= min);
        if fresh && p.extension().is_some_and(|x| x == "jsonl") {
            out.push(p);
        }
    }
}

struct Item {
    src: &'static str,
    turn: Turn,
}

fn within(o: &Opts, at: &str) -> bool {
    let Ok(ms) = instant("at", at) else {
        return false;
    };
    o.since.is_none_or(|s| ms >= s) && o.until.is_none_or(|u| ms <= u)
}

fn collect(o: &Opts, home: &str) -> (Vec<Item>, BTreeMap<&'static str, usize>) {
    let min = o
        .since
        .and_then(|s| u64::try_from(s).ok())
        .map_or(SystemTime::UNIX_EPOCH, |s| {
            SystemTime::UNIX_EPOCH + Duration::from_millis(s)
        });
    let mut items = Vec::new();
    let mut skipped = BTreeMap::new();
    let sources: [(&'static str, bool, &Option<String>, &str, usize); 2] = [
        ("claude", o.claude, &o.claude_dir, ".claude/projects", 1),
        ("codex", o.codex, &o.codex_dir, ".codex/sessions", 4),
    ];
    for (src, on, dir, rel, depth) in sources {
        if !on {
            continue;
        }
        let root = dir
            .as_ref()
            .map_or_else(|| Path::new(home).join(rel), PathBuf::from);
        let mut files = Vec::new();
        walk(&root, min, depth, &mut files);
        files.sort();
        for p in files {
            let Ok(f) = File::open(&p) else {
                continue;
            };
            let r = BufReader::new(f);
            let parsed = if src == "claude" {
                parse::claude(r, o.want)
            } else {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                parse::codex(r, stem, o.want)
            };
            *skipped.entry(src).or_insert(0) += parsed.skipped;
            items.extend(
                parsed
                    .turns
                    .into_iter()
                    .filter(|t| within(o, &t.at))
                    .map(|turn| Item { src, turn }),
            );
        }
    }
    (items, skipped)
}

fn millis_iso(ms: i64) -> Option<String> {
    DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
}

async fn get(fetch: &ReqwestProbeFetch, url: &str) -> Result<JsonValue, String> {
    let res = match probe_once(
        fetch,
        url,
        &ProbeRequest {
            method: None,
            headers: Vec::new(),
            body: None,
        },
        30_000,
    )
    .await
    {
        ProbeOutcome::Unreachable(m) => return Err(m),
        ProbeOutcome::Answered(r) => r,
    };
    if !res.ok {
        let d = error_of(&res).map_or_else(String::new, |d| format!(" - {d}"));
        return Err(format!("HTTP {}{d}", res.status));
    }
    match res.json {
        Some(Ok(v)) => Ok(v),
        _ => Err("answered without a JSON body".to_owned()),
    }
}

type Seen = HashSet<(String, String, String)>;

async fn queued(fetch: &ReqwestProbeFetch, base: &Url, o: &Opts) -> Result<Seen, String> {
    let mut seen = Seen::new();
    let since = o.since.and_then(|s| millis_iso(s - GUARD_MS));
    let until = o.until.and_then(|u| millis_iso(u + GUARD_MS));
    let mut cursor: Option<String> = None;
    loop {
        let mut u = base.join("/v1/ingest-log").map_err(|e| e.to_string())?;
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("stage", "observed");
            q.append_pair("limit", &PAGE.to_string());
            if let Some(s) = &since {
                q.append_pair("since", s);
            }
            if let Some(s) = &until {
                q.append_pair("until", s);
            }
            if let Some(c) = &cursor {
                q.append_pair("cursor", c);
            }
        }
        let page = get(fetch, u.as_str())
            .await
            .map_err(|e| format!("ingest log read failed: {e}"))?;
        let field =
            |m: &JsonValue, k: &str| m.get(k).and_then(JsonValue::as_str).map(str::to_owned);
        if let Some(JsonValue::Array(a)) = page.get("items") {
            for m in a {
                if let (Some(s), Some(r), Some(h)) =
                    (field(m, "sessionKey"), field(m, "role"), field(m, "hash"))
                {
                    seen.insert((s, r, h));
                }
            }
        }
        match page.get("nextCursor").and_then(JsonValue::as_str) {
            Some(c) if !c.is_empty() => cursor = Some(c.to_owned()),
            _ => return Ok(seen),
        }
    }
}

#[derive(Default)]
struct Day {
    sessions: HashSet<String>,
    user: usize,
    reply: usize,
    tool: usize,
    screened: usize,
    queued: usize,
    send: usize,
}

struct Plan {
    days: BTreeMap<(&'static str, String), Day>,
    send: Vec<Item>,
}

fn plan(items: Vec<Item>, seen: &Seen) -> Plan {
    let mut days: BTreeMap<(&'static str, String), Day> = BTreeMap::new();
    let mut once = Seen::new();
    let mut send = Vec::new();
    for it in items {
        let t = &it.turn;
        let day = days
            .entry((it.src, t.at.chars().take(10).collect()))
            .or_default();
        day.sessions.insert(t.session.clone());
        match t.kind {
            Kind::Prompt => day.user += 1,
            Kind::Reply => day.reply += 1,
            Kind::Tool => day.tool += 1,
        }
        if !screen_content(&t.content, &[]).store {
            day.screened += 1;
            continue;
        }
        let key = (
            t.session.clone(),
            t.role.to_owned(),
            compute_hash(&t.content),
        );
        if seen.contains(&key) || !once.insert(key) {
            day.queued += 1;
            continue;
        }
        day.send += 1;
        send.push(it);
    }
    Plan { days, send }
}

fn by_session(send: Vec<Item>) -> Vec<Vec<Turn>> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<Turn>> = HashMap::new();
    for it in send {
        let s = it.turn.session.clone();
        if !groups.contains_key(&s) {
            order.push(s.clone());
        }
        groups.entry(s).or_default().push(it.turn);
    }
    let mut out: Vec<Vec<Turn>> = order.iter().filter_map(|s| groups.remove(s)).collect();
    out.sort_by(|a, b| a[0].at.cmp(&b[0].at));
    out
}

#[derive(Default)]
struct Sent {
    sent: usize,
    failed: usize,
    extracted: usize,
}

async fn post_session(
    fetch: Arc<ReqwestProbeFetch>,
    url: String,
    turns: Vec<Turn>,
    pause: Duration,
) -> Sent {
    let mut out = Sent::default();
    let n = turns.len();
    for (i, t) in turns.into_iter().enumerate() {
        let body = json!({
            "sessionKey": t.session,
            "role": t.role,
            "content": t.content,
            "observedAt": t.at,
            "flush": i + 1 == n,
        });
        let req = ProbeRequest {
            method: Some("POST".to_owned()),
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: Some(body.to_string()),
        };
        match probe_once(&*fetch, &url, &req, 300_000).await {
            ProbeOutcome::Answered(r) if r.ok => {
                out.sent += 1;
                if let Some(Ok(v)) = &r.json {
                    out.extracted += v
                        .get("extracted")
                        .and_then(JsonValue::as_f64)
                        .map_or(0, |x| x as usize);
                }
            }
            _ => {
                out.failed += n - i;
                return out;
            }
        }
        tokio::time::sleep(pause).await;
    }
    out
}

async fn send(
    fetch: &Arc<ReqwestProbeFetch>,
    base: &Url,
    groups: Vec<Vec<Turn>>,
    o: &Opts,
) -> Result<Sent, String> {
    let url = base
        .join("/v1/turns")
        .map_err(|e| e.to_string())?
        .to_string();
    let pause = Duration::from_millis((1000 * o.conc / o.rate) as u64);
    let gate = Arc::new(Semaphore::new(o.conc));
    let mut set = JoinSet::new();
    for g in groups {
        let (f, u, s) = (Arc::clone(fetch), url.clone(), Arc::clone(&gate));
        set.spawn(async move {
            let _p = s.acquire_owned().await;
            post_session(f, u, g, pause).await
        });
    }
    let mut total = Sent::default();
    while let Some(r) = set.join_next().await {
        let s = r.map_err(|e| e.to_string())?;
        total.sent += s.sent;
        total.failed += s.failed;
        total.extracted += s.extracted;
    }
    Ok(total)
}

pub async fn run_replay(argv: &[String], sys: &Sys) -> CommandResult {
    run_with(argv, &sys.home, &sys.env).await
}

async fn run_with(argv: &[String], home: &str, env: &Env) -> CommandResult {
    let o = match parse_args(argv) {
        Ok(o) => o,
        Err(e) => return fail(vec![e]),
    };
    let configured = settings_path(env, home);
    let raw = read_text_or_legacy(&configured, &|p| std::fs::read_to_string(p).ok());
    let settings = parse_settings(env, raw.as_deref());
    let Some(base) = settings.url.clone() else {
        return fail(vec![format!(
            "{configured} carries no url; run `memory install <harness>` first"
        )]);
    };
    let Ok(base) = Url::parse(&base) else {
        return fail(vec![format!(
            "{configured} carries a url that is not a URL"
        )]);
    };
    memory_service::tls::install_crypto_provider();
    let fetch = match ReqwestProbeFetch::new() {
        Ok(f) => Arc::new(f),
        Err(e) => return fail(vec![e.message]),
    };
    let (items, skipped) = collect(&o, home);
    let seen = if o.skip_ingest_log {
        Seen::new()
    } else {
        match queued(&fetch, &base, &o).await {
            Ok(s) => s,
            Err(e) => return fail(vec![e]),
        }
    };
    let Plan {
        days,
        send: to_send,
    } = plan(items, &seen);
    let n = to_send.len();
    let groups = by_session(to_send);
    let batches: usize = groups.iter().map(|g| g.len().div_ceil(BATCH_TURNS)).sum();
    let secs = (batches * SECS_PER_BATCH / o.conc).max(n / o.rate);
    let sent = if o.apply {
        match send(&fetch, &base, groups, &o).await {
            Ok(s) => Some(s),
            Err(e) => return fail(vec![e]),
        }
    } else {
        None
    };
    let total = |f: fn(&Day) -> usize| days.values().map(f).sum::<usize>();
    if o.json {
        let rows: Vec<_> = days
            .iter()
            .map(|((src, day), d)| {
                json!({
                    "source": src, "day": day, "sessions": d.sessions.len(),
                    "user": d.user, "reply": d.reply, "tool": d.tool,
                    "screened": d.screened, "queued": d.queued, "send": d.send,
                })
            })
            .collect();
        let report = json!({
            "mode": if o.apply { "apply" } else { "dry-run" },
            "days": rows,
            "skipped": skipped,
            "toSend": n,
            "estimate": {
                "batches": batches,
                "modelCalls": batches * CALLS_PER_BATCH,
                "inputTokens": batches * TOKENS_PER_BATCH,
                "seconds": secs,
            },
            "sent": sent.as_ref().map(|s| json!({
                "sent": s.sent, "failed": s.failed, "extracted": s.extracted,
            })),
        });
        return ok(vec![report.to_string()]);
    }
    let mut out = vec![format!(
        "{}  (source day: sessions user reply tool screened queued send)",
        if o.apply { "replay" } else { "dry-run" }
    )];
    for ((src, day), d) in &days {
        out.push(format!(
            "{src} {day}  sessions={} user={} reply={} tool={} screened={} queued={} send={}",
            d.sessions.len(),
            d.user,
            d.reply,
            d.tool,
            d.screened,
            d.queued,
            d.send
        ));
    }
    for (src, k) in &skipped {
        out.push(format!("{src} skipped by the parser: {k}"));
    }
    out.push(format!(
        "total  user={} reply={} tool={} screened={} queued={} send={n}",
        total(|d| d.user),
        total(|d| d.reply),
        total(|d| d.tool),
        total(|d| d.screened),
        total(|d| d.queued),
    ));
    out.push(format!(
        "estimate  batches={batches} model_calls={} input_tokens={} seconds={secs}",
        batches * CALLS_PER_BATCH,
        batches * TOKENS_PER_BATCH,
    ));
    match sent {
        Some(s) => out.push(format!(
            "sent={} failed={} extracted={}",
            s.sent, s.failed, s.extracted
        )),
        None => out.push("nothing was sent; pass --apply to replay".to_owned()),
    }
    ok(out)
}

#[cfg(test)]
mod tests;
