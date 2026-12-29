use std::time::Duration;

use serde_json::{Map, Value, json};
use url::Url;

use crate::args::{has, last_of, parse_mixed};
use crate::cloud::Bearer;
use crate::http::client as http_client;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::memory::{format_inline_value, non_empty_flag, resolve_graph};
use super::tool::{HELP, JSON_OUT, base_of, token_of};

const PLAYBOOKS_TIMEOUT: Duration = Duration::from_secs(30);

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn i64_field(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn format_ms(ms: f64) -> String {
    if (ms - ms.round()).abs() < 0.05 {
        format!("{:.0}ms", ms.round())
    } else {
        format!("{ms:.1}ms")
    }
}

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
    token: &Bearer,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = http_client()?;
    let mut req = client
        .request(method, url.clone())
        .timeout(PLAYBOOKS_TIMEOUT);
    if let Some(payload) = body {
        req = req.json(&payload);
    }
    let resp = token
        .send(req)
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

fn expand_list_short_flags(rest: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(rest.len());
    let mut after_sep = false;
    for tok in rest {
        if after_sep {
            out.push(tok.clone());
            continue;
        }
        if tok == "--" {
            after_sep = true;
            out.push(tok.clone());
        } else if tok == "-q" {
            out.push("--search".to_owned());
        } else if let Some(val) = tok.strip_prefix("-q=") {
            out.push(format!("--search={val}"));
        } else {
            out.push(tok.clone());
        }
    }
    out
}

fn parse_usize_range(raw: &str, flag: &str, min: usize, max: usize) -> Result<usize, String> {
    match raw.trim().parse::<usize>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(format!("{flag} must be an integer in [{min}, {max}]")),
    }
}

fn disabled_message(graph: &str) -> String {
    format!(
        "Structured playbooks are disabled in graph \"{graph}\"'s schema (no node type with role: composite)."
    )
}

fn format_custom_properties(props: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys.into_iter()
        .filter_map(|k| {
            props
                .get(k)
                .map(|v| format!("{k}={}", format_inline_value(v)))
        })
        .collect()
}

fn shown_lifecycle(lifecycle: &str) -> &str {
    match lifecycle {
        "stale" => "outdated",
        "dormant" => "paused",
        "superseded" => "replaced",
        other => other,
    }
}

fn format_playbook_list(graph: &str, doc: &Value) -> Vec<String> {
    let enabled = doc.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    if !enabled {
        return vec![disabled_message(graph)];
    }
    let playbooks = doc
        .get("playbooks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let summary = doc.get("summary");
    let total = summary.map_or(playbooks.len() as u64, |s| u64_field(s, "total"));
    let active = summary.map_or(0, |s| u64_field(s, "active"));
    let stale = summary.map_or(0, |s| u64_field(s, "stale"));
    let dormant = summary.map_or(0, |s| u64_field(s, "dormant"));
    let total_runs = summary.map_or(0, |s| i64_field(s, "totalRuns"));

    if playbooks.is_empty() {
        return vec![format!("No playbooks found in graph \"{graph}\".")];
    }

    let mut lines = vec![format!(
        "Playbooks in {graph} (total: {total}, active: {active}, outdated: {stale}, paused: {dormant}, runs: {total_runs}):"
    )];
    for pb in &playbooks {
        let id = str_field(pb, "id").unwrap_or("unknown");
        let node_type = str_field(pb, "nodeType").unwrap_or("playbook");
        let name = str_field(pb, "name").unwrap_or("(unnamed)");
        let lifecycle = str_field(pb, "lifecycle").unwrap_or("active");
        let lc_badge = shown_lifecycle(lifecycle);
        let type_badge = if node_type == "playbook" {
            String::new()
        } else {
            format!(" ({node_type})")
        };
        let ws = str_field(pb, "workspace");
        let success_count = i64_field(pb, "successCount");
        let failure_count = i64_field(pb, "failureCount");
        let step_count = pb
            .get("steps")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let step_label = if step_count == 1 { "step" } else { "steps" };
        let agents: Vec<&str> = pb
            .get("agents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        let mut meta = Vec::new();
        if let Some(w) = ws {
            meta.push(format!("project: {w}"));
        }
        meta.push(format!("worked {success_count}×"));
        if failure_count > 0 {
            meta.push(format!("failed {failure_count}×"));
        }
        meta.push(format!("{step_count} {step_label}"));
        if !agents.is_empty() {
            meta.push(format!("agents: {}", agents.join(", ")));
        }

        lines.push(format!(
            "- [{lc_badge}]{type_badge} {name} (id: {id}) | {}",
            meta.join(" | ")
        ));
        if lifecycle == "stale"
            && let Some(reason) = str_field(pb, "staleReason")
        {
            lines.push(format!("    outdated: {reason}"));
        }
    }
    lines
}

#[must_use]
pub fn render_agent_format(pb: &Value) -> Vec<String> {
    let kind_upper = str_field(pb, "nodeType")
        .unwrap_or("playbook")
        .to_ascii_uppercase();
    let name = str_field(pb, "name").unwrap_or("(unnamed)");
    let lifecycle = str_field(pb, "lifecycle").unwrap_or("active");
    let success_count = i64_field(pb, "successCount");
    let status = if lifecycle == "stale" {
        "STALE".to_owned()
    } else if success_count > 0 {
        format!("VERIFIED {success_count}×")
    } else {
        "ACTIVE".to_owned()
    };
    let ws_suffix = str_field(pb, "workspace")
        .map(|ws| format!(" | workspace: {ws}"))
        .unwrap_or_default();

    let mut lines = vec![format!("[{kind_upper}: {name} | {status}{ws_suffix}]")];
    if lifecycle == "stale" {
        let reason = str_field(pb, "staleReason").unwrap_or("Marked stale");
        lines.push(format!("⚠ {reason} — verify before running"));
    }
    if let Some(intent) = str_field(pb, "intent") {
        lines.push(format!("Intent: {intent}"));
    }
    if let Some(steps) = pb.get("steps").and_then(Value::as_array) {
        for (idx, step) in steps.iter().enumerate() {
            let num = idx + 1;
            let title = str_field(step, "title").unwrap_or("Step");
            let action = str_field(step, "action").unwrap_or_default();
            if action.is_empty() {
                lines.push(format!("{num}. {title}"));
            } else {
                lines.push(format!("{num}. {title}: {action}"));
            }
            if let Some(verify) = str_field(step, "verify") {
                lines.push(format!("   verify: {verify}"));
            }
            if let Some(guards) = step.get("guards").and_then(Value::as_array) {
                for guard in guards {
                    if guard
                        .get("closed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    if let Some(content) = str_field(guard, "content") {
                        lines.push(format!("   guard: {content}"));
                    }
                }
            }
            if let Some(on_failure) = str_field(step, "onFailure") {
                lines.push(format!("   on_failure: {on_failure}"));
            }
        }
    }
    lines
}

fn format_playbook_detail(pb: &Value) -> Vec<String> {
    let id = str_field(pb, "id").unwrap_or("unknown");
    let node_type = str_field(pb, "nodeType").unwrap_or("playbook");
    let name = str_field(pb, "name").unwrap_or("(unnamed)");
    let lifecycle = str_field(pb, "lifecycle").unwrap_or("active");
    let success_count = i64_field(pb, "successCount");
    let failure_count = i64_field(pb, "failureCount");

    let mut lines = vec![
        format!("id:               {id}"),
        format!("type:             {node_type}"),
        format!("name:             {name}"),
        format!("state:            {}", shown_lifecycle(lifecycle)),
    ];
    if let Some(reason) = str_field(pb, "staleReason") {
        lines.push(format!("outdated because: {reason}"));
    }
    if let Some(intent) = str_field(pb, "intent") {
        lines.push(format!("intent:           {intent}"));
    }
    if let Some(ws) = str_field(pb, "workspace") {
        lines.push(format!("project:          {ws}"));
    }
    lines.push(format!("worked:           {success_count}×"));
    if failure_count > 0 {
        lines.push(format!("failures:         {failure_count}"));
    }
    if let Some(verified_at) = str_field(pb, "lastVerifiedAt") {
        lines.push(format!("last_verified_at: {verified_at}"));
    }
    if let Some(last_agent) = str_field(pb, "lastAgent") {
        lines.push(format!("last_agent:       {last_agent}"));
    }
    let agents: Vec<&str> = pb
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !agents.is_empty() {
        lines.push(format!("agents:           {}", agents.join(", ")));
    }
    if let Some(custom) = pb.get("customProperties").and_then(Value::as_object)
        && !custom.is_empty()
    {
        lines.push(format!(
            "properties:       {}",
            format_custom_properties(custom).join(", ")
        ));
    }
    if let Some(deps) = pb.get("dependencies").and_then(Value::as_array)
        && !deps.is_empty()
    {
        lines.push("depends_on:".to_owned());
        for dep in deps {
            let dep_id = str_field(dep, "id").unwrap_or("unknown");
            let dep_kind = str_field(dep, "type").unwrap_or("node");
            let dep_label = str_field(dep, "label").unwrap_or(dep_id);
            let closed = dep.get("closed").and_then(Value::as_bool).unwrap_or(false);
            let suffix = if closed { " [closed]" } else { "" };
            lines.push(format!(
                "  - [{dep_kind}] {dep_label} (id: {dep_id}){suffix}"
            ));
        }
    }

    let steps = pb
        .get("steps")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if steps.is_empty() {
        lines.push("steps:            (none)".to_owned());
    } else {
        lines.push(format!("steps ({}):", steps.len()));
        for (idx, step) in steps.iter().enumerate() {
            let num = idx + 1;
            let step_id = str_field(step, "id").unwrap_or("unknown");
            let step_type = str_field(step, "nodeType").unwrap_or("step");
            let title = str_field(step, "title").unwrap_or("(untitled)");
            let type_tag = if step_type == "step" {
                String::new()
            } else {
                format!(" [{step_type}]")
            };
            lines.push(format!("  {num}.{type_tag} {title} (id: {step_id})"));
            if let Some(action) = str_field(step, "action") {
                lines.push(format!("     action:     {action}"));
            }
            if let Some(verify) = str_field(step, "verify") {
                lines.push(format!("     verify:     {verify}"));
            }
            if let Some(guards) = step.get("guards").and_then(Value::as_array) {
                for guard in guards {
                    let g_kind = str_field(guard, "type").unwrap_or("guard");
                    let g_content = str_field(guard, "content").unwrap_or_default();
                    let closed = guard
                        .get("closed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let suffix = if closed { " [closed]" } else { "" };
                    if !g_content.is_empty() {
                        lines.push(format!("     guard:      [{g_kind}] {g_content}{suffix}"));
                    }
                }
            }
            if let Some(on_failure) = str_field(step, "onFailure") {
                lines.push(format!("     on_failure: {on_failure}"));
            }
            if let Some(step_deps) = step.get("dependencies").and_then(Value::as_array)
                && !step_deps.is_empty()
            {
                let rendered: Vec<String> = step_deps
                    .iter()
                    .map(|d| {
                        let lbl = str_field(d, "label")
                            .or_else(|| str_field(d, "id"))
                            .unwrap_or("unknown");
                        let closed = d.get("closed").and_then(Value::as_bool).unwrap_or(false);
                        if closed {
                            format!("{lbl} [closed]")
                        } else {
                            lbl.to_owned()
                        }
                    })
                    .collect();
                lines.push(format!("     depends_on: {}", rendered.join(", ")));
            }
            if let Some(custom) = step.get("customProperties").and_then(Value::as_object)
                && !custom.is_empty()
            {
                lines.push(format!(
                    "     properties: {}",
                    format_custom_properties(custom).join(", ")
                ));
            }
        }
    }
    lines
}

fn format_reuse(graph: &str, doc: &Value) -> Vec<String> {
    let window_days = u64_field(doc, "windowDays");
    let totals = doc.get("totals").unwrap_or(&Value::Null);
    let recalls = u64_field(totals, "recalls");
    let memories_delivered = u64_field(totals, "memoriesDelivered");
    let unique_memories = u64_field(totals, "uniqueMemoriesRecalled");
    let cross_harness = u64_field(totals, "crossHarnessReuses");
    let playbook_recalls = u64_field(totals, "playbookRecalls");
    let active_playbooks = u64_field(totals, "activePlaybooks");
    let stale_playbooks = u64_field(totals, "stalePlaybooks");
    let injections = u64_field(totals, "injections");
    let memories_injected = u64_field(totals, "memoriesInjected");
    let playbooks_injected = u64_field(totals, "playbooksInjected");
    let curated_injected = u64_field(totals, "curatedInjected");
    let repeat_pct = totals
        .get("inSessionRepeatRate")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        * 100.0;
    let tokens_p50 = u64_field(totals, "tokensInjectedP50");
    let tokens_p95 = u64_field(totals, "tokensInjectedP95");

    let mut lines = vec![
        format!("Reuse on graph {graph} (last {window_days}d):"),
        format!("  recalls:                 {recalls}"),
        format!("  memories delivered:      {memories_delivered} ({unique_memories} unique)"),
        format!("  injections:              {injections}"),
        format!(
            "  memories injected:       {memories_injected} of {memories_delivered} selected, {curated_injected} curated"
        ),
        format!("  in-session repeat rate:  {repeat_pct:.1}%"),
        format!("  tokens per injection:    p50 {tokens_p50}, p95 {tokens_p95}"),
    ];
    if let (Some(p50), Some(p95)) = (
        totals.get("recallMsP50").and_then(Value::as_f64),
        totals.get("recallMsP95").and_then(Value::as_f64),
    ) {
        lines.push(format!(
            "  recall latency:          p50 {}, p95 {}",
            format_ms(p50),
            format_ms(p95)
        ));
    }
    lines.extend([
        format!("  used by other agents:    {cross_harness}"),
        format!("  playbook recalls:        {playbook_recalls}"),
        format!("  playbooks injected:      {playbooks_injected}"),
        format!("  playbooks:               {active_playbooks} active, {stale_playbooks} outdated"),
    ]);

    if let Some(by_agent) = doc.get("byAgent").and_then(Value::as_array)
        && !by_agent.is_empty()
    {
        lines.push("by agent:".to_owned());
        for entry in by_agent {
            let agent = str_field(entry, "agent").unwrap_or("unknown");
            let a_recalls = u64_field(entry, "recalls");
            let a_mems = u64_field(entry, "memoriesDelivered");
            let a_pbs = u64_field(entry, "playbookRecalls");
            lines.push(format!(
                "  - {agent}: {a_recalls} recalls, {a_mems} memories, {a_pbs} playbooks"
            ));
        }
    }

    if let Some(flows) = doc.get("crossHarnessFlows").and_then(Value::as_array)
        && !flows.is_empty()
    {
        lines.push("from one agent to another:".to_owned());
        for flow in flows {
            let from = str_field(flow, "fromAgent").unwrap_or("unknown");
            let to = str_field(flow, "toAgent").unwrap_or("unknown");
            let count = u64_field(flow, "count");
            lines.push(format!("  - {from} -> {to}: {count}"));
        }
    }

    if let Some(transfers) = doc.get("recentTransfers").and_then(Value::as_array)
        && !transfers.is_empty()
    {
        lines.push("recent transfers:".to_owned());
        for tr in transfers {
            let at = str_field(tr, "at").unwrap_or("");
            let kind = str_field(tr, "nodeType").unwrap_or("memory");
            let label = str_field(tr, "label")
                .or_else(|| str_field(tr, "memoryId"))
                .unwrap_or("unknown");
            let from = str_field(tr, "fromAgent").unwrap_or("unknown");
            let to = str_field(tr, "toAgent").unwrap_or("unknown");
            let ws_suffix = str_field(tr, "workspace")
                .map(|w| format!(" [project: {w}]"))
                .unwrap_or_default();
            lines.push(format!(
                "  - {at} [{kind}] {label} ({from} -> {to}){ws_suffix}"
            ));
        }
    }

    let quality = doc.get("injectionQuality").unwrap_or(&Value::Null);
    let q_totals = quality.get("totals").unwrap_or(&Value::Null);
    if u64_field(q_totals, "items") > 0 {
        lines.push("injection quality:".to_owned());
        lines.push(format!(
            "  total ({} sessions): {}",
            u64_field(q_totals, "sessions"),
            format_quality(q_totals)
        ));
        for h in quality
            .get("byHarness")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lines.push(format!(
                "  - {} ({} sessions): {}",
                str_field(h, "agent").unwrap_or("unknown"),
                u64_field(h, "sessions"),
                format_quality(h)
            ));
        }
        for sess in quality
            .get("bySession")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lines.push(format!(
                "  - session {} [{}]: {}",
                str_field(sess, "sessionKey").unwrap_or("unknown"),
                str_field(sess, "agent").unwrap_or("unknown"),
                format_quality(sess)
            ));
        }
    }

    if let Some(candidates) = doc.get("retractionCandidates").and_then(Value::as_array)
        && !candidates.is_empty()
    {
        lines.push("retraction candidates (review only; not retracted):".to_owned());
        for cand in candidates {
            let id = str_field(cand, "id").unwrap_or("unknown");
            let preview = str_field(cand, "contentPreview").unwrap_or("");
            let delivered = i64_field(cand, "delivered");
            let used = i64_field(cand, "used");
            let misleading = i64_field(cand, "misleading");
            let ws_suffix = str_field(cand, "workspace")
                .map(|w| format!(" [project: {w}]"))
                .unwrap_or_default();
            lines.push(format!(
                "  - {id} (misleading {misleading}, used {used}, delivered {delivered}){ws_suffix}: {preview}"
            ));
        }
    }

    lines
}

fn format_quality(q: &Value) -> String {
    let items = u64_field(q, "items");
    let echo = u64_field(q, "echo");
    let echo_pct = if items == 0 {
        0.0
    } else {
        echo as f64 * 100.0 / items as f64
    };
    let used = u64_field(q, "used");
    let judged = u64_field(q, "judged");
    let misleading = u64_field(q, "misleading");
    let util_pct = q
        .get("utilization")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| {
            if judged == 0 {
                0.0
            } else {
                used as f64 / judged as f64
            }
        })
        * 100.0;
    let age = q.get("age").unwrap_or(&Value::Null);
    let kinds = q
        .get("kinds")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k} {}", v.as_u64().unwrap_or(0)))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let latency = match (
        q.get("recallMsP50").and_then(Value::as_f64),
        q.get("recallMsP95").and_then(Value::as_f64),
    ) {
        (Some(p50), Some(p95)) => {
            format!(", recall p50 {} p95 {}", format_ms(p50), format_ms(p95))
        }
        _ => String::new(),
    };
    format!(
        "{items} items, echo {echo} ({echo_pct:.1}%), late {}, used {used}/{judged} ({util_pct:.1}%), misleading {misleading}{latency}, age <1h {} <1d {} <7d {} <30d {} older {} unknown {}, kinds: {kinds}",
        u64_field(q, "late"),
        u64_field(age, "under1h"),
        u64_field(age, "under1d"),
        u64_field(age, "under7d"),
        u64_field(age, "under30d"),
        u64_field(age, "older"),
        u64_field(age, "unknown"),
    )
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook list --help".to_owned();
    let expanded = expand_list_short_flags(rest);
    let (pos, flags) = match parse_mixed(
        &expanded,
        &[
            "--graph",
            "--project",
            "--lifecycle",
            "--search",
            "--limit",
            "--url",
        ],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook list"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook list takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let workspace = match non_empty_flag(&flags, "--project") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let lifecycle = match non_empty_flag(&flags, "--lifecycle") {
        Ok(Some(raw)) => {
            let state = match raw.to_ascii_lowercase().as_str() {
                "active" => "active",
                "outdated" | "stale" => "stale",
                "paused" | "dormant" => "dormant",
                "all" => "all",
                _ => {
                    return CommandResult::fail(vec![
                        "--lifecycle must be one of active, outdated, paused, or all".to_owned(),
                        hint(),
                    ]);
                }
            };
            Some(state.to_owned())
        }
        Ok(None) => None,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let search = match non_empty_flag(&flags, "--search") {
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
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut query = Vec::new();
    if let Some(ws) = workspace {
        query.push(("workspace", ws));
    }
    if let Some(lc) = lifecycle {
        query.push(("lifecycle", lc));
    }
    if let Some(q) = search {
        query.push(("q", q));
    }
    if let Some(lim) = limit {
        query.push(("limit", lim.to_string()));
    }
    let url = match build_url(
        &base,
        &["v1", "internal", "graphs", &graph, "playbooks"],
        &query,
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    CommandResult::ok(format_playbook_list(&graph, &doc))
}

async fn run_show(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook show --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--graph", "--url"],
        &[JSON_OUT, "--agent-format", HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook show"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned playbook show requires <id>".to_owned(),
            hint(),
        ]);
    };
    let id = id.trim();
    if id.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook show requires a non-empty <id>".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let agent_format = flags.iter().any(|(k, _)| k == "--agent-format");

    let query = vec![("lifecycle", "all".to_owned()), ("limit", "200".to_owned())];
    let url = match build_url(
        &base,
        &["v1", "internal", "graphs", &graph, "playbooks"],
        &query,
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if !doc.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return CommandResult::fail(vec![disabled_message(&graph)]);
    }
    let found = doc
        .get("playbooks")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find(|pb| str_field(pb, "id") == Some(id)));
    let Some(pb) = found else {
        return CommandResult::fail(vec![format!(
            "playbook {id} not found in graph \"{graph}\""
        )]);
    };
    if want_json {
        let text = serde_json::to_string_pretty(pb).unwrap_or_else(|_| pb.to_string());
        return CommandResult::ok(vec![text]);
    }
    if agent_format {
        return CommandResult::ok(render_agent_format(pb));
    }
    CommandResult::ok(format_playbook_detail(pb))
}

async fn run_verify(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook worked --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--agent", "--note", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook worked"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned playbook worked requires <id>".to_owned(),
            hint(),
        ]);
    };
    let id = id.trim();
    if id.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook worked requires a non-empty <id>".to_owned(),
            hint(),
        ]);
    }
    let agent = match non_empty_flag(&flags, "--agent") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let note = match non_empty_flag(&flags, "--note") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut body = Map::new();
    body.insert("outcome".to_owned(), json!("succeeded"));
    if let Some(a) = agent {
        body.insert("agent".to_owned(), json!(a));
    }
    if let Some(n) = note {
        body.insert("note".to_owned(), json!(n));
    }

    let url = match build_url(
        &base,
        &[
            "v1",
            "internal",
            "graphs",
            &graph,
            "playbooks",
            id,
            "report",
        ],
        &[],
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(
        reqwest::Method::POST,
        url,
        &token,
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
    let pb = doc.get("playbook").unwrap_or(&Value::Null);
    let name = str_field(pb, "name").unwrap_or(id);
    let node_type = str_field(pb, "nodeType").unwrap_or("playbook");
    let lifecycle = str_field(pb, "lifecycle").unwrap_or("active");
    let verified = i64_field(pb, "successCount");
    CommandResult::ok(vec![format!(
        "{node_type} \"{name}\" ({id}) worked {verified}×, state: {}",
        shown_lifecycle(lifecycle)
    )])
}

async fn run_stale(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook outdated --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--agent", "--reason", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook outdated"));
    }
    let Some(raw_id) = pos.first() else {
        return CommandResult::fail(vec![
            "superaligned playbook outdated requires <id> [reason]".to_owned(),
            hint(),
        ]);
    };
    let id = raw_id.trim();
    if id.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook outdated requires a non-empty <id>".to_owned(),
            hint(),
        ]);
    }
    let flag_reason = match non_empty_flag(&flags, "--reason") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let pos_reason = if pos.len() > 1 {
        let joined = pos[1..].join(" ").trim().to_owned();
        (!joined.is_empty()).then_some(joined)
    } else {
        None
    };
    if flag_reason.is_some() && pos_reason.is_some() {
        return CommandResult::fail(vec![
            "pass either positional [reason] or --reason, not both".to_owned(),
            hint(),
        ]);
    }
    let reason = flag_reason.or(pos_reason);
    let agent = match non_empty_flag(&flags, "--agent") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut body = Map::new();
    body.insert("outcome".to_owned(), json!("stale"));
    if let Some(a) = agent {
        body.insert("agent".to_owned(), json!(a));
    }
    if let Some(r) = &reason {
        body.insert("note".to_owned(), json!(r));
    }

    let url = match build_url(
        &base,
        &[
            "v1",
            "internal",
            "graphs",
            &graph,
            "playbooks",
            id,
            "report",
        ],
        &[],
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(
        reqwest::Method::POST,
        url,
        &token,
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
    let pb = doc.get("playbook").unwrap_or(&Value::Null);
    let name = str_field(pb, "name").unwrap_or(id);
    let node_type = str_field(pb, "nodeType").unwrap_or("playbook");
    let stale_reason = str_field(pb, "staleReason").or(reason.as_deref());
    match stale_reason {
        Some(r) => CommandResult::ok(vec![format!(
            "marked {node_type} \"{name}\" ({id}) outdated: {r}"
        )]),
        None => CommandResult::ok(vec![format!(
            "marked {node_type} \"{name}\" ({id}) outdated"
        )]),
    }
}

async fn run_remove(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook delete --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook delete"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned playbook delete requires <id>".to_owned(),
            hint(),
        ]);
    };
    let id = id.trim();
    if id.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook delete requires a non-empty <id>".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let url = match build_url(
        &base,
        &["v1", "internal", "graphs", &graph, "playbooks", id],
        &[],
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::DELETE, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    CommandResult::ok(vec![format!("removed playbook {id} from graph {graph}")])
}

pub(crate) fn format_duplicates(graph: &str, doc: &Value) -> Vec<String> {
    if !doc.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return vec![disabled_message(graph)];
    }
    let groups = doc
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if groups.is_empty() {
        return vec![format!(
            "No likely duplicate playbooks in graph \"{graph}\"."
        )];
    }
    let mut lines = vec![format!(
        "Likely duplicate playbooks in {graph} ({} groups):",
        groups.len()
    )];
    for group in &groups {
        let score = group.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        let keep = str_field(group, "keepId").unwrap_or("unknown");
        lines.push(format!("- similarity {score:.2}, keep {keep}:"));
        let members = group
            .get("playbooks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for pb in &members {
            let id = str_field(pb, "id").unwrap_or("unknown");
            let name = str_field(pb, "name").unwrap_or("(unnamed)");
            let ws = str_field(pb, "workspace").unwrap_or("-");
            lines.push(format!(
                "    {id}  {name}  [project: {ws}, worked {}×, {} steps]",
                i64_field(pb, "successCount"),
                u64_field(pb, "stepCount")
            ));
        }
        for pb in members
            .iter()
            .filter(|pb| str_field(pb, "id") != Some(keep))
        {
            if let Some(id) = str_field(pb, "id") {
                lines.push(format!("    merge: superaligned tidy --merge {keep} {id}"));
            }
        }
    }
    lines
}

pub(crate) async fn run_duplicates(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let hint = || "see superaligned tidy --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--threshold", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("tidy"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned tidy takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let mut query = Vec::new();
    if let Some(raw) = last_of(&flags, "--threshold") {
        match raw.trim().parse::<f64>() {
            Ok(t) if t > 0.0 && t <= 1.0 => query.push(("threshold", t.to_string())),
            _ => {
                return CommandResult::fail(vec![
                    "--threshold must be a number in (0, 1]".to_owned(),
                    hint(),
                ]);
            }
        }
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let url = match build_url(
        &base,
        &[
            "v1",
            "internal",
            "graphs",
            &graph,
            "playbooks",
            "duplicates",
        ],
        &query,
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if flags.iter().any(|(k, _)| k == JSON_OUT) {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    CommandResult::ok(format_duplicates(&graph, &doc))
}

pub(crate) async fn run_merge(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let hint = || "see superaligned tidy --merge --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("tidy"));
    }
    let [keep, dup] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned tidy --merge requires <keep-id> <dup-id>".to_owned(),
            hint(),
        ]);
    };
    let (keep, dup) = (keep.trim(), dup.trim());
    if keep.is_empty() || dup.is_empty() || keep == dup {
        return CommandResult::fail(vec![
            "superaligned tidy --merge requires two distinct non-empty ids".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let url = match build_url(
        &base,
        &[
            "v1",
            "internal",
            "graphs",
            &graph,
            "playbooks",
            keep,
            "merge",
        ],
        &[],
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(
        reqwest::Method::POST,
        url,
        &token,
        Some(json!({ "duplicateId": dup })),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if flags.iter().any(|(k, _)| k == JSON_OUT) {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    let pb = doc.get("playbook").cloned().unwrap_or(Value::Null);
    CommandResult::ok(vec![format!(
        "merged playbook {dup} into {keep} in graph {graph} (worked {}×, {} failures)",
        i64_field(&pb, "successCount"),
        i64_field(&pb, "failureCount")
    )])
}

async fn run_reuse(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned playbook stats --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--days", "--project", "--limit", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook stats"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook stats takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let days = match last_of(&flags, "--days") {
        Some(raw) => match parse_usize_range(raw, "--days", 1, 90) {
            Ok(n) => Some(n),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => None,
    };
    let limit = match last_of(&flags, "--limit") {
        Some(raw) => match parse_usize_range(raw, "--limit", 1, 100) {
            Ok(n) => Some(n),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => None,
    };
    let workspace = match non_empty_flag(&flags, "--project") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut query = Vec::new();
    if let Some(d) = days {
        query.push(("days", d.to_string()));
    }
    if let Some(ws) = workspace {
        query.push(("workspace", ws));
    }
    if let Some(lim) = limit {
        query.push(("limit", lim.to_string()));
    }
    let url = match build_url(
        &base,
        &["v1", "internal", "graphs", &graph, "reuse"],
        &query,
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let text = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult::ok(vec![text]);
    }
    CommandResult::ok(format_reuse(&graph, &doc))
}

const SKILL_MARKER: &str = "<!-- managed by superaligned playbooks export-skills -->";
const SKILL_NAME_MAX: usize = 64;
const SKILL_DESCRIPTION_MAX: usize = 1024;

#[must_use]
pub fn skill_slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut slug: String = out.chars().take(SKILL_NAME_MAX).collect();
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

#[must_use]
pub fn render_skill(pb: &Value) -> Option<(String, String)> {
    let id = str_field(pb, "id")?;
    let name = str_field(pb, "name")?;
    let slug = skill_slug(name);
    if slug.is_empty() {
        return None;
    }
    let intent = str_field(pb, "intent");
    let mut desc = format!(
        "{}. Use when asked to {}.",
        intent.unwrap_or(name).trim_end_matches('.'),
        name.to_lowercase()
    );
    if desc.chars().count() > SKILL_DESCRIPTION_MAX {
        desc = desc.chars().take(SKILL_DESCRIPTION_MAX).collect();
    }
    let desc_yaml = serde_json::to_string(&desc).ok()?;
    let verified = i64_field(pb, "successCount");
    let mut lines = vec![
        "---".to_owned(),
        format!("name: {slug}"),
        format!("description: {desc_yaml}"),
        "---".to_owned(),
        String::new(),
        SKILL_MARKER.to_owned(),
        String::new(),
        format!("# {name}"),
        String::new(),
    ];
    if let Some(intent) = intent {
        lines.push(intent.to_owned());
        lines.push(String::new());
    }
    let ws = str_field(pb, "workspace").map_or_else(String::new, |w| format!(" in `{w}`"));
    lines.push(format!("Verified {verified}×{ws}. Playbook id: `{id}`."));
    lines.push(String::new());
    lines.push("## Steps".to_owned());
    lines.push(String::new());
    let steps = pb.get("steps").and_then(Value::as_array);
    for (idx, step) in steps.into_iter().flatten().enumerate() {
        let title = str_field(step, "title").unwrap_or("Step");
        match str_field(step, "action") {
            Some(action) => lines.push(format!("{}. {title}: {action}", idx + 1)),
            None => lines.push(format!("{}. {title}", idx + 1)),
        }
        if let Some(verify) = str_field(step, "verify") {
            lines.push(format!("   - Verify: {verify}"));
        }
        let guards = step.get("guards").and_then(Value::as_array);
        for guard in guards.into_iter().flatten() {
            if guard.get("closed").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(content) = str_field(guard, "content") {
                lines.push(format!("   - Guard: {content}"));
            }
        }
        if let Some(on_failure) = str_field(step, "onFailure") {
            lines.push(format!("   - On failure: {on_failure}"));
        }
    }
    lines.push(String::new());
    lines.push("## Report".to_owned());
    lines.push(String::new());
    lines.push(format!(
        "When done, call `playbook_report` with id `{id}` and outcome `succeeded`, `failed`, or `recovered` (with `failed_step_id`)."
    ));
    lines.push(String::new());
    Some((slug, lines.join("\n")))
}

fn write_skills(dir: &std::path::Path, playbooks: &[Value], min_verified: i64) -> Value {
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pb in playbooks {
        let id = str_field(pb, "id").unwrap_or("unknown");
        if i64_field(pb, "successCount") < min_verified {
            continue;
        }
        let Some((slug, body)) = render_skill(pb) else {
            skipped.push(json!({ "id": id, "reason": "no usable name" }));
            continue;
        };
        if !seen.insert(slug.clone()) {
            skipped.push(json!({ "id": id, "reason": format!("duplicate skill name {slug}") }));
            continue;
        }
        let path = dir.join(&slug).join("SKILL.md");
        if let Ok(existing) = std::fs::read_to_string(&path)
            && !existing.contains(SKILL_MARKER)
        {
            skipped.push(json!({ "id": id, "reason": format!("{} is not managed by superaligned", path.display()) }));
            continue;
        }
        let res =
            std::fs::create_dir_all(dir.join(&slug)).and_then(|()| std::fs::write(&path, body));
        match res {
            Ok(()) => written.push(json!({ "id": id, "path": path.display().to_string() })),
            Err(e) => {
                skipped.push(json!({ "id": id, "reason": format!("{}: {e}", path.display()) }))
            }
        }
    }
    json!({ "dir": dir.display().to_string(), "written": written, "skipped": skipped })
}

async fn run_export_skills(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let hint = || "see superaligned playbook export --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--min-verified", "--out", "--project", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("playbook export"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned playbook export takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let min_verified = match last_of(&flags, "--min-verified") {
        Some(raw) => match parse_usize_range(raw, "--min-verified", 0, 1_000_000) {
            Ok(n) => i64::try_from(n).unwrap_or(i64::MAX),
            Err(e) => return CommandResult::fail(vec![e, hint()]),
        },
        None => 1,
    };
    let out = match non_empty_flag(&flags, "--out") {
        Ok(v) => v.unwrap_or_else(|| ".claude/skills".to_owned()),
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let dir = std::path::Path::new(&sys.cwd).join(out);
    let workspace = match non_empty_flag(&flags, "--project") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let mut query = vec![
        ("lifecycle", "active".to_owned()),
        ("limit", "200".to_owned()),
    ];
    if let Some(ws) = workspace {
        query.push(("workspace", ws));
    }
    let url = match build_url(
        &base,
        &["v1", "internal", "graphs", &graph, "playbooks"],
        &query,
    ) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let doc = match send_json_request(reqwest::Method::GET, url, &token, None).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if doc.get("enabled").and_then(Value::as_bool) == Some(false) {
        return CommandResult::ok(vec![disabled_message(&graph)]);
    }
    let playbooks = doc
        .get("playbooks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let report = write_skills(&dir, playbooks, min_verified);
    if flags.iter().any(|(k, _)| k == JSON_OUT) {
        let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string());
        return CommandResult::ok(vec![text]);
    }
    let mut lines = Vec::new();
    for w in report["written"].as_array().into_iter().flatten() {
        lines.push(format!("wrote {}", w["path"].as_str().unwrap_or_default()));
    }
    for sk in report["skipped"].as_array().into_iter().flatten() {
        lines.push(format!(
            "skipped {}: {}",
            sk["id"].as_str().unwrap_or_default(),
            sk["reason"].as_str().unwrap_or_default()
        ));
    }
    if lines.is_empty() {
        lines.push(format!(
            "no active playbook in graph {graph} worked at least {min_verified} times"
        ));
    }
    CommandResult::ok(lines)
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let Some(first) = rest.first().map(String::as_str) else {
        return run_list(&[], explicit_config, sys).await;
    };
    if first == "--help" || first == "-h" {
        return CommandResult::ok(crate::help::for_topic("playbook"));
    }
    if first.starts_with('-') {
        if has(rest, "--help") || has(rest, "-h") {
            return CommandResult::ok(crate::help::for_topic("playbook"));
        }
        return run_list(rest, explicit_config, sys).await;
    }
    let tail = &rest[1..];
    match first {
        "list" => run_list(tail, explicit_config, sys).await,
        "show" => run_show(tail, explicit_config, sys).await,
        "worked" | "verify" => run_verify(tail, explicit_config, sys).await,
        "outdated" | "stale" => run_stale(tail, explicit_config, sys).await,
        "delete" | "remove" => run_remove(tail, explicit_config, sys).await,
        "duplicates" => run_duplicates(tail, explicit_config, sys).await,
        "merge" => run_merge(tail, explicit_config, sys).await,
        "stats" | "reuse" => run_reuse(tail, explicit_config, sys).await,
        "export" | "export-skills" => run_export_skills(tail, explicit_config, sys).await,
        other => {
            let mut err = vec![format!("unknown playbook action: {other}")];
            err.extend(crate::help::for_topic("playbook"));
            CommandResult::fail(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use crate::commands::test_http;
    use crate::dispatch::main_fn;

    fn temp_sys(tag: &str, token: Option<&str>) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-playbooks-cli-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        if let Some(tok) = token {
            env.insert("SUPERALIGNED_TOKEN".to_owned(), tok.to_owned());
        }
        Sys {
            home: h.clone(),
            cwd: h,
            env,
        }
    }

    fn sample_playbook_active() -> Value {
        json!({
            "id": "pb_deploy_1",
            "nodeType": "playbook",
            "name": "Deploy Billing Migration",
            "intent": "Safely roll out PostgreSQL migrations in billing",
            "workspace": "billing",
            "lifecycle": "active",
            "staleReason": null,
            "lastVerifiedAt": "2026-12-15T12:00:00Z",
            "lastAgent": "claude-code",
            "successCount": 3,
            "failureCount": 1,
            "agents": ["claude-code", "cursor"],
            "dependencies": [
                { "id": "mem_pg", "label": "PostgreSQL 18 on port 5432", "type": "fact", "closed": false }
            ],
            "customProperties": { "owner": "payments" },
            "steps": [
                {
                    "id": "step_1",
                    "nodeType": "step",
                    "order": 1,
                    "title": "Backup Database",
                    "action": "pg_dump --format=custom billing_prod > backup.dump",
                    "verify": "ls -lh backup.dump",
                    "onFailure": "Abort deploy and inspect disk space",
                    "guards": [
                        { "id": "mem_g1", "content": "Run inside maintenance window", "type": "principle", "closed": false },
                        { "id": "mem_g2", "content": "Old retracted warning", "type": "warning", "closed": true }
                    ],
                    "dependencies": [
                        { "id": "tool_pg", "label": "pg_dump", "type": "tool", "closed": false }
                    ],
                    "customProperties": { "timeout_sec": 120 }
                },
                {
                    "id": "step_2",
                    "nodeType": "step",
                    "order": 2,
                    "title": "Run Migrations",
                    "action": "sqlx migrate run",
                    "verify": "sqlx migrate info",
                    "onFailure": null,
                    "guards": [],
                    "dependencies": [],
                    "customProperties": {}
                }
            ]
        })
    }

    fn sample_runbook_stale() -> Value {
        json!({
            "id": "rb_failover_1",
            "nodeType": "runbook",
            "name": "Failover Redis Primary",
            "intent": "Promote standby replica during outage",
            "workspace": "infra",
            "lifecycle": "stale",
            "staleReason": "Dependency changed: Redis Primary",
            "lastVerifiedAt": null,
            "lastAgent": "codex",
            "successCount": 1,
            "failureCount": 0,
            "agents": ["codex"],
            "dependencies": [],
            "customProperties": { "severity": "sev1" },
            "steps": [
                {
                    "id": "st_1",
                    "nodeType": "stage",
                    "order": 1,
                    "title": "Check Lag",
                    "action": "redis-cli info replication",
                    "verify": null,
                    "onFailure": null,
                    "guards": [],
                    "dependencies": [],
                    "customProperties": { "timeout_sec": 30 }
                }
            ]
        })
    }

    fn request_line(raw: &str) -> &str {
        raw.lines().next().unwrap_or_default()
    }

    fn request_body(raw: &str) -> Value {
        let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
        serde_json::from_str(body).unwrap_or(Value::Null)
    }

    #[test]
    fn agent_format_renders_verified_playbook_and_stale_custom_runbook() {
        let active = render_agent_format(&sample_playbook_active()).join("\n");
        assert!(
            active.contains(
                "[PLAYBOOK: Deploy Billing Migration | VERIFIED 3× | workspace: billing]"
            ),
            "{active}"
        );
        assert!(active.contains("Intent: Safely roll out PostgreSQL migrations in billing"));
        assert!(
            active
                .contains("1. Backup Database: pg_dump --format=custom billing_prod > backup.dump")
        );
        assert!(active.contains("   verify: ls -lh backup.dump"));
        assert!(active.contains("   guard: Run inside maintenance window"));
        assert!(!active.contains("Old retracted warning"), "{active}");
        assert!(active.contains("   on_failure: Abort deploy and inspect disk space"));
        assert!(active.contains("2. Run Migrations: sqlx migrate run"));

        let stale = render_agent_format(&sample_runbook_stale()).join("\n");
        assert!(
            stale.contains("[RUNBOOK: Failover Redis Primary | STALE | workspace: infra]"),
            "{stale}"
        );
        assert!(
            stale.contains("⚠ Dependency changed: Redis Primary — verify before running"),
            "{stale}"
        );
    }

    #[tokio::test]
    async fn playbooks_cli_end_to_end_list_show_verify_stale_remove_reuse_and_disabled() {
        let stub = test_http::serve(|raw| {
            let line = request_line(raw);
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or_default();
            let target = parts.next().unwrap_or_default();
            let (path, _query) = target.split_once('?').unwrap_or((target, ""));

            match (method, path) {
                ("GET", "/v1/internal/graphs/disabled_g/playbooks") => (
                    200,
                    json!({
                        "graph": "disabled_g",
                        "enabled": false,
                        "schema": null,
                        "summary": { "total": 0, "active": 0, "stale": 0, "dormant": 0, "totalRuns": 0 },
                        "playbooks": []
                    })
                    .to_string(),
                ),
                ("GET", "/v1/internal/graphs/default/playbooks") => (
                    200,
                    json!({
                        "graph": "default",
                        "enabled": true,
                        "schema": {
                            "rootTypes": ["playbook", "runbook"],
                            "itemTypes": ["step", "stage"],
                            "entryEdges": ["starts_at"],
                            "sequenceEdges": ["next"],
                            "guardEdges": ["guarded_by"],
                            "dependencyEdges": ["depends_on"],
                            "recoveryEdges": ["on_failure"]
                        },
                        "summary": { "total": 2, "active": 1, "stale": 1, "dormant": 0, "totalRuns": 5 },
                        "playbooks": [sample_playbook_active(), sample_runbook_stale()]
                    })
                    .to_string(),
                ),
                ("POST", "/v1/internal/graphs/default/playbooks/pb_deploy_1/report") => {
                    let body = request_body(raw);
                    let outcome = body["outcome"].as_str().unwrap_or("succeeded");
                    let mut pb = sample_playbook_active();
                    if outcome == "succeeded" {
                        pb["lifecycle"] = json!("active");
                        pb["successCount"] = json!(4);
                        pb["staleReason"] = Value::Null;
                    } else if outcome == "stale" {
                        pb["lifecycle"] = json!("stale");
                        pb["staleReason"] = body["note"].clone();
                    }
                    (200, json!({ "ok": true, "playbook": pb }).to_string())
                }
                ("DELETE", "/v1/internal/graphs/default/playbooks/pb_deploy_1") => (
                    200,
                    json!({ "ok": true, "id": "pb_deploy_1" }).to_string(),
                ),
                ("GET", "/v1/internal/graphs/default/reuse") => (
                    200,
                    json!({
                        "graph": "default",
                        "windowDays": 14,
                        "totals": {
                            "recalls": 12,
                            "memoriesDelivered": 28,
                            "uniqueMemoriesRecalled": 9,
                            "crossHarnessReuses": 4,
                            "playbookRecalls": 3,
                            "activePlaybooks": 1,
                            "stalePlaybooks": 1,
                            "injections": 10,
                            "memoriesInjected": 14,
                            "playbooksInjected": 2,
                            "curatedInjected": 1,
                            "inSessionRepeatRate": 0.25,
                            "tokensInjectedP50": 180,
                            "tokensInjectedP95": 540,
                            "recallMsP50": 42.0,
                            "recallMsP95": 180.0
                        },
                        "byAgent": [
                            { "agent": "cursor", "recalls": 7, "memoriesDelivered": 16, "playbookRecalls": 2 },
                            { "agent": "claude-code", "recalls": 5, "memoriesDelivered": 12, "playbookRecalls": 1 }
                        ],
                        "crossHarnessFlows": [
                            { "fromAgent": "claude-code", "toAgent": "cursor", "count": 4 }
                        ],
                        "daily": [
                            { "date": "2026-12-15", "recalls": 12, "crossHarnessReuses": 4, "playbookRecalls": 3 }
                        ],
                        "recentTransfers": [
                            {
                                "at": "2026-12-15T11:30:00Z",
                                "memoryId": "pb_deploy_1",
                                "label": "Deploy Billing Migration",
                                "nodeType": "playbook",
                                "workspace": "billing",
                                "fromAgent": "claude-code",
                                "toAgent": "cursor",
                                "actor": "alice"
                            }
                        ],
                        "injectionQuality": {
                            "totals": {
                                "sessions": 2, "items": 8, "echo": 2, "late": 1,
                                "used": 4, "judged": 8, "misleading": 1, "utilization": 0.5,
                                "recallMsP50": 42.0, "recallMsP95": 180.0,
                                "age": { "under1h": 2, "under1d": 1, "under7d": 3, "under30d": 1, "older": 0, "unknown": 1 },
                                "kinds": { "curated": 1, "fact": 4, "playbook": 1, "principle": 2 }
                            },
                            "byHarness": [
                                {
                                    "agent": "claude-code", "sessions": 2, "items": 8, "echo": 2, "late": 1,
                                    "used": 4, "judged": 8, "misleading": 1, "utilization": 0.5,
                                    "recallMsP50": 42.0, "recallMsP95": 180.0,
                                    "age": { "under1h": 2, "under1d": 1, "under7d": 3, "under30d": 1, "older": 0, "unknown": 1 },
                                    "kinds": { "curated": 1, "fact": 4, "playbook": 1, "principle": 2 }
                                }
                            ],
                            "bySession": [
                                {
                                    "sessionKey": "s-1", "agent": "claude-code", "sessions": 1, "items": 5, "echo": 2, "late": 1,
                                    "used": 3, "judged": 5, "misleading": 1, "utilization": 0.6,
                                    "recallMsP50": 35.0, "recallMsP95": 120.0,
                                    "age": { "under1h": 2, "under1d": 0, "under7d": 2, "under30d": 1, "older": 0, "unknown": 0 },
                                    "kinds": { "curated": 1, "fact": 2, "principle": 2 }
                                }
                            ]
                        },
                        "retractionCandidates": [
                            {
                                "id": "mem-stale-1",
                                "contentPreview": "Use port 5432 on legacy staging",
                                "delivered": 6,
                                "judged": 5,
                                "used": 0,
                                "misleading": 3,
                                "workspace": "billing"
                            }
                        ]
                    })
                    .to_string(),
                ),
                _ => (
                    404,
                    json!({ "error": { "code": "not_found", "message": format!("unhandled {method} {path}") } })
                        .to_string(),
                ),
            }
        })
        .await;

        let sys = temp_sys("e2e", Some("tok-pb-secret"));

        let listed = main_fn(
            &strs(&[
                "playbooks",
                "--project",
                "billing",
                "--lifecycle",
                "all",
                "-q",
                "deploy",
                "--limit",
                "20",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
        let list_out = listed.out.join("\n");
        assert!(
            list_out.contains(
                "Playbooks in default (total: 2, active: 1, outdated: 1, paused: 0, runs: 5):"
            ),
            "{list_out}"
        );
        assert!(
            list_out.contains("[active] Deploy Billing Migration (id: pb_deploy_1)"),
            "{list_out}"
        );
        assert!(list_out.contains("worked 3×"), "{list_out}");
        assert!(list_out.contains("2 steps"), "{list_out}");
        assert!(
            list_out.contains("agents: claude-code, cursor"),
            "{list_out}"
        );
        assert!(
            list_out.contains("[outdated] (runbook) Failover Redis Primary (id: rb_failover_1)"),
            "{list_out}"
        );
        assert!(
            list_out.contains("outdated: Dependency changed: Redis Primary"),
            "{list_out}"
        );

        let list_json = main_fn(
            &strs(&["playbooks", "list", "--json", "--url", &stub.url]),
            &sys,
        )
        .await;
        assert_eq!(list_json.exit_code, 0, "{:?}", list_json.err);
        let parsed_list: Value =
            serde_json::from_str(&list_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed_list["enabled"], json!(true));
        assert_eq!(parsed_list["summary"]["total"], json!(2));

        let disabled = main_fn(
            &strs(&[
                "playbooks",
                "list",
                "--graph",
                "disabled_g",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(disabled.exit_code, 0, "{:?}", disabled.err);
        assert!(
            disabled
                .out
                .join("\n")
                .contains("disabled in graph \"disabled_g\"'s schema"),
            "{:?}",
            disabled.out
        );

        let shown = main_fn(
            &strs(&["playbooks", "show", "pb_deploy_1", "--url", &stub.url]),
            &sys,
        )
        .await;
        assert_eq!(shown.exit_code, 0, "{:?}", shown.err);
        let show_out = shown.out.join("\n");
        assert!(
            show_out.contains("name:             Deploy Billing Migration"),
            "{show_out}"
        );
        assert!(
            show_out.contains("properties:       owner=payments"),
            "{show_out}"
        );
        assert!(show_out.contains("depends_on:"), "{show_out}");
        assert!(
            show_out.contains("PostgreSQL 18 on port 5432"),
            "{show_out}"
        );
        assert!(
            show_out.contains("1. Backup Database (id: step_1)"),
            "{show_out}"
        );
        assert!(
            show_out.contains("action:     pg_dump --format=custom billing_prod > backup.dump"),
            "{show_out}"
        );
        assert!(
            show_out.contains("verify:     ls -lh backup.dump"),
            "{show_out}"
        );
        assert!(
            show_out.contains("guard:      [principle] Run inside maintenance window"),
            "{show_out}"
        );
        assert!(
            show_out.contains("on_failure: Abort deploy and inspect disk space"),
            "{show_out}"
        );
        assert!(
            show_out.contains("properties: timeout_sec=120"),
            "{show_out}"
        );

        let shown_agent = main_fn(
            &strs(&[
                "playbooks",
                "show",
                "pb_deploy_1",
                "--agent-format",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(shown_agent.exit_code, 0, "{:?}", shown_agent.err);
        assert!(
            shown_agent.out.join("\n").contains(
                "[PLAYBOOK: Deploy Billing Migration | VERIFIED 3× | workspace: billing]"
            ),
            "{:?}",
            shown_agent.out
        );

        let shown_json = main_fn(
            &strs(&[
                "playbooks",
                "show",
                "pb_deploy_1",
                "--json",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(shown_json.exit_code, 0, "{:?}", shown_json.err);
        let parsed_show: Value =
            serde_json::from_str(&shown_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed_show["id"], json!("pb_deploy_1"));

        let missing = main_fn(
            &strs(&["playbooks", "show", "pb_missing", "--url", &stub.url]),
            &sys,
        )
        .await;
        assert_eq!(missing.exit_code, 1);
        assert!(
            missing.err.join("\n").contains("not found"),
            "{:?}",
            missing.err
        );

        let verified = main_fn(
            &strs(&[
                "playbooks",
                "verify",
                "pb_deploy_1",
                "--agent",
                "claude-code",
                "--note",
                "clean staging run",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(verified.exit_code, 0, "{:?}", verified.err);
        assert!(
            verified.out.join("\n").contains(
                "playbook \"Deploy Billing Migration\" (pb_deploy_1) worked 4×, state: active"
            ),
            "{:?}",
            verified.out
        );

        let staled = main_fn(
            &strs(&[
                "playbooks",
                "stale",
                "pb_deploy_1",
                "Migrated",
                "to",
                "PG",
                "19",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(staled.exit_code, 0, "{:?}", staled.err);
        assert!(
            staled.out.join("\n").contains("marked playbook \"Deploy Billing Migration\" (pb_deploy_1) outdated: Migrated to PG 19"),
            "{:?}",
            staled.out
        );

        let removed = main_fn(
            &strs(&["playbooks", "remove", "pb_deploy_1", "--url", &stub.url]),
            &sys,
        )
        .await;
        assert_eq!(removed.exit_code, 0, "{:?}", removed.err);
        assert_eq!(
            removed.out,
            ["removed playbook pb_deploy_1 from graph default"]
        );

        let reuse = main_fn(
            &strs(&[
                "playbooks",
                "reuse",
                "--days",
                "14",
                "--project",
                "billing",
                "--limit",
                "10",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(reuse.exit_code, 0, "{:?}", reuse.err);
        let reuse_out = reuse.out.join("\n");
        assert!(
            reuse_out.contains("Reuse on graph default (last 14d):"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("used by other agents:    4"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("claude-code -> cursor: 4"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("memories injected:       14 of 28 selected, 1 curated"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("in-session repeat rate:  25.0%"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("tokens per injection:    p50 180, p95 540"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("recall latency:          p50 42ms, p95 180ms"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("playbooks injected:      2"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains(
                "  total (2 sessions): 8 items, echo 2 (25.0%), late 1, used 4/8 (50.0%), misleading 1, recall p50 42ms p95 180ms, age <1h 2 <1d 1 <7d 3 <30d 1 older 0 unknown 1, kinds: curated 1, fact 4, playbook 1, principle 2"
            ),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("  - claude-code (2 sessions): 8 items, echo 2 (25.0%), late 1, used 4/8 (50.0%), misleading 1, recall p50 42ms p95 180ms,"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("  - session s-1 [claude-code]: 5 items, echo 2 (40.0%), late 1, used 3/5 (60.0%), misleading 1, recall p50 35ms p95 120ms,"),
            "{reuse_out}"
        );
        assert!(
            reuse_out
                .contains("Deploy Billing Migration (claude-code -> cursor) [project: billing]"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains("retraction candidates (review only; not retracted):"),
            "{reuse_out}"
        );
        assert!(
            reuse_out.contains(
                "  - mem-stale-1 (misleading 3, used 0, delivered 6) [project: billing]: Use port 5432 on legacy staging"
            ),
            "{reuse_out}"
        );

        let reuse_json = main_fn(
            &strs(&["playbooks", "reuse", "--json", "--url", &stub.url]),
            &sys,
        )
        .await;
        assert_eq!(reuse_json.exit_code, 0, "{:?}", reuse_json.err);
        let parsed_reuse: Value =
            serde_json::from_str(&reuse_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed_reuse["totals"]["crossHarnessReuses"], json!(4));
        assert_eq!(parsed_reuse["totals"]["playbooksInjected"], json!(2));
        assert_eq!(
            parsed_reuse["injectionQuality"]["bySession"][0]["echo"],
            json!(2)
        );
        assert_eq!(parsed_reuse["injectionQuality"]["totals"]["used"], json!(4));
        assert_eq!(
            parsed_reuse["injectionQuality"]["totals"]["misleading"],
            json!(1)
        );
        assert_eq!(
            parsed_reuse["injectionQuality"]["totals"]["utilization"],
            json!(0.5)
        );
        assert_eq!(
            parsed_reuse["injectionQuality"]["totals"]["recallMsP50"],
            json!(42.0)
        );
        assert_eq!(
            parsed_reuse["injectionQuality"]["totals"]["recallMsP95"],
            json!(180.0)
        );
        assert_eq!(parsed_reuse["totals"]["recallMsP50"], json!(42.0));
        assert_eq!(parsed_reuse["totals"]["recallMsP95"], json!(180.0));
        assert_eq!(parsed_reuse["totals"]["memoriesDelivered"], json!(28));
        assert_eq!(
            parsed_reuse["retractionCandidates"][0]["id"],
            json!("mem-stale-1")
        );
        assert_eq!(
            parsed_reuse["retractionCandidates"][0]["misleading"],
            json!(3)
        );

        let reqs = stub.requests();
        assert!(
            reqs.iter().all(|r| r
                .to_ascii_lowercase()
                .contains("authorization: bearer tok-pb-secret")),
            "expected bearer auth on every request"
        );
        assert!(
            request_line(&reqs[0]).contains("workspace=billing")
                && request_line(&reqs[0]).contains("lifecycle=all")
                && request_line(&reqs[0]).contains("q=deploy")
                && request_line(&reqs[0]).contains("limit=20"),
            "{}",
            request_line(&reqs[0])
        );
        let verify_req = reqs
            .iter()
            .find(|r| {
                request_line(r)
                    .starts_with("POST /v1/internal/graphs/default/playbooks/pb_deploy_1/report")
                    && request_body(r)["outcome"] == "succeeded"
            })
            .unwrap_or_else(|| panic!("missing verify request"));
        assert_eq!(request_body(verify_req)["agent"], json!("claude-code"));
        assert_eq!(request_body(verify_req)["note"], json!("clean staging run"));

        let stale_req = reqs
            .iter()
            .find(|r| {
                request_line(r)
                    .starts_with("POST /v1/internal/graphs/default/playbooks/pb_deploy_1/report")
                    && request_body(r)["outcome"] == "stale"
            })
            .unwrap_or_else(|| panic!("missing stale request"));
        assert_eq!(request_body(stale_req)["note"], json!("Migrated to PG 19"));

        assert!(
            reqs.iter().any(|r| {
                request_line(r)
                    .starts_with("DELETE /v1/internal/graphs/default/playbooks/pb_deploy_1")
            }),
            "missing delete request"
        );
        assert!(
            reqs.iter().any(|r| {
                let l = request_line(r);
                l.starts_with("GET /v1/internal/graphs/default/reuse?")
                    && l.contains("days=14")
                    && l.contains("workspace=billing")
                    && l.contains("limit=10")
            }),
            "missing reuse request with query params"
        );

        let bad_lc = main_fn(
            &strs(&["playbooks", "list", "--lifecycle", "invalid"]),
            &sys,
        )
        .await;
        assert_eq!(bad_lc.exit_code, 1);
        let bad_days = main_fn(&strs(&["playbooks", "reuse", "--days", "120"]), &sys).await;
        assert_eq!(bad_days.exit_code, 1);
        let bad_action = main_fn(&strs(&["playbooks", "bogus"]), &sys).await;
        assert_eq!(bad_action.exit_code, 1);

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn render_skill_writes_frontmatter_numbered_steps_and_report_hint() {
        let (slug, body) =
            render_skill(&sample_playbook_active()).unwrap_or_else(|| panic!("no skill"));
        assert_eq!(slug, "deploy-billing-migration");
        assert!(body.starts_with("---\nname: deploy-billing-migration\ndescription: \"Safely roll out PostgreSQL migrations in billing. Use when asked to deploy billing migration.\"\n---\n"), "{body}");
        assert!(body.contains("# Deploy Billing Migration"), "{body}");
        assert!(body.contains("Verified 3× in `billing`. Playbook id: `pb_deploy_1`."));
        assert!(body.contains(
            "1. Backup Database: pg_dump --format=custom billing_prod > backup.dump\n   - Verify: ls -lh backup.dump\n   - Guard: Run inside maintenance window\n   - On failure: Abort deploy and inspect disk space\n2. Run Migrations: sqlx migrate run\n   - Verify: sqlx migrate info\n"
        ), "{body}");
        assert!(!body.contains("Old retracted warning"));
        assert!(body.contains("call `playbook_report` with id `pb_deploy_1`"));
        assert_eq!(skill_slug("  Fix: CI / Release!! "), "fix-ci-release");
        assert_eq!(skill_slug(&"a".repeat(80)).len(), 64);
    }

    #[test]
    fn write_skills_filters_unverified_skips_duplicates_and_keeps_user_files() {
        let sys = temp_sys("skills", None);
        let dir = std::path::Path::new(&sys.home).join("skills");
        let mut dup = sample_playbook_active();
        dup["id"] = json!("pb_deploy_dup");
        let mut unverified = sample_playbook_active();
        unverified["id"] = json!("pb_new");
        unverified["name"] = json!("Brand New Flow");
        unverified["successCount"] = json!(0);
        let mut user_owned = sample_runbook_stale();
        user_owned["lifecycle"] = json!("active");
        let user_path = dir.join("failover-redis-primary").join("SKILL.md");
        std::fs::create_dir_all(user_path.parent().unwrap_or(&dir))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&user_path, "user skill").unwrap_or_else(|e| panic!("{e}"));

        let report = write_skills(
            &dir,
            &[sample_playbook_active(), dup, unverified, user_owned],
            1,
        );
        let written = report["written"].as_array().cloned().unwrap_or_default();
        assert_eq!(written.len(), 1, "{report}");
        assert_eq!(written[0]["id"], json!("pb_deploy_1"));
        let skipped = report["skipped"].as_array().cloned().unwrap_or_default();
        assert_eq!(skipped.len(), 2, "{report}");
        assert!(!dir.join("brand-new-flow").exists());
        assert_eq!(
            std::fs::read_to_string(&user_path).unwrap_or_default(),
            "user skill"
        );
        let body = std::fs::read_to_string(dir.join("deploy-billing-migration").join("SKILL.md"))
            .unwrap_or_default();
        assert!(body.contains(SKILL_MARKER));

        let again = write_skills(&dir, &[sample_playbook_active()], 1);
        assert_eq!(
            again["written"].as_array().map(Vec::len),
            Some(1),
            "{again}"
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn playbooks_cli_duplicates_and_merge() {
        let stub = test_http::serve(|raw| {
            let line = request_line(raw);
            let target = line.split_whitespace().nth(1).unwrap_or_default();
            let (path, _query) = target.split_once('?').unwrap_or((target, ""));
            match (line.split_whitespace().next().unwrap_or_default(), path) {
                ("GET", "/v1/internal/graphs/default/playbooks/duplicates") => (
                    200,
                    json!({
                        "graph": "default",
                        "enabled": true,
                        "threshold": 0.4,
                        "groups": [{
                            "score": 0.667,
                            "keepId": "pb_keep",
                            "playbooks": [
                                {"id": "pb_keep", "name": "Superaligned Desktop release (RC to production)", "workspace": "superaligned-platform", "lifecycle": "active", "successCount": 2, "failureCount": 0, "stepCount": 3},
                                {"id": "pb_dup", "name": "Desktop release", "workspace": "rhighs", "lifecycle": "active", "successCount": 0, "failureCount": 0, "stepCount": 2}
                            ]
                        }]
                    })
                    .to_string(),
                ),
                ("POST", "/v1/internal/graphs/default/playbooks/pb_keep/merge") => {
                    let body = request_body(raw);
                    assert_eq!(body["duplicateId"], json!("pb_dup"));
                    (
                        200,
                        json!({
                            "ok": true,
                            "merged": "pb_dup",
                            "playbook": {"id": "pb_keep", "successCount": 2, "failureCount": 1}
                        })
                        .to_string(),
                    )
                }
                _ => (404, json!({"error": {"message": "unhandled"}}).to_string()),
            }
        })
        .await;
        let sys = temp_sys("dups", None);

        let dups = main_fn(
            &strs(&[
                "playbooks",
                "duplicates",
                "--threshold",
                "0.4",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(dups.exit_code, 0, "{:?}", dups.err);
        let out = dups.out.join("\n");
        assert!(out.contains("similarity 0.67, keep pb_keep"), "{out}");
        assert!(
            out.contains("pb_dup  Desktop release  [project: rhighs"),
            "{out}"
        );
        assert!(
            out.contains("merge: superaligned tidy --merge pb_keep pb_dup"),
            "{out}"
        );

        let merged = main_fn(
            &strs(&[
                "playbooks",
                "merge",
                "pb_keep",
                "pb_dup",
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(merged.exit_code, 0, "{:?}", merged.err);
        assert_eq!(
            merged.out,
            vec!["merged playbook pb_dup into pb_keep in graph default (worked 2×, 1 failures)"]
        );

        let reqs = stub.requests();
        assert!(
            reqs.iter()
                .any(|r| request_line(r).contains("/playbooks/duplicates?threshold=0.4")),
            "{reqs:?}"
        );

        let same = main_fn(&strs(&["playbooks", "merge", "pb_keep", "pb_keep"]), &sys).await;
        assert_eq!(same.exit_code, 1);
        let bad = main_fn(
            &strs(&["playbooks", "duplicates", "--threshold", "1.5"]),
            &sys,
        )
        .await;
        assert_eq!(bad.exit_code, 1);

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
