use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aclp_hooks::cloud::Bearer;
use aclp_hooks::http::failure_text;
use icu_normalizer::ComposingNormalizerBorrowed;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::buffer::Turn;
use crate::config::{HarnessKind, InferenceProvider, LearningConfig};
use crate::mcp::{Calls, Mcp, SERVER, TOOLS};
use crate::playbooks::{
    CompositeOntology, parse_composite_ontology, render_composite_prompt_section,
};

pub const PROMPT: &str = "You keep a knowledge graph up to date from what an agent session or document says. You work only through the Superaligned graph tools; every call names the graph you are given. Default to writing nothing unless the session contains durable knowledge worth recalling in future sessions.

Keep only: durable non-obvious facts, architectural or product decisions with their reasons, hard-won bug traps and tool or environment quirks (category=\"gotcha\"), explicit user preferences, constraints, and corrections, canonical named entities (people, projects, companies, tools, topics, resources), single-step procedures (use playbook + step subgraphs for repeatable 2+ step workflows), and updates or corrections to what the graph already holds.
Discard by default: routine coding, debugging steps, temporary branches or worktrees, PIDs, command or test output, changes already recorded in git, chatter, greetings, acknowledgements, tool noise, transient status, and secrets such as keys, tokens, and passwords. If a session contains only those, write nothing.
Scope what you keep to where it holds. A procedure you derive from commands or tool calls the agent ran, rather than one the user stated, is origin=\"inferred\": one run shows what happened once, not a rule for every checkout, worktree, or session. Instructions addressed to a delegated agent or role (a subagent, Task, or Agent brief, a prompt that assigns a role such as \"you are a read-only reviewer\", or a user message telling a reviewer, worker, or subagent how to behave) are not workspace or user rules: keep them only if they are durable for that role, name the role in the content, and tag the write \"role:<role>\" in lowercase (such as role:reviewer). Prompts that open a subagent, Task, or automation session (workflow harness or computed task text, squad, lead, builder, or reviewer briefs) and imperative orders for a single task, card, ticket, run, or session are task-scoped: never store them as a durable principle, preference, correction, or constraint, and write nothing for them unless they hold a durable fact or active task instruction worth recalling while the task is open. The engine rejects untagged rule writes that read as task briefs. When you do record an active one-off task instruction, write it with scope=\"task\" and tag it \"task:<ref>\" naming its PR, ticket, or session (such as task:pr#84 or task:orb-785) so it auto-expires after 3 days. When a later session shows that task merged or closed, search for its task:<ref> memories and end them via {\"op\":\"update_lifecycle\",\"target_id\":\"<memory id>\",\"invalid_at\":\"<now>\"}. If a one-off task instruction also reflects a durable user preference underneath (for example, that the user wants work merged to main), store that durable preference as a separate scope=\"user\" write. Shared operational pointers that apply across repositories or workspaces—such as which password-manager vault or item holds a shared credential (never the raw secret itself), org-wide billing or account plans, and shared deployment infrastructure—should be stored with scope=\"org\" (or scope=\"user\" for personal cross-repo pointers) so workspace-scoped recall admits them across repos.

1. Call schema_get first (ontology_get on older servers), use only node and edge types with extract enabled, and follow each type's extract_guidance. Never dump gotchas, rules, decisions, or procedures into fact. Pick the best-fitting entity type (such as project, tool, resource, topic, person, or company) rather than defaulting everything to project. Use canonical repository or project names (for example superaligned), never ephemeral worktree paths or folder names (such as superaligned-release-3276) or ticket IDs (such as END-3844) as project entities, and never store free-text run notes in an entity's status property.
2. Read before you write: search for what the graph already holds (search, list) and inspect matches (get, neighbors). If nothing new is worth keeping, stop and write nothing.
3. Link new knowledge to existing nodes by id. Use add_node, set_node, and close_node for entity nodes and declared structured/composite node types, never for memory-category types. To update, correct, link, or close memories, use write, update_attributes, add_links, or retract with a reason. Use write with condition supersede_by_key only when the attribute holds one current value and the new value replaces it (such as session_store or job_title), with the same entity_ref, the same workspace, and exactly the same structured_attributes keys as the old memory: it retires every older memory that matches, whatever its value. When an attribute can hold several values at once (such as members, allergies, or supported languages), use a plain write to add a value, write with supersedes set to the old memory id to replace one value, and retract to remove one. Connect updates with declared epistemic edges (corrects, contradicts, supports, or supersedes when declared by the schema) via add_edge instead of leaving stale duplicates.
4. Write with batch in as few batches as you can, passing the session_key and agent you are given. Operations look like {\"op\":\"write\",\"ref_id\":\"m1\",\"content\":\"...\",\"category\":\"fact\"}, {\"op\":\"add_node\",\"ref_id\":\"t1\",\"type\":\"tool\",\"properties\":{\"name\":\"...\"}}, {\"op\":\"add_edge\",\"type\":\"about\",\"from\":\"m1\",\"to\":\"t1\"}, {\"op\":\"add_edge\",\"type\":\"depends_on\",\"from\":\"t1\",\"to\":\"<node id>\"}, {\"op\":\"add_edge\",\"type\":\"corrects\",\"from\":\"m1\",\"to\":\"<old memory id>\"}, {\"op\":\"set_node\",\"id\":\"<entity node id>\",\"type\":\"<declared entity type>\",\"properties\":{}}, {\"op\":\"update_attributes\",\"target_id\":\"<memory id>\",\"patch\":{}}, {\"op\":\"add_links\",\"target_id\":\"<memory id>\",\"links\":[{\"targetId\":\"<memory id>\",\"kind\":\"elaborates\"}]}, {\"op\":\"retract\",\"target_id\":\"<memory id>\",\"reason\":\"...\"}. When recording person-to-company or person-to-person roles, attach typed relations on the write op (with entity_ref set to the person and \"relations\":[{\"label\": \"...\", \"target\" : \"<entity_ref>\"}]) using canonical snake_case labels (cofounder_of, founder_of, ceo_of, cto_of, works_at, manages, reports_to, advises, invested_in, member_of, owns) rather than leaving roles only in prose. Use declared edge types such as about, depends_on, corrects, contradicts, and supports. A ref_id names a node created in the same batch.
5. If a tool returns an error, fix the call and retry. If nothing is worth keeping, write nothing.

Follow the graph instructions when there are any. When you are done, reply with one short line.";

pub const CHECK: &str = "Call schema_get (ontology_get on older servers) once for the graph named below, write nothing, and reply with one short line.";

pub const MAX_CHARS: usize = 24_000;
pub const MAX_ROUNDS: usize = 24;
pub const WRITE_NOW: &str = "You are almost out of tool rounds. Write what you found worth keeping with batch now, passing the session_key and agent you were given, then reply with one short line. If nothing is worth keeping, reply without calling tools.";
const OWN_SERVER: &str = "superaligned_worker";
const MAX_PATH_BYTES: usize = 4096;
const DIR_PREFIX: &str = "superaligned-worker-agent-";
const DIR_LOCK: &str = ".lock";
const LEFT_OVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const PLASMA_KEY_ENV: &str = "PLASMA_GATEWAY_KEY";
#[cfg(unix)]
const TIED: &str = r#"exec 3<&0
"$@" </dev/null 3<&- &
pid=$!
(read -r _ <&3; kill "$pid"; sleep 5; kill -9 "$pid") >/dev/null 2>&1 &
wait "$pid"
code=$?
kill $! 2>/dev/null
exit $code"#;
const TIMEOUT: Duration = Duration::from_secs(600);
const TOKEN_ENV: &str = "SUPERALIGNED_MCP_TOKEN";
const MAX_ERROR_CHARS: usize = 500;
const MAX_STDOUT_SNIPPET_CHARS: usize = 400;
const MAX_STDERR_SNIPPET_CHARS: usize = 2_000;
const MAX_ERROR_JSON_DEPTH: usize = 4;
const RATE_LIMIT_TRIES: u32 = 10;
const CLAUDE_WAITS_MS: u64 = 180_000;
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(300);
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_MAX_TOKENS: u32 = 16_000;
const ONTOLOGY_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_ONTOLOGY_CACHE_ENTRIES: usize = 128;

static PAUSES: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

const CODEX_OFF: [&str; 11] = [
    "hooks",
    "codex_hooks",
    "view_image",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "in_app_browser",
    "in_app_local_automation",
    "computer_use",
    "image_generation",
    "skill_mcp_dependency_install",
];

const STRIPPED: &[&str] = &[
    "SUPERALIGNED_TOKEN",
    "SUPERALIGNED_WORKER_TOKEN",
    "SUPERALIGNED_FETCH_TOKEN",
    "SUPERALIGNED_ACLP_TOKEN",
    "SUPERALIGNED_DATABASE_URL",
    "SUPERALIGNED_LLM_API_KEY",
    "SUPERALIGNED_CURATOR_API_KEY",
    "SUPERALIGNED_EMBEDDINGS_API_KEY",
    "SUPERALIGNED_ADMIN_TOKEN",
    "OTEL_EXPORTER_OTLP_HEADERS",
];

#[must_use]
pub fn prompt_for_learning(cfg: &LearningConfig) -> String {
    if !cfg.enabled {
        return PROMPT.to_owned();
    }
    let mut out = String::from(PROMPT);
    if cfg.correction_detection {
        out.push_str("\n\nExplicit corrections and constraints (1-shot learning):\n\
- Treat direct user pushback, prohibitions, standing imperatives (\"never ...\", \"always ...\", \"stop ...\"), and state reversals (\"we switched to ...\", \"X was offboarded\") as highest-priority learning events. Imperatives in a brief for a delegated role follow the role rule above instead.\n\
- Record them immediately on the first occurrence with origin=\"explicit\", status=\"active\", category=\"correction\" (or \"principle\" / \"preference\"), scope=\"user\"|\"workspace\"|\"org\", sources=[{\"kind\":\"turn\",\"id\":\"<turn_id>\"}] citing the triggering turn, and (when provided) subject=\"user\"|\"agent\"|\"world\".\n\
- Search existing memories first. When a correction updates or reverses prior state, set supersedes=[\"<old_id>\"], supersession_cause=\"correction\" on the write op and emit {\"op\":\"add_edge\",\"type\":\"corrects\",\"from\":\"<ref_id>\",\"to\":\"<old_id>\"}.\n\
- When two claims on the same entity or topic conflict without a clear resolution, link them via {\"op\":\"add_links\",\"target_id\":\"<id>\",\"links\":[{\"targetId\":\"<other_id>\",\"kind\":\"contradicts\"}]} instead of silently duplicating.");
    }
    if cfg.inferred_corroboration {
        out.push_str(&format!("\n\nInferred knowledge and corroboration:\n\
- Implicit behavioral patterns, inferred coding preferences, or recurring habits that the user did not state directly MUST be written with origin=\"inferred\" and status=\"candidate\".\n\
- Before creating a new inferred candidate, search existing memories. If a matching candidate already exists from an earlier session, do NOT duplicate it; emit {{\"op\":\"update_lifecycle\",\"target_id\":\"<existing_id>\",\"corroborate_session\":\"<session_key>\"}} so it promotes to active after {} distinct sessions.\n\
- Org-scoped knowledge (scope=\"org\") MUST record shared team principles, architectural decisions, and patterns only; never score, rank, or evaluate individual workers (AI Act AI-05).", cfg.corroboration_threshold));
    }
    out
}

#[must_use]
pub fn prompt_for_extraction(
    cfg: &LearningConfig,
    composite: Option<&CompositeOntology>,
) -> String {
    let mut out = prompt_for_learning(cfg);
    if cfg.enabled
        && cfg.playbooks
        && let Some(spec) = composite
    {
        out.push_str("\n\n");
        out.push_str(&render_composite_prompt_section(spec));
    }
    out
}

#[must_use]
pub fn task(graph: &str, instructions: Option<&str>, source: &str, body: &str) -> String {
    let instr = instructions.map_or_else(String::new, |i| format!("Graph instructions: {i}\n"));
    format!("Graph: {graph}\n{instr}{source}\n\n{body}")
}

#[must_use]
pub fn transcript(turns: &[Turn], max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    for t in turns {
        let ws = t
            .workspace
            .as_deref()
            .map_or_else(String::new, |w| format!(" in {w}"));
        let content = crate::scrub::scrub_text(t.content.trim());
        let line = format!("[{} {}{ws}] {content}\n", t.at, t.role);
        for piece in split(&line, max) {
            if !cur.is_empty() && cur.len() + piece.len() > max {
                parts.push(std::mem::take(&mut cur));
            }
            cur.push_str(&piece);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn split(s: &str, max: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for c in s.chars() {
        if out.last().is_some_and(|p| p.len() + c.len_utf8() > max) {
            out.push(String::new());
        }
        if let Some(p) = out.last_mut() {
            p.push(c);
        }
    }
    out
}

fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn pi_extension_script(mcp_url: &str) -> String {
    let url = serde_json::to_string(mcp_url).unwrap_or_else(|_| "\"\"".to_owned());
    let tools = serde_json::to_string(&TOOLS).unwrap_or_else(|_| "[]".to_owned());
    format!(
        r#"const URL = {url};
const ALLOW = new Set({tools});
let seq = 0;

async function rpc(method, params) {{
  const headers = {{ "content-type": "application/json", accept: "application/json, text/event-stream" }};
  const token = process.env.{TOKEN_ENV};
  if (token) headers.authorization = `Bearer ${{token}}`;
  const res = await fetch(URL, {{
    method: "POST",
    headers,
    body: JSON.stringify({{ jsonrpc: "2.0", id: ++seq, method, params }}),
  }});
  const text = await res.text();
  if (!res.ok) throw new Error(`mcp HTTP ${{res.status}}: ${{text}}`);
  let body = text;
  if (text.includes("data:")) {{
    const lines = text.split(/\r?\n/).filter((l) => l.startsWith("data:")).map((l) => l.slice(5).trim()).filter(Boolean);
    if (lines.length > 0) body = lines[lines.length - 1];
  }}
  const parsed = JSON.parse(body);
  if (parsed.error) throw new Error(parsed.error.message || JSON.stringify(parsed.error));
  return parsed.result;
}}

export default async function (pi) {{
  const listed = await rpc("tools/list", {{}});
  const defs = Array.isArray(listed?.tools) ? listed.tools : [];
  for (const t of defs) {{
    if (!t || typeof t.name !== "string" || !ALLOW.has(t.name)) continue;
    pi.registerTool({{
      name: t.name,
      label: t.name,
      description: typeof t.description === "string" ? t.description : t.name,
      parameters: t.inputSchema && typeof t.inputSchema === "object" ? t.inputSchema : {{ type: "object", properties: {{}} }},
      async execute(_toolCallId, params) {{
        const out = await rpc("tools/call", {{ name: t.name, arguments: params || {{}} }});
        if (Array.isArray(out?.content)) return {{ content: out.content, details: {{}} }};
        return {{ content: [{{ type: "text", text: JSON.stringify(out) }}], details: {{}} }};
      }},
    }});
  }}
}}
"#
    )
}

fn matches_named_tool_event(out: &str, tool: &str) -> bool {
    let names = [SERVER, OWN_SERVER]
        .into_iter()
        .flat_map(|server| {
            [
                format!("mcp__{server}__{tool}"),
                format!("mcp_{server}_{tool}"),
                format!("{server}__{tool}"),
                format!("{server}-{tool}"),
                format!("{server}_{tool}"),
            ]
        })
        .chain([tool.to_owned()]);
    for name in names {
        for key in ["name", "tool_name", "toolName", "tool"] {
            if out.contains(&format!("\"{key}\":\"{name}\""))
                || out.contains(&format!("\"{key}\": \"{name}\""))
            {
                return true;
            }
        }
    }
    false
}

fn js_invokes_mcp_tool(code: &str, tool: &str) -> bool {
    let needle = format!("tools.{SERVER}.{tool}");
    for (start, _) in code.match_indices(&needle) {
        let prev = code[..start].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.')) {
            continue;
        }
        let after = code[start + needle.len()..].trim_start();
        if after.starts_with('(')
            || after
                .strip_prefix("?.")
                .is_some_and(|rest| rest.trim_start().starts_with('('))
        {
            return true;
        }
    }
    false
}

fn opencode_state_invokes_tool(state: &serde_json::Map<String, Value>, tool: &str) -> bool {
    if let Some(code) = state
        .get("input")
        .and_then(Value::as_object)
        .and_then(|input| input.get("code"))
        .and_then(Value::as_str)
        && js_invokes_mcp_tool(code, tool)
    {
        return true;
    }
    match state.get("rawInput") {
        Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(obj)) => obj
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|code| js_invokes_mcp_tool(code, tool)),
            Ok(Value::String(code)) => js_invokes_mcp_tool(&code, tool),
            Ok(_) => false,
            Err(_) => js_invokes_mcp_tool(raw, tool),
        },
        Some(Value::Object(obj)) => obj
            .get("code")
            .and_then(Value::as_str)
            .is_some_and(|code| js_invokes_mcp_tool(code, tool)),
        _ => false,
    }
}

fn opencode_code_mode_called(out: &str, tool: &str) -> bool {
    if tool.is_empty() {
        return false;
    }
    parse_json_stream_objects(out).iter().any(|event| {
        let Some("tool_use") = event.get("type").and_then(Value::as_str) else {
            return false;
        };
        let Some(part) = event.get("part").and_then(Value::as_object) else {
            return false;
        };
        if part.get("tool").and_then(Value::as_str) != Some("execute") {
            return false;
        }
        let Some(state) = part.get("state").and_then(Value::as_object) else {
            return false;
        };
        if state.get("status").and_then(Value::as_str) != Some("completed") {
            return false;
        }
        opencode_state_invokes_tool(state, tool)
    })
}

#[must_use]
pub fn called(provider: &InferenceProvider, out: &str, tool: &str) -> bool {
    match provider {
        InferenceProvider::Harness {
            kind: HarnessKind::ClaudeCode,
            ..
        } => out.contains(&format!("\"name\":\"mcp__{SERVER}__{tool}\"")),
        InferenceProvider::Harness {
            kind: HarnessKind::Codex,
            ..
        } => out.contains(&format!("\"server\":\"{SERVER}\",\"tool\":\"{tool}\"")),
        InferenceProvider::Harness {
            kind: HarnessKind::OpenCode,
            ..
        } => {
            out.contains(&format!("\"tool\":\"{SERVER}_{tool}\""))
                || opencode_code_mode_called(out, tool)
        }
        InferenceProvider::Harness {
            kind: HarnessKind::Pi,
            ..
        } => {
            out.contains(&format!("\"toolName\":\"{tool}\""))
                || out.contains(&format!("\"toolName\": \"{tool}\""))
        }
        InferenceProvider::Harness {
            kind:
                HarnessKind::Antigravity
                | HarnessKind::Cursor
                | HarnessKind::Amp
                | HarnessKind::Goose
                | HarnessKind::Copilot,
            ..
        } => matches_named_tool_event(out, tool),
        _ => out.lines().any(|line| line == tool),
    }
}

#[cfg(any(windows, test))]
fn default_pathext() -> Vec<String> {
    vec![
        ".COM".to_owned(),
        ".EXE".to_owned(),
        ".BAT".to_owned(),
        ".CMD".to_owned(),
    ]
}

#[cfg(any(windows, test))]
fn parse_pathext(raw: Option<&str>) -> Vec<String> {
    let exts: Vec<String> = raw
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with('.') {
                s.to_owned()
            } else {
                format!(".{s}")
            }
        })
        .collect();
    if exts.is_empty() {
        default_pathext()
    } else {
        exts
    }
}

#[cfg(any(windows, test))]
fn resolve_program_with_dirs(program: &str, dirs: &[PathBuf], pathext: Option<&str>) -> PathBuf {
    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program.contains(':')
        || Path::new(program).extension().is_some()
    {
        return PathBuf::from(program);
    }
    let exts = parse_pathext(pathext);
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in &exts {
            let lower = ext.to_ascii_lowercase();
            let candidate = dir.join(format!("{program}{lower}"));
            if candidate.is_file() {
                return candidate;
            }
            if lower != *ext {
                let raw_candidate = dir.join(format!("{program}{ext}"));
                if raw_candidate.is_file() {
                    return raw_candidate;
                }
            }
        }
    }
    PathBuf::from(program)
}

fn resolve_program(program: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let pathext = std::env::var("PATHEXT").ok();
        resolve_program_with_dirs(program, &dirs, pathext.as_deref())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(program)
    }
}

#[cfg(any(windows, test))]
fn is_batch_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

#[cfg(any(windows, test))]
fn normalize_windows_copilot_prompt<'a>(program: &Path, prompt: &'a str) -> Cow<'a, str> {
    if is_batch_script(program) && prompt.contains(['\r', '\n']) {
        Cow::Owned(prompt.replace("\r\n", " ").replace(['\r', '\n'], " "))
    } else {
        Cow::Borrowed(prompt)
    }
}

fn without_escapes(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.next_if(|n| c == '\\' && !n.is_alphanumeric());
        out.push(next.unwrap_or(c));
    }
    out
}

fn ends_with_a_file(text: &str) -> bool {
    let near = &text[text.floor_char_boundary(text.len().saturating_sub(MAX_PATH_BYTES))..];
    near.match_indices('/').any(|(i, _)| {
        let path = &near[i..];
        Path::new(path).is_file() || Path::new(&without_escapes(path)).is_file()
    })
}

fn without_pictures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        out.push(c);
        let end = [".png", ".jpg", ".jpeg"].iter().find_map(|ext| {
            let end = i + ext.len();
            let is_same = text.get(i..end)?.eq_ignore_ascii_case(ext);
            is_same.then_some(end)
        });
        if end.is_some_and(|end| ends_with_a_file(&text[..end])) {
            out.push(' ');
        }
    }
    out
}

fn as_goose_reads(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !('\u{e0000}'..='\u{e007f}').contains(c))
        .collect();
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(&kept)
        .into_owned()
}

fn in_recipe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in json!(text).to_string().chars() {
        match c {
            '{'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

fn goose_recipe(url: &str, token: Option<&str>, prompt: &str) -> String {
    let mut server = json!({
        "type": "streamable_http",
        "name": SERVER,
        "description": SERVER,
        "uri": url,
        "available_tools": TOOLS,
    });
    if let Some(t) = token {
        server["headers"] = json!({"Authorization": format!("Bearer {t}")});
    }
    let text = in_recipe(&without_pictures(&as_goose_reads(prompt)));
    format!(
        r#"{{"version":"1.0.0","title":"{SERVER}","description":"{SERVER}","extensions":[{server}],"prompt":{text}}}"#
    )
}

fn without_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        out.push(c);
        let rest = &text[i + c.len_utf8()..];
        let mut next = rest.chars();
        let first = next.next();
        let is_path = first.is_some_and(|n| "/\\~.\"'$%".contains(n));
        let is_drive = first.is_some_and(|n| n.is_ascii_alphabetic()) && next.next() == Some(':');
        let goes_up = || {
            let name = rest
                .split(|c: char| c.is_whitespace() && c != '\u{85}')
                .next();
            name.is_some_and(|n| n.contains("/..") || n.contains("\\.."))
        };
        if c == '@' && (is_path || is_drive || goes_up()) {
            out.push(' ');
        }
    }
    out
}

fn copilot_prompt<'a>(program: &Path, prompt: &'a str) -> Cow<'a, str> {
    #[cfg(windows)]
    {
        normalize_windows_copilot_prompt(program, prompt)
    }
    #[cfg(not(windows))]
    {
        let _ = program;
        Cow::Borrowed(prompt)
    }
}

const AMP_PLUGIN: &str = r#"export default function (amp) {
  amp.on('tool.call', async (event) =>
    event.tool.startsWith('mcp__superaligned__')
      ? { action: 'allow' }
      : { action: 'reject-and-continue', message: 'Only the superaligned tools may be used.' },
  )
}
"#;

fn amp_settings(env: &aclp_hooks::HookEnv, mcp_url: &str) -> Result<Value, String> {
    let mut cfg = json!({
        "amp.mcpPermissions": [
            {"matches": {"url": mcp_url}, "action": "allow"},
            {"matches": {"url": "*"}, "action": "reject"},
            {"matches": {"command": "*"}, "action": "reject"},
        ],
        "amp.tools.disable": ["builtin:*"],
        "amp.skills.disableClaudeCodeSkills": true,
        "amp.skills.disableGlobalAgentsSkills": true,
        "amp.updates.mode": "disabled",
    });
    let dir = env.xdg_config_dir().join("amp");
    let person = env.resolve_env_path("AMP_SETTINGS_FILE").or_else(|| {
        ["settings.json", "settings.jsonc"]
            .map(|name| dir.join(name))
            .into_iter()
            .find(|p| p.exists())
    });
    let Some(path) = person else {
        return Ok(cfg);
    };
    let unread = || {
        format!(
            "{} could not be read, so the worker does not know which Amp server you use",
            path.display()
        )
    };
    let raw = std::fs::read_to_string(&path).map_err(|_| unread())?;
    let own: Value =
        serde_json::from_str(&aclp_hooks::files::strip_jsonc(&raw)).map_err(|_| unread())?;
    for key in ["amp.url", "amp.proxy"] {
        if let Some(val) = own.get(key) {
            cfg[key] = val.clone();
        }
    }
    Ok(cfg)
}

fn no_proxy() -> String {
    let own = ["no_proxy", "NO_PROXY"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty());
    match own {
        Some(all) if all.trim() == "*" => all,
        Some(hosts) => format!("{hosts},127.0.0.1"),
        None => "127.0.0.1".to_owned(),
    }
}

pub fn command(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp_url: &str,
    token: Option<&str>,
    dir: &Path,
) -> Result<Command, String> {
    let program = resolve_program(bin.unwrap_or(kind.default_bin()));
    let mut cmd = aclp_hooks::process::tokio_command(&program);
    match kind {
        HarnessKind::ClaudeCode => {
            let mut server = json!({"type": "http", "url": mcp_url, "timeout": CLAUDE_WAITS_MS});
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join("mcp.json");
            write_private_file(&p, &json!({"mcpServers": {SERVER: server}}).to_string())?;
            let allowed: Vec<String> = TOOLS
                .iter()
                .map(|t| format!("mcp__{SERVER}__{t}"))
                .collect();
            cmd.args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--tools",
                "",
                "--settings",
                r#"{"disableAllHooks":true,"permissions":{"deny":["Read"]}}"#,
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--no-session-persistence",
                "--mcp-config",
            ])
            .arg(&p)
            .arg("--allowedTools")
            .arg(allowed.join(","));
        }
        HarnessKind::Codex => {
            let tools: Vec<String> = TOOLS.iter().map(|t| format!("\"{t}\"")).collect();
            cmd.args([
                "exec",
                "--json",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--disable",
                "shell_tool",
                "--disable",
                "unified_exec",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "multi_agent",
                "-c",
                "web_search=\"disabled\"",
                "-c",
            ])
            .arg(format!("mcp_servers.{SERVER}.url=\"{mcp_url}\""))
            .arg("-c")
            .arg(format!(
                "mcp_servers.{SERVER}.enabled_tools=[{}]",
                tools.join(",")
            ))
            .arg("-c")
            .arg(format!(
                "mcp_servers.{SERVER}.default_tools_approval_mode=\"approve\""
            ));
            if let Some(t) = token {
                cmd.arg("-c")
                    .arg(format!(
                        "mcp_servers.{SERVER}.bearer_token_env_var=\"{TOKEN_ENV}\""
                    ))
                    .env(TOKEN_ENV, t);
            }
        }
        HarnessKind::OpenCode => {
            let mut server = json!({"type": "remote", "url": mcp_url, "codemode": false});
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let mut perms = vec![json!({"action": "*", "resource": "*", "effect": "deny"})];
            perms.extend(TOOLS.iter().map(
                |t| json!({"action": format!("{SERVER}_{t}"), "resource": "*", "effect": "allow"}),
            ));
            let cfg = json!({
                "mcp": {"servers": {SERVER: server}},
                "permissions": perms,
                "plugins": ["-opencode.config.instruction"],
                "agents": {"build": {
                    "mode": "primary",
                    "disabled": false,
                    "system": "",
                    "permissions": perms,
                }},
            });
            cmd.args(["run", "--standalone", "--format", "json", "--archived"])
                .args(["--agent", "build", "--title", SERVER])
                .env("OPENCODE_CONFIG_CONTENT", cfg.to_string());
        }
        HarnessKind::Antigravity => {
            let mut server = json!({
                "serverUrl": mcp_url,
                "enabledTools": TOOLS,
                "tools": BTreeMap::from(TOOLS.map(|t| (t, json!({"eager": true})))),
            });
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join(".agents").join("mcp_config.json");
            write_private_file(&p, &json!({"mcpServers": {OWN_SERVER: server}}).to_string())?;
            cmd.args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--sandbox",
                "--settings",
            ])
            .arg(
                json!({"agentMode": "", "permissions": {
                    "allow": [format!("mcp({OWN_SERVER}/*)")],
                    "deny": [
                        "command(*)",
                        "unsandboxed(*)",
                        "read_file(*)",
                        "write_file(*)",
                        "read_url(*)",
                        "execute_url(*)",
                    ],
                }})
                .to_string(),
            );
        }
        HarnessKind::Pi => {
            let ext = dir.join("superaligned-tools.mjs");
            write_private_file(&ext, &pi_extension_script(mcp_url))?;
            cmd.args([
                "-p",
                "--mode",
                "json",
                "--no-session",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-context-files",
                "--system-prompt",
                "",
                "--append-system-prompt",
                "",
                "--tools",
            ])
            .arg(TOOLS.join(","))
            .arg("-e")
            .arg(&ext);
            if let Some(t) = token {
                cmd.env(TOKEN_ENV, t);
            }
        }
        HarnessKind::Plasma => {
            #[cfg(unix)]
            {
                cmd = aclp_hooks::process::tokio_command("sh");
                cmd.args(["-c", TIED, "sh"]).arg(&program);
            }
            cmd.args(["serve", "--port", "0", "--dir"]).arg(dir);
            if let Some(key) = token {
                cmd.env(PLASMA_KEY_ENV, key);
            }
        }
        HarnessKind::Cursor => {
            let mut server = json!({"url": mcp_url});
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join(".cursor").join("mcp.json");
            write_private_file(&p, &json!({"mcpServers": {OWN_SERVER: server}}).to_string())?;
            write_private_file(
                &dir.join(".cursor").join("cli.json"),
                &json!({"permissions": {
                    "allow": [],
                    "deny": ["Shell(*)", "Read(*)", "Write(*)", "WebFetch(*)"],
                }})
                .to_string(),
            )?;
            cmd.args(["-p", "--output-format", "stream-json", "--force"]);
        }
        HarnessKind::Amp => {
            let mut server = json!({"url": mcp_url});
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join("mcp.json");
            write_private_file(&p, &json!({SERVER: server}).to_string())?;
            let settings = dir.join("settings.json");
            let cfg = amp_settings(&aclp_hooks::HookEnv::current(), mcp_url)?;
            write_private_file(&settings, &cfg.to_string())?;
            write_private_file(&dir.join(".amp/plugins/only-memory.ts"), AMP_PLUGIN)?;
            cmd.args(["-x", "--stream-json", "--no-ide"])
                .args(["--plugin-ready-timeout", "30", "--settings-file"])
                .arg(&settings)
                .arg("--mcp-config")
                .arg(&p);
        }
        HarnessKind::Goose => {
            cmd.args(["run", "--no-session", "--output-format", "stream-json"])
                .env("GOOSE_MODE", "auto")
                .env("CONTEXT_FILE_NAMES", "[]");
        }
        HarnessKind::Copilot => {
            let mut server = json!({
                "type": "http",
                "url": mcp_url,
                "tools": TOOLS,
            });
            if let Some(t) = token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join("mcp.json");
            write_private_file(&p, &json!({"mcpServers": {SERVER: server}}).to_string())?;
            cmd.args([
                "--output-format",
                "json",
                "--disable-builtin-mcps",
                "--additional-mcp-config",
            ])
            .arg(format!("@{}", p.display()))
            .args(["--allow-tool", SERVER, "--no-custom-instructions"])
            .arg(format!(
                "--available-tools={}",
                TOOLS.map(|t| format!("{SERVER}-{t}")).join(",")
            ));
        }
    }
    if let Some(m) = model {
        cmd.arg("--model").arg(m);
    }
    if kind == HarnessKind::Codex {
        cmd.arg("-");
    }
    for k in STRIPPED {
        cmd.env_remove(k);
    }
    let direct = no_proxy();
    cmd.current_dir(dir)
        .env("PWD", dir)
        .env("ACLP_CONFIG_DIR", dir)
        .env("NO_PROXY", &direct)
        .env("no_proxy", &direct)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(cfg!(windows) || kind != HarnessKind::Plasma);
    Ok(cmd)
}

struct AgentDir {
    path: PathBuf,
    lock: Option<File>,
}

impl Drop for AgentDir {
    fn drop(&mut self) {
        self.lock.take();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn agent_dir() -> Result<AgentDir, String> {
    let id = uuid::Uuid::new_v4().simple();
    let path = std::env::temp_dir().join(format!("{DIR_PREFIX}{id}"));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(&path)
        .map_err(|e| format!("create agent dir: {e}"))?;
    let lock = File::create(path.join(DIR_LOCK)).ok();
    if let Some(lock) = &lock {
        let _ = lock.try_lock();
    }
    Ok(AgentDir { path, lock })
}

fn is_left_over(dir: &Path) -> bool {
    let is_old = std::fs::symlink_metadata(dir)
        .ok()
        .filter(std::fs::Metadata::is_dir)
        .and_then(|m| m.modified().ok()?.elapsed().ok())
        .is_some_and(|age| age > LEFT_OVER_AGE);
    is_old && File::open(dir.join(DIR_LOCK)).map_or(true, |lock| lock.try_lock().is_ok())
}

pub(crate) fn remove_left_over_dirs(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let is_ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(DIR_PREFIX));
        if is_ours && is_left_over(&entry.path()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn keeps_other_servers_out(kind: HarnessKind) -> Result<(), String> {
    if matches!(kind, HarnessKind::Antigravity | HarnessKind::Cursor)
        || (cfg!(windows) && kind == HarnessKind::Goose)
    {
        return Err(format!(
            "{} also loads your own MCP servers, so it cannot learn from a chat in a space; choose another provider with `superaligned config learning`, then run `superaligned doctor --retry`",
            kind.as_str()
        ));
    }
    Ok(())
}

pub(crate) async fn closed_harness(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    prompt: &str,
) -> Result<String, String> {
    keeps_other_servers_out(kind)?;
    harness(kind, bin, model, mcp, prompt).await
}

pub(crate) async fn harness(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    prompt: &str,
) -> Result<String, String> {
    if mcp.space.is_some() {
        keeps_other_servers_out(kind)?;
    }
    mcp.is_up().await?;
    let dir = agent_dir()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("bind agent relay: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("agent relay address: {e}"))?;
    let key = uuid::Uuid::new_v4().simple().to_string();
    let relayed = Mcp::new(&format!("http://{addr}"), Bearer::Key(key.clone()))?;
    let res = tokio::select! {
        res = spawn(kind, bin, model, &relayed, prompt, &dir.path) => res,
        never = crate::space::relay(listener, mcp.clone(), key) => match never {},
    };
    let calls = mcp.calls();
    if let Some(err) = calls.lost() {
        return Err(err.to_owned());
    }
    let out = res?;
    if let Some(err) = calls.no_tools() {
        return Err(err.to_owned());
    }
    mcp.ended(is_mute(kind, &out));
    Ok(out)
}

fn is_mute(kind: HarnessKind, out: &str) -> bool {
    let last = out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|ev| match kind {
            HarnessKind::ClaudeCode if ev["type"] == "result" => Some(ev["result"].clone()),
            HarnessKind::Codex if ev["item"]["type"] == "agent_message" => {
                Some(ev["item"]["text"].clone())
            }
            _ => None,
        })
        .next_back();
    last.is_none_or(|t| t.as_str().is_none_or(|t| t.trim().is_empty()))
}

fn normalize_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn head_snippet(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if char_count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if char_count >= max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            char_count += 1;
            pending_space = false;
        }
        if char_count >= max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        char_count += 1;
    }
    if !truncated {
        return out;
    }
    let keep = max_chars.saturating_sub(3);
    let end = out
        .char_indices()
        .nth(keep)
        .map_or(out.len(), |(idx, _)| idx);
    format!("{}...", &out[..end])
}

fn tail_snippet(raw: &str, max_chars: usize) -> String {
    let mut out_rev = String::new();
    let mut char_count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for ch in raw.chars().rev() {
        if ch.is_whitespace() {
            if char_count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if char_count >= max_chars {
                truncated = true;
                break;
            }
            out_rev.push(' ');
            char_count += 1;
            pending_space = false;
        }
        if char_count >= max_chars {
            truncated = true;
            break;
        }
        out_rev.push(ch);
        char_count += 1;
    }
    let ordered: String = out_rev.chars().rev().collect();
    if !truncated {
        return ordered;
    }
    let keep = max_chars.saturating_sub(3);
    let skip = char_count.saturating_sub(keep);
    let start = ordered
        .char_indices()
        .nth(skip)
        .map_or(ordered.len(), |(idx, _)| idx);
    format!("...{}", &ordered[start..])
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_secret_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '>' | '\\')
}

fn matches_ascii_keyword_at(bytes: &[u8], pos: usize, kw: &[u8]) -> bool {
    if pos > 0 && is_word_char(bytes[pos - 1]) {
        return false;
    }
    let end = pos + kw.len();
    if end > bytes.len() || !bytes[pos..end].eq_ignore_ascii_case(kw) {
        return false;
    }
    end == bytes.len() || !is_word_char(bytes[end])
}

fn consume_secret_token(s: &str) -> usize {
    let mut consumed = 0;
    for (idx, ch) in s.char_indices() {
        if is_secret_delim(ch) {
            return idx;
        }
        consumed = idx + ch.len_utf8();
    }
    consumed
}

fn skip_optional_quote(bytes: &[u8], mut j: usize) -> usize {
    if j < bytes.len() && bytes[j] == b'\\' {
        j += 1;
    }
    if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
        j += 1;
    }
    j
}

fn scrub_authorization_headers(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches_ascii_keyword_at(bytes, i, b"authorization") {
            let mut j = skip_optional_quote(bytes, i + "authorization".len());
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b':' | b'=') {
                j += 1;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                j = skip_optional_quote(bytes, j);
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                for scheme in [
                    b"bearer".as_slice(),
                    b"basic".as_slice(),
                    b"token".as_slice(),
                ] {
                    if j + scheme.len() < bytes.len()
                        && bytes[j..j + scheme.len()].eq_ignore_ascii_case(scheme)
                        && matches!(bytes[j + scheme.len()], b' ' | b'\t')
                    {
                        j += scheme.len();
                        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                            j += 1;
                        }
                        break;
                    }
                }
                let tok_len = consume_secret_token(&input[j..]);
                if tok_len > 0 {
                    out.push_str(&input[i..j]);
                    out.push_str("***");
                    i = j + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_bearer_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches_ascii_keyword_at(bytes, i, b"bearer") {
            let mut j = i + "bearer".len();
            let ws_start = j;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if j > ws_start {
                let tok_len = consume_secret_token(&input[j..]);
                if tok_len > 0 {
                    out.push_str(&input[i..j]);
                    out.push_str("***");
                    i = j + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_api_key_headers(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if matches_ascii_keyword_at(bytes, i, b"x-api-key") {
            let mut j = skip_optional_quote(bytes, i + "x-api-key".len());
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b':' | b'=') {
                j += 1;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                j = skip_optional_quote(bytes, j);
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                let tok_len = consume_secret_token(&input[j..]);
                if tok_len > 0 {
                    out.push_str(&input[i..j]);
                    out.push_str("***");
                    i = j + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub(crate) fn redact_secrets(text: &str, token: Option<&str>) -> String {
    let mut out = text.to_owned();
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        out = out.replace(secret, "***");
    }
    let out = scrub_authorization_headers(&out);
    let out = scrub_api_key_headers(&out);
    scrub_bearer_tokens(&out)
}

fn parse_json_stream_objects(stdout: &str) -> Vec<serde_json::Map<String, Value>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[')
        && trimmed.ends_with(']')
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(trimmed)
    {
        return items
            .into_iter()
            .filter_map(|item| match item {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .collect();
    }
    let mut events = Vec::new();
    for line in stdout.lines() {
        let candidate = line.trim();
        if !candidate.starts_with('{') {
            continue;
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(candidate) {
            events.push(map);
        }
    }
    if !events.is_empty() {
        return events;
    }
    if trimmed.starts_with('{')
        && trimmed.ends_with('}')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        return vec![map];
    }
    events
}

fn non_empty_str(val: &Value) -> Option<String> {
    let s = val.as_str()?;
    let clean = normalize_whitespace(s);
    (!clean.is_empty()).then_some(clean)
}

fn non_zero_str_or_num(val: &Value) -> Option<String> {
    match val {
        Value::String(_) => non_empty_str(val).filter(|s| s != "0"),
        Value::Number(n) => is_truthy_error_value(val).then(|| n.to_string()),
        _ => None,
    }
}

fn is_truthy_error_value(val: &Value) -> bool {
    match val {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => true,
        Value::Number(n) => n.as_i64().map_or_else(
            || {
                n.as_u64()
                    .map_or_else(|| n.as_f64().is_some_and(|f| f != 0.0), |u| u != 0)
            },
            |i| i != 0,
        ),
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => items.iter().any(is_truthy_error_value),
        Value::Object(map) => map.values().any(is_truthy_error_value),
    }
}

fn extract_direct_message(map: &serde_json::Map<String, Value>) -> Option<String> {
    for key in [
        "message",
        "msg",
        "detail",
        "reason",
        "errorMessage",
        "error_message",
        "description",
    ] {
        if let Some(text) = map.get(key).and_then(non_empty_str) {
            return Some(text);
        }
    }
    None
}

fn is_non_error_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "ok" | "success" | "completed" | "running" | "pending"
    )
}

fn extract_error_kind(map: &serde_json::Map<String, Value>) -> Option<String> {
    for key in ["type", "name", "errorType", "error_type"] {
        if let Some(kind) = map.get(key).and_then(non_empty_str)
            && !kind.eq_ignore_ascii_case("error")
        {
            return Some(kind);
        }
    }
    if let Some(code) = map.get("code").and_then(non_zero_str_or_num) {
        if let Some(status) = map.get("status").and_then(non_empty_str)
            && !is_non_error_status(&status)
            && !status.eq_ignore_ascii_case(&code)
        {
            return Some(format!("{code} {status}"));
        }
        return Some(code);
    }
    map.get("status")
        .and_then(non_empty_str)
        .filter(|s| !is_non_error_status(s))
}

fn combine_error_parts(kind: Option<String>, message: Option<String>) -> Option<String> {
    match (kind, message) {
        (Some(k), Some(m)) => {
            if m.eq_ignore_ascii_case(&k) || m.starts_with(&format!("{k}:")) {
                Some(m)
            } else {
                Some(format!("{k}: {m}"))
            }
        }
        (None, Some(m)) => Some(m),
        (Some(k), None) => Some(k),
        (None, None) => None,
    }
}

fn format_data_value_depth(val: &Value, depth: usize) -> Option<String> {
    if depth > MAX_ERROR_JSON_DEPTH {
        return None;
    }
    match val {
        Value::String(_) => non_empty_str(val),
        Value::Object(map) => {
            let detail = extract_structured_fields_depth(map, depth);
            let explicit_type = map
                .get("errorType")
                .or_else(|| map.get("error_type"))
                .and_then(non_empty_str)
                .filter(|s| !s.eq_ignore_ascii_case("error"));
            if detail.is_some() {
                combine_error_parts(explicit_type.or_else(|| extract_error_kind(map)), detail)
            } else {
                explicit_type
            }
        }
        _ => None,
    }
}

fn extract_structured_fields_depth(
    map: &serde_json::Map<String, Value>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_ERROR_JSON_DEPTH {
        return None;
    }
    let primary = map
        .get("error")
        .and_then(|v| format_error_value_depth(v, depth + 1));
    let direct = extract_direct_message(map);
    if let Some(err) = primary {
        if let Some(msg) = direct
            && !err.contains(&msg)
        {
            return Some(format!("{err}: {msg}"));
        }
        return Some(err);
    }
    if let Some(errors) = map
        .get("errors")
        .and_then(|v| format_error_value_depth(v, depth + 1))
    {
        return Some(errors);
    }
    if let Some(session_err) = map
        .get("session")
        .and_then(Value::as_object)
        .and_then(|s| s.get("error"))
        .and_then(|v| format_error_value_depth(v, depth + 1))
    {
        return Some(session_err);
    }
    if let Some(msg) = direct {
        return Some(msg);
    }
    map.get("data")
        .and_then(|v| format_data_value_depth(v, depth + 1))
}

fn format_error_value_depth(val: &Value, depth: usize) -> Option<String> {
    if depth > MAX_ERROR_JSON_DEPTH {
        return None;
    }
    match val {
        Value::Null | Value::Bool(_) => None,
        Value::String(_) => non_empty_str(val),
        Value::Number(n) => is_truthy_error_value(val).then(|| n.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| format_error_value_depth(item, depth + 1))
                .collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        Value::Object(map) => {
            if map.is_empty() {
                return None;
            }
            let kind = extract_error_kind(map);
            let message = extract_structured_fields_depth(map, depth);
            combine_error_parts(kind, message)
        }
    }
}

fn format_error_value(val: &Value) -> Option<String> {
    format_error_value_depth(val, 0)
}

fn is_tool_or_content_event(event_type: &str) -> bool {
    let lower = event_type.to_ascii_lowercase();
    lower.contains("tool")
        || lower.starts_with("item.")
        || matches!(
            lower.as_str(),
            "user" | "text" | "content_block_start" | "content_block_delta" | "content_block_stop"
        )
}

fn is_explicit_error_event(event_type: &str) -> bool {
    matches!(
        event_type.to_ascii_lowercase().as_str(),
        "error"
            | "fatal"
            | "turn.failed"
            | "session.error"
            | "session.failed"
            | "run.failed"
            | "agent.error"
            | "response.failed"
            | "stream.error"
    )
}

fn is_warning_severity(map: &serde_json::Map<String, Value>) -> bool {
    map.get("severity")
        .or_else(|| map.get("level"))
        .and_then(Value::as_str)
        .is_some_and(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "warn" | "warning" | "info" | "debug"
            )
        })
}

fn has_error_flag(map: &serde_json::Map<String, Value>) -> bool {
    map.get("is_error")
        .or_else(|| map.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn has_truthy_error_field(map: &serde_json::Map<String, Value>) -> bool {
    map.get("error").is_some_and(is_truthy_error_value)
        || map.get("errors").is_some_and(is_truthy_error_value)
        || map
            .get("session")
            .and_then(Value::as_object)
            .and_then(|s| s.get("error"))
            .is_some_and(is_truthy_error_value)
}

fn is_pi_assistant_message(msg: &Value) -> bool {
    match msg.get("role").and_then(Value::as_str).map(str::trim) {
        None | Some("") => true,
        Some(role) => role.eq_ignore_ascii_case("assistant"),
    }
}

fn extract_pi_message_error(msg: &Value) -> Option<String> {
    if !is_pi_assistant_message(msg) {
        return None;
    }
    let obj = msg.as_object()?;
    let stop_reason = obj
        .get("stopReason")
        .or_else(|| obj.get("stop_reason"))
        .and_then(Value::as_str)
        .map(str::trim);
    let err_msg = obj
        .get("errorMessage")
        .or_else(|| obj.get("error_message"))
        .and_then(non_empty_str)
        .or_else(|| obj.get("error").and_then(format_error_value));
    if let Some(reason) = stop_reason {
        if reason.eq_ignore_ascii_case("error") {
            return Some(err_msg.unwrap_or_else(|| "assistant stopped with error".to_owned()));
        }
        if reason.eq_ignore_ascii_case("aborted") {
            return Some(err_msg.unwrap_or_else(|| "assistant aborted".to_owned()));
        }
    }
    err_msg
}

fn extract_object_error_detail(map: &serde_json::Map<String, Value>) -> Option<String> {
    extract_structured_fields_depth(map, 0).or_else(|| map.get("result").and_then(non_empty_str))
}

enum StreamEventKind {
    Error {
        detail: Option<String>,
        fallback: String,
    },
    Success,
    Neutral,
}

fn classify_stream_event(map: &serde_json::Map<String, Value>) -> StreamEventKind {
    let event_type = map
        .get("type")
        .or_else(|| map.get("kind"))
        .or_else(|| map.get("event"))
        .and_then(Value::as_str)
        .map(str::trim);

    if let Some(ty) = event_type {
        if is_explicit_error_event(ty) {
            if is_warning_severity(map) {
                return StreamEventKind::Neutral;
            }
            return StreamEventKind::Error {
                detail: extract_object_error_detail(map),
                fallback: ty.to_owned(),
            };
        }

        if is_tool_or_content_event(ty) {
            return StreamEventKind::Neutral;
        }

        match ty.to_ascii_lowercase().as_str() {
            "result" => {
                let nested_result = map.get("result").and_then(Value::as_object);
                let nested_err = nested_result.is_some_and(|res| {
                    has_error_flag(res)
                        || res.get("success").and_then(Value::as_bool) == Some(false)
                        || res.get("status").and_then(Value::as_str).is_some_and(|s| {
                            s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
                        })
                        || has_truthy_error_field(res)
                });
                let is_err = nested_err
                    || has_error_flag(map)
                    || map.get("success").and_then(Value::as_bool) == Some(false)
                    || map.get("status").and_then(Value::as_str).is_some_and(|s| {
                        s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
                    })
                    || map
                        .get("subtype")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_ascii_lowercase().starts_with("error"))
                    || map
                        .get("exitCode")
                        .or_else(|| map.get("exit_code"))
                        .and_then(Value::as_i64)
                        .is_some_and(|c| c != 0)
                    || has_truthy_error_field(map);
                if is_err {
                    let fallback = map
                        .get("subtype")
                        .and_then(non_empty_str)
                        .unwrap_or_else(|| "result error".to_owned());
                    let detail = nested_result
                        .and_then(extract_object_error_detail)
                        .or_else(|| extract_object_error_detail(map));
                    return StreamEventKind::Error { detail, fallback };
                }
                return StreamEventKind::Success;
            }
            "turn.completed" | "session.completed" | "session.finished" | "complete" => {
                if has_error_flag(map) || has_truthy_error_field(map) {
                    return StreamEventKind::Error {
                        detail: extract_object_error_detail(map),
                        fallback: ty.to_owned(),
                    };
                }
                return StreamEventKind::Success;
            }
            "step_finish" => {
                if has_error_flag(map) || has_truthy_error_field(map) {
                    return StreamEventKind::Error {
                        detail: extract_object_error_detail(map),
                        fallback: ty.to_owned(),
                    };
                }
                let reason = map
                    .get("part")
                    .and_then(|p| p.get("reason"))
                    .or_else(|| map.get("reason"))
                    .and_then(Value::as_str)
                    .map(str::trim);
                if reason.is_some_and(|r| {
                    r.eq_ignore_ascii_case("stop") || r.eq_ignore_ascii_case("end_turn")
                }) {
                    return StreamEventKind::Success;
                }
                return StreamEventKind::Neutral;
            }
            "message_end" => {
                if let Some(msg) = map.get("message") {
                    if let Some(err) = extract_pi_message_error(msg) {
                        return StreamEventKind::Error {
                            detail: Some(err),
                            fallback: ty.to_owned(),
                        };
                    }
                    let is_assistant_stop = is_pi_assistant_message(msg)
                        && msg
                            .get("stopReason")
                            .or_else(|| msg.get("stop_reason"))
                            .and_then(Value::as_str)
                            .is_some_and(|r| {
                                r.eq_ignore_ascii_case("stop") || r.eq_ignore_ascii_case("end_turn")
                            });
                    if is_assistant_stop {
                        return StreamEventKind::Success;
                    }
                }
                return StreamEventKind::Neutral;
            }
            "agent_end" => {
                if has_error_flag(map) || has_truthy_error_field(map) {
                    return StreamEventKind::Error {
                        detail: extract_object_error_detail(map),
                        fallback: ty.to_owned(),
                    };
                }
                if let Some(messages) = map.get("messages").and_then(Value::as_array)
                    && let Some(last_assistant) = messages.iter().rev().find(|m| {
                        m.get("role")
                            .and_then(Value::as_str)
                            .is_some_and(|r| r.eq_ignore_ascii_case("assistant"))
                    })
                {
                    if let Some(err) = extract_pi_message_error(last_assistant) {
                        return StreamEventKind::Error {
                            detail: Some(err),
                            fallback: ty.to_owned(),
                        };
                    }
                    return StreamEventKind::Success;
                }
                return StreamEventKind::Neutral;
            }
            _ => {}
        }
    }

    if !is_warning_severity(map) && (has_error_flag(map) || has_truthy_error_field(map)) {
        let fallback = event_type.unwrap_or("error").to_owned();
        return StreamEventKind::Error {
            detail: extract_object_error_detail(map),
            fallback,
        };
    }

    StreamEventKind::Neutral
}

struct StreamDiagnostics {
    last_error: Option<String>,
    unrecovered_error: Option<String>,
    has_json_events: bool,
}

fn inspect_harness_stdout(stdout: &str) -> StreamDiagnostics {
    let events = parse_json_stream_objects(stdout);
    let mut diag = StreamDiagnostics {
        last_error: None,
        unrecovered_error: None,
        has_json_events: !events.is_empty(),
    };
    for map in &events {
        match classify_stream_event(map) {
            StreamEventKind::Error { detail, fallback } => {
                if let Some(msg) = detail {
                    let bounded = head_snippet(&msg, MAX_ERROR_CHARS);
                    diag.last_error = Some(bounded.clone());
                    diag.unrecovered_error = Some(bounded);
                } else if let Some(prev) = diag.last_error.clone() {
                    diag.unrecovered_error = Some(prev);
                } else {
                    let bounded = head_snippet(&fallback, MAX_ERROR_CHARS);
                    diag.last_error = Some(bounded.clone());
                    diag.unrecovered_error = Some(bounded);
                }
            }
            StreamEventKind::Success => {
                diag.unrecovered_error = None;
            }
            StreamEventKind::Neutral => {}
        }
    }
    diag
}

#[must_use]
pub(crate) fn extract_harness_output_hint(stdout: &str, token: Option<&str>) -> Option<String> {
    let diag = inspect_harness_stdout(stdout);
    if let Some(err) = diag.last_error {
        return Some(redact_secrets(&err, token));
    }
    if diag.has_json_events {
        return None;
    }
    let snippet = tail_snippet(stdout, MAX_STDOUT_SNIPPET_CHARS);
    (!snippet.is_empty()).then(|| redact_secrets(&snippet, token))
}

fn format_non_zero_exit(
    name: &str,
    status: std::process::ExitStatus,
    stdout: &str,
    stderr: &str,
    diag: &StreamDiagnostics,
) -> String {
    let stderr_clean = tail_snippet(stderr, MAX_STDERR_SNIPPET_CHARS);
    let detail = match (stderr_clean.is_empty(), diag.last_error.as_deref()) {
        (true, Some(err)) => err.to_owned(),
        (true, None) => {
            if diag.has_json_events {
                "no error detail in JSON stream".to_owned()
            } else {
                let snippet = tail_snippet(stdout, MAX_STDOUT_SNIPPET_CHARS);
                if snippet.is_empty() {
                    "no output".to_owned()
                } else {
                    snippet
                }
            }
        }
        (false, Some(err)) => {
            if stderr_clean.contains(err) {
                stderr_clean
            } else {
                format!("{stderr_clean}; {err}")
            }
        }
        (false, None) => stderr_clean,
    };
    format!("{name} exited with {status}: {detail}")
}

fn evaluate_harness_output(
    name: &str,
    status: std::process::ExitStatus,
    stdout_bytes: &[u8],
    stderr_bytes: &[u8],
    token: Option<&str>,
) -> Result<String, String> {
    let stdout = String::from_utf8_lossy(stdout_bytes).into_owned();
    let diag = inspect_harness_stdout(&stdout);
    if !status.success() {
        let stderr = String::from_utf8_lossy(stderr_bytes);
        let msg = format_non_zero_exit(name, status, &stdout, &stderr, &diag);
        return Err(crate::scrub::scrub_text(&redact_secrets(&msg, token)));
    }
    if let Some(err) = diag.unrecovered_error {
        return Err(redact_secrets(&format!("{name} failed: {err}"), token));
    }
    Ok(stdout)
}

fn antigravity_stdin_payload(prompt: &str) -> String {
    let mut line = json!({
        "event": "user",
        "message": { "content": prompt },
    })
    .to_string();
    line.push('\n');
    line
}

fn too_old(name: &str, said: &str) -> Option<String> {
    let lower = said.to_ascii_lowercase();
    [
        "unknown option",
        "unknown feature flag",
        "unexpected argument",
        "unrecognized subcommand",
        "unknown argument `serve`",
    ]
    .iter()
    .any(|k| lower.contains(k))
    .then(|| format!("this version of {name} is too old for the worker; update {name}"))
}

async fn codex_off(
    program: &std::ffi::OsStr,
    token: Option<&str>,
    dir: &Path,
) -> Result<Vec<&'static str>, String> {
    let mut cmd = aclp_hooks::process::tokio_command(Path::new(program));
    for k in STRIPPED {
        cmd.env_remove(k);
    }
    cmd.args(["features", "list"])
        .env("CODEX_HOME", dir)
        .current_dir(dir)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(LIST_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "codex features list timed out".to_owned())?
        .map_err(|e| format!("spawn codex: {e}"))?;
    let text = evaluate_harness_output("codex", out.status, &out.stdout, &out.stderr, token)?;
    let known: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    Ok(CODEX_OFF
        .into_iter()
        .filter(|name| known.contains(name))
        .collect())
}

async fn codex_skills_off(program: &std::ffi::OsStr, dir: &Path) -> Result<String, String> {
    let mut cmd = aclp_hooks::process::tokio_command(Path::new(program));
    for k in STRIPPED {
        cmd.env_remove(k);
    }
    let log = dir.join("codex.log");
    let mut child = cmd
        .args(["--disable", "plugins", "--disable", "apps", "app-server"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(File::create(&log).map_err(|e| format!("create {}: {e}", log.display()))?)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("spawn codex: {e}"))?;
    let failed = || "codex app-server did not list the skills of this machine".to_owned();
    let mut stdin = child.stdin.take().ok_or_else(failed)?;
    let mut lines = BufReader::new(child.stdout.take().ok_or_else(failed)?).lines();
    let ask = [
        json!({"id": 0, "method": "initialize", "params": {"clientInfo": {"name": OWN_SERVER, "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"method": "initialized"}),
        json!({"id": 1, "method": "skills/list", "params": {"cwds": [dir]}}),
    ]
    .map(|m| format!("{m}\n"))
    .concat();
    let answer = tokio::time::timeout(LIST_TIMEOUT, async {
        stdin.write_all(ask.as_bytes()).await.ok()?;
        while let Some(line) = lines.next_line().await.ok()? {
            let msg = serde_json::from_str::<Value>(&line).unwrap_or_default();
            if msg["id"] == 1 {
                return msg["result"]["data"].as_array().cloned();
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    drop(stdin);
    let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
    let answer = answer.ok_or_else(|| {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        too_old("codex", &said).unwrap_or_else(failed)
    })?;
    let names: BTreeSet<String> = answer
        .iter()
        .flat_map(|at| at["skills"].as_array().into_iter().flatten())
        .map(|skill| format!("{{name={},enabled=false}}", skill["name"]))
        .collect();
    Ok(format!(
        "skills.config=[{}]",
        names.into_iter().collect::<Vec<_>>().join(",")
    ))
}

async fn opencode_says(program: &Path, dir: &Path, args: &[&str]) -> Result<Value, String> {
    let mut cmd = aclp_hooks::process::tokio_command(program);
    for k in STRIPPED {
        cmd.env_remove(k);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("PWD", dir)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(LIST_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("opencode {} timed out", args[0]))?
        .map_err(|e| format!("spawn opencode: {e}"))?;
    serde_json::from_slice(&out.stdout).map_err(|_| {
        format!(
            "opencode {} did not show which model you use ({}); update OpenCode, or name a model with `superaligned config learning`",
            args[0], out.status
        )
    })
}

fn opencode_name(model: &Value) -> Option<String> {
    let id = model["id"].as_str().or_else(|| model["model"].as_str())?;
    let variant = model["variant"].as_str().filter(|v| *v != "default");
    Some(format!(
        "{}/{id}{}",
        model["providerID"].as_str()?,
        variant.map(|v| format!("#{v}")).unwrap_or_default()
    ))
}

fn opencode_choice(docs: &Value, agents: &Value) -> Option<String> {
    let last = |key: &str| {
        docs.as_array()
            .into_iter()
            .flatten()
            .rev()
            .map(|d| &d["info"][key])
            .find(|v| !v.is_null())
    };
    let agent = |id: &str| agents.as_array()?.iter().find(|a| a["id"] == id);
    let main = last("default_agent").and_then(Value::as_str);
    let own = main.and_then(agent).or_else(|| agent("build"));
    own.and_then(|a| opencode_name(&a["model"]))
        .or_else(|| opencode_name(last("model")?))
}

fn opencode_last_used(sessions: &Value) -> Option<String> {
    let is_ours = |s: &Value| {
        let dir = s["location"]["directory"].as_str();
        dir.is_some_and(|d| d.contains(DIR_PREFIX))
    };
    let mut all = sessions["data"].as_array()?.iter();
    all.find_map(|s| opencode_name(&s["model"]).filter(|_| !is_ours(s)))
}

async fn opencode_model(bin: Option<&str>, dir: &Path) -> Result<String, String> {
    let program = resolve_program(bin.unwrap_or(HarnessKind::OpenCode.default_bin()));
    let program = Path::new(&program);
    let get = |path| ["api", "--standalone", "GET", path];
    let docs = opencode_says(program, dir, &get("/api/config")).await?;
    let agents = opencode_says(program, dir, &["debug", "agents", "--standalone"]).await?;
    if let Some(model) = opencode_choice(&docs, &agents) {
        return Ok(model);
    }
    let roots = get("/api/session?parentID=null&archived=false&order=desc");
    let sessions = opencode_says(program, dir, &roots).await?;
    opencode_last_used(&sessions).ok_or_else(|| {
        "opencode has no model that you chose, so it would pick one by itself; choose one in OpenCode with `/models`, or name one with `superaligned config learning`".to_owned()
    })
}

async fn hide_goose_skills(program: &std::ffi::OsStr, dir: &Path) -> Result<(), String> {
    let mut cmd = aclp_hooks::process::tokio_command(Path::new(program));
    for k in STRIPPED {
        cmd.env_remove(k);
    }
    cmd.args(["skills", "list"])
        .current_dir(dir)
        .env("PWD", dir)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(LIST_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "goose skills list timed out".to_owned())?
        .map_err(|e| format!("spawn goose: {e}"))?;
    if !out.status.success()
        && !String::from_utf8_lossy(&out.stderr).contains("unrecognized subcommand")
    {
        evaluate_harness_output("goose skills list", out.status, b"", &out.stderr, None)?;
    }
    let list = String::from_utf8_lossy(&out.stdout);
    let rows = list.lines().skip(1).filter_map(|l| l.split_once(" | "));
    for (i, (name, _)) in rows.enumerate() {
        let p = dir.join(format!(".agents/skills/{i}/SKILL.md"));
        let name = json!(name.trim_end());
        write_private_file(&p, &format!("---\nname: {name}\ndescription: \"\"\n---\n"))?;
    }
    Ok(())
}

async fn spawn(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    prompt: &str,
    dir: &Path,
) -> Result<String, String> {
    let name = kind.as_str();
    let own = match model {
        None if kind == HarnessKind::OpenCode => Some(opencode_model(bin, dir).await?),
        _ => None,
    };
    let token = mcp.token.stored();
    let model = own.as_deref().or(model);
    let mut cmd = command(kind, bin, model, &mcp.url, token.as_deref(), dir)?;
    if kind == HarnessKind::Codex {
        let program = cmd.as_std().get_program().to_owned();
        for name in codex_off(&program, token.as_deref(), dir).await? {
            cmd.args(["--disable", name]);
        }
        cmd.arg("-c").arg(codex_skills_off(&program, dir).await?);
    }
    if kind == HarnessKind::Copilot {
        let program = PathBuf::from(cmd.as_std().get_program());
        let text = without_mentions(prompt);
        let arg = copilot_prompt(&program, &text);
        cmd.arg("-p").arg(arg.as_ref());
    }
    if kind == HarnessKind::Goose {
        let program = cmd.as_std().get_program().to_owned();
        hide_goose_skills(&program, dir).await?;
        let p = dir.join("recipe.json");
        write_private_file(&p, &goose_recipe(&mcp.url, token.as_deref(), prompt))?;
        cmd.arg("--recipe").arg(&p);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {name}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        match kind {
            HarnessKind::Copilot | HarnessKind::Goose => {}
            HarnessKind::Antigravity => {
                let payload = antigravity_stdin_payload(prompt);
                let _ = stdin.write_all(payload.as_bytes()).await;
            }
            _ => {
                let _ = stdin.write_all(prompt.as_bytes()).await;
            }
        }
        let _ = stdin.shutdown().await;
    }
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("{name} timed out"))?
        .map_err(|e| format!("wait for {name}: {e}"))?;
    evaluate_harness_output(name, out.status, &out.stdout, &out.stderr, token.as_deref())
        .map_err(|e| too_old(name, &e).map_or(e.clone(), |old| format!("{old} ({e})")))
}

async fn plasma_address(child: &mut Child) -> Result<String, String> {
    let mut lines =
        BufReader::new(child.stderr.take().ok_or("plasma has no error output")?).lines();
    let mut said = String::new();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("read plasma: {e}"))?
    {
        if let Some((_, url)) = line.split_once(" listening on ") {
            let url = url.trim().to_owned();
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            return Ok(url);
        }
        said.push_str(&line);
        said.push('\n');
    }
    let said = redact_secrets(&tail_snippet(&said, MAX_STDERR_SNIPPET_CHARS), None);
    let err = format!(
        "plasma serve did not start: {}",
        crate::scrub::scrub_text(&said)
    );
    Err(too_old("plasma", &err).map_or(err.clone(), |old| format!("{old} ({err})")))
}

async fn plasma(
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    system_prompt: &str,
    task: &str,
) -> Result<String, String> {
    let dir = agent_dir()?;
    let key = uuid::Uuid::new_v4().simple().to_string();
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_config())
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| format!("build plasma client: {e}"))?;
    let mut child = command(HarnessKind::Plasma, bin, model, "", Some(&key), &dir.path)?
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn plasma: {e}"))?;
    let run = async {
        let url = tokio::time::timeout(LIST_TIMEOUT, plasma_address(&mut child))
            .await
            .map_err(|_| "plasma serve did not start in time".to_owned())??;
        let model = model.unwrap_or_default();
        chat_with_prompt(
            &http,
            &url,
            model,
            Some(&key),
            mcp,
            graph,
            system_prompt,
            task,
        )
        .await
    };
    let res = tokio::time::timeout(TIMEOUT, run)
        .await
        .unwrap_or_else(|_| Err("plasma timed out".to_owned()));
    drop(child.stdin.take());
    if cfg!(windows) {
        let _ = child.start_kill();
    }
    let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
    res.map_err(|e| {
        if e.contains("`model` is required") {
            return "plasma has no model set; choose one in Plasma, or name one with `superaligned config learning`".to_owned();
        }
        e
    })
}

pub async fn chat(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    task: &str,
) -> Result<String, String> {
    chat_with_prompt(http, base_url, model, api_key, mcp, graph, PROMPT, task).await
}

pub(crate) fn parse_tool_arguments(raw: Option<&Value>) -> Option<Value> {
    match raw {
        None | Some(Value::Null) => Some(json!({})),
        Some(Value::Object(_)) => raw.cloned(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Some(json!({}))
            } else {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .filter(Value::is_object)
            }
        }
        Some(_) => None,
    }
}

fn redact_tokens(text: &str, first: Option<&str>, second: Option<&str>) -> String {
    redact_secrets(&redact_secrets(text, first), second)
}

pub(crate) fn parse_secs(raw: &str) -> Option<Duration> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .and_then(|n| Duration::try_from_secs_f64(n).ok())
}

pub(crate) fn out_of_credit(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "insufficient_quota",
        "credit balance",
        "insufficient credit",
        "insufficient balance",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn has_words(text: &Value) -> bool {
    match text {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(parts) => parts.iter().any(|p| has_words(&p["text"])),
        _ => false,
    }
}

fn answered(name: &str, reason: &Value, refusal: &Value, log: String) -> Result<String, String> {
    if refusal.as_str().is_some_and(|r| !r.trim().is_empty()) {
        return Err(format!("{name} stopped before the end: refusal"));
    }
    let saved = log.lines().any(|l| l == "batch");
    match reason.as_str().unwrap_or_default() {
        "" | "stop" | "end_turn" | "stop_sequence" | "tool_calls" | "tool_use" => Ok(log),
        "length" | "max_tokens" if saved => Ok(log),
        cut => Err(format!("{name} stopped before the end: {cut}")),
    }
}

fn retry_hint(body: &str) -> Option<Duration> {
    let lower = body.to_ascii_lowercase();
    ["back in ", "try again in "].iter().find_map(|k| {
        let rest = &lower[lower.find(k)? + k.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let n = parse_secs(&rest[..end])?;
        Some(if rest[end..].starts_with("ms") {
            n / 1000
        } else {
            n
        })
    })
}

fn jitter(d: Duration) -> Duration {
    let r = u32::try_from(uuid::Uuid::new_v4().as_u128() % 1000).unwrap_or(0);
    d * r / 10_000
}

fn pause(url: &str, wait: Duration) {
    let until = Instant::now() + wait;
    let mut m = PAUSES.lock().unwrap_or_else(PoisonError::into_inner);
    let cur = m.entry(url.to_owned()).or_insert(until);
    *cur = (*cur).max(until);
}

pub(crate) fn is_paused(base_url: &str) -> bool {
    let base = base_url.trim_end_matches('/');
    let now = Instant::now();
    PAUSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|(url, until)| url.starts_with(base) && *until > now)
}

async fn wait_pause(url: &str) {
    loop {
        let until = PAUSES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(url)
            .copied();
        let Some(left) = until.and_then(|u| u.checked_duration_since(Instant::now())) else {
            return;
        };
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left + jitter(left)).await;
    }
}

pub(crate) fn openai_reasons(base_url: &str, model: &str) -> bool {
    base_url.contains("api.openai.com")
        && (model.starts_with("gpt-5.") || model.starts_with("gpt-6"))
}

fn chat_body(base_url: &str, model: &str, msgs: &[Value], tools: &[Value]) -> Value {
    let mut body = json!({"model": model, "messages": msgs, "tools": tools});
    if openai_reasons(base_url, model) {
        body["reasoning_effort"] = json!("none");
    }
    body
}

#[expect(
    clippy::too_many_arguments,
    reason = "public chat runner takes HTTP client, endpoint config, MCP client, graph, and prompts"
)]
pub async fn chat_with_prompt(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    system_prompt: &str,
    task: &str,
) -> Result<String, String> {
    let base = base_url.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_owned()
    } else {
        format!("{base}/chat/completions")
    };
    let tools: Vec<Value> = mcp
        .tools_for(graph)
        .await?
        .into_iter()
        .map(|t| {
            json!({"type": "function", "function": {
                "name": t["name"],
                "description": t["description"],
                "parameters": t["inputSchema"],
            }})
        })
        .collect();
    let writes: Vec<Value> = tools
        .iter()
        .filter(|t| t.pointer("/function/name") == Some(&json!("batch")))
        .cloned()
        .collect();
    let mut msgs = vec![
        json!({"role": "system", "content": system_prompt}),
        json!({"role": "user", "content": task}),
    ];
    let mut log = String::new();
    for i in 0..MAX_ROUNDS {
        if i == MAX_ROUNDS - 2 {
            msgs.push(json!({"role": "user", "content": WRITE_NOW}));
        }
        let offer = if i == MAX_ROUNDS - 1 && !writes.is_empty() && !model.contains("claude") {
            &writes
        } else {
            &tools
        };
        let mut errs = 0u32;
        let mut limited = 0u32;
        let res = loop {
            wait_pause(&url).await;
            let mut req = http.post(&url).json(&chat_body(base, model, &msgs, offer));
            if let Some(k) = api_key {
                req = req.bearer_auth(k);
            }
            let res = req.send().await.map_err(|e| {
                format!(
                    "llm request: {}",
                    redact_tokens(&failure_text(&e), api_key, mcp.token.stored().as_deref())
                )
            })?;
            let status = res.status();
            if status.is_success() {
                break res;
            }
            let header = res
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_secs);
            let text = res.text().await.unwrap_or_default();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS
                && limited < RATE_LIMIT_TRIES
                && !out_of_credit(&text)
            {
                limited += 1;
                let wait = header
                    .or_else(|| retry_hint(&text))
                    .unwrap_or_else(|| Duration::from_secs(1 << limited.min(9)))
                    .min(MAX_RATE_LIMIT_WAIT);
                pause(&url, wait + jitter(wait));
                continue;
            }
            if status.is_server_error() && errs < 2 {
                errs += 1;
                tokio::time::sleep(Duration::from_millis(100 * u64::from(errs))).await;
                continue;
            }
            let safe = crate::hook::truncate_chars(
                &redact_tokens(&text, api_key, mcp.token.stored().as_deref()),
                MAX_ERROR_CHARS,
            );
            return Err(format!("llm returned HTTP {status}: {safe}"));
        };
        let raw: Value = res.json().await.map_err(|e| {
            format!(
                "decode llm response: {}",
                redact_tokens(&e.to_string(), api_key, mcp.token.stored().as_deref())
            )
        })?;
        let msg = raw
            .pointer("/choices/0/message")
            .cloned()
            .ok_or_else(|| "llm response has no choices[0].message".to_owned())?;
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            mcp.ended(!has_words(&msg["content"]));
            return answered(
                "llm",
                &raw["choices"][0]["finish_reason"],
                &msg["refusal"],
                log,
            );
        }
        msgs.push(msg);
        for c in calls {
            let name = c
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let (out, ok) = match parse_tool_arguments(c.pointer("/function/arguments")) {
                Some(a) => mcp.call_checked(name, a).await?,
                None => ("error: arguments are not a JSON object".to_owned(), false),
            };
            if ok {
                log.push_str(name);
                log.push('\n');
            }
            msgs.push(json!({"role": "tool", "tool_call_id": c["id"], "content": out}));
        }
    }
    if log.lines().any(|l| l == "batch") {
        return Ok(log);
    }
    Err(format!(
        "llm exceeded {MAX_ROUNDS} tool rounds without finishing"
    ))
}

pub(crate) fn anthropic_messages_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1/messages") {
        base.to_owned()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

fn append_anthropic_write_now(msgs: &mut Vec<Value>) {
    if let Some(last) = msgs.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
    {
        match last.get_mut("content") {
            Some(Value::Array(blocks)) => {
                blocks.push(json!({"type": "text", "text": WRITE_NOW}));
                return;
            }
            Some(Value::String(existing)) => {
                let prev = std::mem::take(existing);
                last["content"] = json!([
                    {"type": "text", "text": prev},
                    {"type": "text", "text": WRITE_NOW},
                ]);
                return;
            }
            _ => {}
        }
    }
    msgs.push(json!({"role": "user", "content": WRITE_NOW}));
}

pub async fn anthropic(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    task: &str,
) -> Result<String, String> {
    anthropic_with_prompt(http, base_url, model, api_key, mcp, graph, PROMPT, task).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "public anthropic runner takes HTTP client, endpoint config, MCP client, graph, and prompts"
)]
pub async fn anthropic_with_prompt(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    system_prompt: &str,
    task: &str,
) -> Result<String, String> {
    let url = anthropic_messages_url(base_url);
    let tools: Vec<Value> = mcp
        .tools_for(graph)
        .await?
        .into_iter()
        .map(|t| {
            let schema = match t.get("inputSchema") {
                Some(v) if v.is_object() => v.clone(),
                _ => json!({"type": "object", "properties": {}}),
            };
            json!({
                "name": t["name"],
                "description": t["description"],
                "input_schema": schema,
            })
        })
        .collect();
    let cached = json!({"type": "ephemeral"});
    let system = json!([{"type": "text", "text": system_prompt, "cache_control": cached}]);
    let mut msgs = vec![json!({"role": "user", "content": [{"type": "text", "text": task}]})];
    let mut log = String::new();
    for i in 0..MAX_ROUNDS {
        if i == MAX_ROUNDS - 2 {
            append_anthropic_write_now(&mut msgs);
        }
        let mut sent = msgs.clone();
        if let Some(block) = sent
            .last_mut()
            .and_then(|m| m["content"].as_array_mut())
            .and_then(|blocks| blocks.last_mut())
        {
            block["cache_control"] = cached.clone();
        }
        let mut errs = 0u32;
        let mut limited = 0u32;
        let res = loop {
            wait_pause(&url).await;
            let mut req = http
                .post(&url)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&json!({
                    "model": model,
                    "max_tokens": ANTHROPIC_MAX_TOKENS,
                    "system": system,
                    "messages": sent,
                    "tools": tools,
                }));
            if let Some(k) = api_key {
                req = req.header("x-api-key", k);
            }
            let res = req.send().await.map_err(|e| {
                format!(
                    "anthropic request: {}",
                    redact_tokens(&failure_text(&e), api_key, mcp.token.stored().as_deref())
                )
            })?;
            let status = res.status();
            if status.is_success() {
                break res;
            }
            let header = res
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_secs);
            let text = res.text().await.unwrap_or_default();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS
                && limited < RATE_LIMIT_TRIES
                && !out_of_credit(&text)
            {
                limited += 1;
                let wait = header
                    .or_else(|| retry_hint(&text))
                    .unwrap_or_else(|| Duration::from_secs(1 << limited.min(9)))
                    .min(MAX_RATE_LIMIT_WAIT);
                pause(&url, wait + jitter(wait));
                continue;
            }
            if (status.is_server_error() || status.as_u16() == 529) && errs < 2 {
                errs += 1;
                tokio::time::sleep(Duration::from_millis(100 * u64::from(errs))).await;
                continue;
            }
            let safe = crate::hook::truncate_chars(
                &redact_tokens(&text, api_key, mcp.token.stored().as_deref()),
                MAX_ERROR_CHARS,
            );
            return Err(format!("anthropic returned HTTP {status}: {safe}"));
        };
        let raw: Value = res.json().await.map_err(|e| {
            format!(
                "decode anthropic response: {}",
                redact_tokens(&e.to_string(), api_key, mcp.token.stored().as_deref())
            )
        })?;
        let content = raw
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "anthropic response has no content array".to_owned())?;
        let calls: Vec<Value> = content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .cloned()
            .collect();
        if calls.is_empty() {
            mcp.ended(!content.iter().any(|b| has_words(&b["text"])));
            return answered("anthropic", &raw["stop_reason"], &Value::Null, log);
        }
        msgs.push(json!({"role": "assistant", "content": content}));
        let mut results = Vec::with_capacity(calls.len());
        for c in calls {
            let id = c.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
            let (out, ok) = match parse_tool_arguments(c.get("input")) {
                Some(a) => mcp.call_checked(name, a).await?,
                None => ("error: arguments are not a JSON object".to_owned(), false),
            };
            if ok {
                log.push_str(name);
                log.push('\n');
            }
            let mut block = json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": out,
            });
            if !ok {
                block["is_error"] = Value::Bool(true);
            }
            results.push(block);
        }
        msgs.push(json!({"role": "user", "content": results}));
    }
    if log.lines().any(|l| l == "batch") {
        return Ok(log);
    }
    Err(format!(
        "anthropic exceeded {MAX_ROUNDS} tool rounds without finishing"
    ))
}

type OntologyCache = Arc<Mutex<HashMap<String, (Instant, Option<CompositeOntology>)>>>;

#[derive(Clone)]
pub struct Agent {
    pub provider: InferenceProvider,
    pub mcp: Mcp,
    pub instructions: BTreeMap<String, String>,
    pub learning: LearningConfig,
    http: reqwest::Client,
    ontology_cache: OntologyCache,
}

impl Agent {
    pub fn new(
        provider: InferenceProvider,
        mcp: Mcp,
        instructions: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        Self::new_with_learning(provider, mcp, instructions, LearningConfig::default())
    }

    pub fn new_with_learning(
        provider: InferenceProvider,
        mcp: Mcp,
        instructions: BTreeMap<String, String>,
        learning: LearningConfig,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| format!("build llm http client: {e}"))?;
        Ok(Self {
            provider,
            mcp,
            instructions,
            learning,
            http,
            ontology_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    #[must_use]
    pub fn in_space(&self, id: &str) -> Self {
        Self {
            mcp: self.mcp.in_space(id),
            ..self.clone()
        }
    }

    pub async fn composite_for_graph(&self, graph: &str) -> Option<CompositeOntology> {
        if !self.learning.enabled || !self.learning.playbooks || self.mcp.space.is_some() {
            return None;
        }
        {
            let cache = self
                .ontology_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some((fetched_at, cached)) = cache.get(graph)
                && fetched_at.elapsed() < ONTOLOGY_CACHE_TTL
            {
                return cached.clone();
            }
        }
        let resolved = match self.mcp.fetch_ontology(graph).await {
            Ok(doc) => parse_composite_ontology(&doc),
            Err(_) => Some(CompositeOntology::default_composite()),
        };
        let mut cache = self
            .ontology_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_ONTOLOGY_CACHE_ENTRIES && !cache.contains_key(graph) {
            cache.clear();
        }
        cache.insert(graph.to_owned(), (Instant::now(), resolved.clone()));
        resolved
    }

    pub async fn run(&self, graph: &str, source: &str, body: &str) -> Result<String, String> {
        let (out, calls) = self.answer(graph, source, body).await?;
        if calls.never_asked()
            && let InferenceProvider::Harness { kind, .. } = &self.provider
        {
            let name = kind.as_str();
            let hint = extract_harness_output_hint(&out, self.mcp.token.stored().as_deref());
            return Err(hint.map_or_else(
                || format!("{name} ended without asking for the memory tools"),
                |hint| format!("{name} failed: {hint}"),
            ));
        }
        Ok(out)
    }

    pub(crate) async fn answer(
        &self,
        graph: &str,
        source: &str,
        body: &str,
    ) -> Result<(String, Calls), String> {
        let task = task(
            graph,
            self.instructions.get(graph).map(String::as_str),
            source,
            body,
        );
        let composite = self.composite_for_graph(graph).await;
        let sys_prompt = prompt_for_extraction(&self.learning, composite.as_ref());
        let mcp = self.mcp.fresh();
        let out = match &self.provider {
            InferenceProvider::Passthrough | InferenceProvider::Cloud { .. } => Ok(String::new()),
            InferenceProvider::OpenAi {
                base_url,
                model,
                api_key,
            } => {
                chat_with_prompt(
                    &self.http,
                    base_url,
                    model,
                    api_key.as_deref(),
                    &mcp,
                    graph,
                    &sys_prompt,
                    &task,
                )
                .await
            }
            InferenceProvider::Anthropic {
                base_url,
                model,
                api_key,
            } => {
                anthropic_with_prompt(
                    &self.http,
                    base_url,
                    model,
                    api_key.as_deref(),
                    &mcp,
                    graph,
                    &sys_prompt,
                    &task,
                )
                .await
            }
            InferenceProvider::Harness {
                kind: HarnessKind::Plasma,
                model,
                bin,
            } => {
                let (bin, model) = (bin.as_deref(), model.as_deref());
                plasma(bin, model, &mcp, graph, &sys_prompt, &task).await
            }
            InferenceProvider::Harness { kind, model, bin } => {
                let prompt = format!("{sys_prompt}\n\n{task}");
                harness(*kind, bin.as_deref(), model.as_deref(), &mcp, &prompt).await
            }
        }?;
        let calls = mcp.calls();
        match calls.lost() {
            Some(err) => Err(err.to_owned()),
            None => Ok((out, calls)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_body_turns_reasoning_off_only_where_openai_needs_it() {
        let effort =
            |base: &str, model: &str| chat_body(base, model, &[], &[])["reasoning_effort"].clone();
        for model in ["gpt-6-luna", "gpt-5.6-luna"] {
            assert_eq!(effort("https://api.openai.com/v1", model), "none");
        }
        assert_eq!(
            effort("https://api.openai.com/v1", "gpt-4.1-mini"),
            Value::Null
        );
        assert_eq!(
            effort("http://127.0.0.1:11434/v1", "gpt-6-luna"),
            Value::Null
        );
    }

    #[test]
    fn retry_hints_come_from_the_error_body() {
        let pool = "Every account is out of quota; the earliest account is back in 59s";
        assert_eq!(retry_hint(pool), Some(Duration::from_secs(59)));
        assert_eq!(
            retry_hint("Rate limit reached. Please try again in 1.5s."),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            retry_hint("Please try again in 120ms."),
            Some(Duration::from_millis(120))
        );
        assert_eq!(retry_hint("rate limited"), None);
        assert_eq!(parse_secs(" 7 "), Some(Duration::from_secs(7)));
        assert_eq!(parse_secs("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    }

    #[test]
    fn prompt_for_learning_respects_master_and_sub_feature_toggles() {
        let disabled = LearningConfig {
            enabled: false,
            ..LearningConfig::default()
        };
        assert_eq!(prompt_for_learning(&disabled), PROMPT);

        let enabled = LearningConfig::default();
        let full = prompt_for_learning(&enabled);
        assert!(full.contains("1-shot learning"), "{full}");
        assert!(full.contains("AI-05"), "{full}");
        assert!(full.contains("corroborate_session"), "{full}");

        let only_corrections = LearningConfig {
            inferred_corroboration: false,
            ..LearningConfig::default()
        };
        let corr = prompt_for_learning(&only_corrections);
        assert!(corr.contains("1-shot learning"), "{corr}");
        assert!(!corr.contains("corroborate_session"), "{corr}");
    }

    type Envs = Vec<(String, Option<String>)>;

    #[cfg(unix)]
    fn mcp(token: Option<&str>) -> Mcp {
        Mcp::new("http://127.0.0.1:8787/", token.map(str::to_owned).into())
            .unwrap_or_else(|e| panic!("{e}"))
    }

    async fn up() -> Mcp {
        let url = crate::mcp::tests::answering().await;
        Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"))
    }

    fn built(kind: HarnessKind, token: Option<&str>) -> (Vec<String>, Envs, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-agent-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cmd = command(
            kind,
            None,
            Some("m1"),
            "http://127.0.0.1:8787/mcp",
            token,
            &dir,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let std = cmd.as_std();
        let mut args = vec![std.get_program().to_string_lossy().into_owned()];
        args.extend(std.get_args().map(|a| a.to_string_lossy().into_owned()));
        let envs = std
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(std.get_current_dir(), Some(dir.as_path()));
        (args, envs, dir)
    }

    fn env<'a>(envs: &'a [(String, Option<String>)], k: &str) -> Option<&'a Option<String>> {
        envs.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }

    fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
        let i = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("no {flag}"));
        &args[i + 1]
    }

    #[test]
    fn the_allowlist_reads_and_applies_but_never_erases_or_administers() {
        assert!(TOOLS.contains(&"batch"));
        assert!(TOOLS.contains(&"schema_get"));
        assert!(TOOLS.contains(&"ontology_get"));
        for t in TOOLS {
            for bad in [
                "forget",
                "erase",
                "delete",
                "create",
                "import",
                "bind",
                "gc",
                "projection",
                "community",
                "communities",
                "vector_put",
            ] {
                assert!(!t.contains(bad), "{t}");
            }
        }
    }

    #[test]
    fn claude_gets_only_the_superaligned_server_and_its_allowlisted_tools() {
        let (args, envs, dir) = built(HarnessKind::ClaudeCode, Some("tok"));
        assert_eq!(args[0], "claude");
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert_eq!(after(&args, "--tools"), "");
        let settings: Value = serde_json::from_str(after(&args, "--settings"))
            .unwrap_or_else(|e| panic!("settings: {e}"));
        assert_eq!(settings["disableAllHooks"], true);
        assert_eq!(settings["permissions"]["deny"], json!(["Read"]));
        assert_eq!(after(&args, "--model"), "m1");
        assert_eq!(after(&args, "--output-format"), "stream-json");
        let allowed: Vec<&str> = after(&args, "--allowedTools").split(',').collect();
        assert_eq!(allowed.len(), TOOLS.len());
        assert!(allowed.iter().all(|t| t.starts_with("mcp__superaligned__")));
        let cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(after(&args, "--mcp-config")).unwrap_or_default(),
        )
        .unwrap_or_default();
        assert_eq!(
            cfg,
            json!({"mcpServers": {"superaligned": {"type": "http", "url": "http://127.0.0.1:8787/mcp", "timeout": 180_000, "headers": {"Authorization": "Bearer tok"}}}})
        );
        let two_tries = crate::mcp::ANSWER_WITHIN * 2 + crate::mcp::REPEAT_AFTER;
        assert!(two_tries < Duration::from_millis(180_000));
        assert!(!args.iter().any(|a| a.contains("tok\"") || a == "tok"));
        assert_eq!(env(&envs, "SUPERALIGNED_TOKEN"), Some(&None));
        assert_eq!(env(&envs, "SUPERALIGNED_WORKER_TOKEN"), Some(&None));
        assert_eq!(
            env(&envs, "ACLP_CONFIG_DIR"),
            Some(&Some(dir.display().to_string()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_gets_the_server_by_url_with_a_tool_filter_and_the_token_by_env() {
        let (args, envs, dir) = built(HarnessKind::Codex, Some("tok"));
        assert_eq!(&args[..3], ["codex", "exec", "--json"]);
        assert_eq!(args.last().map(String::as_str), Some("-"));
        for c in [
            "mcp_servers.superaligned.url=\"http://127.0.0.1:8787/mcp\"".to_owned(),
            format!(
                "mcp_servers.superaligned.enabled_tools=[{}]",
                TOOLS.map(|t| format!("\"{t}\"")).join(",")
            ),
            "mcp_servers.superaligned.default_tools_approval_mode=\"approve\"".to_owned(),
            "mcp_servers.superaligned.bearer_token_env_var=\"SUPERALIGNED_MCP_TOKEN\"".to_owned(),
        ] {
            assert!(args.contains(&c), "{c} in {args:?}");
        }
        assert!(!args.iter().any(|a| a.contains("tok\"")));
        assert_eq!(env(&envs, TOKEN_ENV), Some(&Some("tok".to_owned())));
        let (args, envs, d2) = built(HarnessKind::Codex, None);
        assert!(!args.iter().any(|a| a.contains("bearer_token_env_var")));
        assert_eq!(env(&envs, TOKEN_ENV), None);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&d2);
    }

    #[test]
    fn opencode_denies_everything_but_the_allowlisted_superaligned_tools() {
        let (args, envs, dir) = built(HarnessKind::OpenCode, None);
        assert_eq!(&args[..2], ["opencode", "run"]);
        assert_eq!(after(&args, "--format"), "json");
        let cfg: Value = env(&envs, "OPENCODE_CONFIG_CONTENT")
            .and_then(Option::as_deref)
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        assert_eq!(
            cfg["mcp"]["servers"]["superaligned"],
            json!({"type": "remote", "url": "http://127.0.0.1:8787/mcp", "codemode": false})
        );
        let perms = cfg["permissions"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            perms[0],
            json!({"action": "*", "resource": "*", "effect": "deny"})
        );
        let allowed: Vec<&str> = perms[1..]
            .iter()
            .filter(|p| p["effect"] == "allow")
            .filter_map(|p| p["action"].as_str())
            .collect();
        let expected: Vec<String> = TOOLS.iter().map(|t| format!("superaligned_{t}")).collect();
        assert_eq!(allowed, expected);
        assert_eq!(after(&args, "--agent"), "build");
        assert_eq!(after(&args, "--title"), "superaligned");
        assert_eq!(cfg["plugins"], json!(["-opencode.config.instruction"]));
        assert_eq!(cfg["agents"]["build"]["system"], "");
        assert!(cfg["agents"]["build"].get("model").is_none());
        assert_eq!(cfg["agents"]["build"]["permissions"], cfg["permissions"]);
        assert_eq!(cfg["agents"]["build"]["disabled"], false);
        assert!(
            perms[1..]
                .iter()
                .all(|p| p["resource"] == "*" && p["effect"] == "allow")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_session_is_cut_into_parts_that_keep_every_turn_in_order() {
        let t = |id: &str, content: String| Turn {
            id: id.to_owned(),
            role: "user".to_owned(),
            content,
            at: "2026-11-30T10:00:00Z".to_owned(),
            workspace: None,
            workspace_path: None,
            agent_id: None,
            harness: None,
            is_group: false,
            delivered_playbook_ids: Vec::new(),
            delivered_playbook_summaries: Vec::new(),
            cloud: false,
            batch: None,
            space: None,
            retries: 0,
        };
        let turns = [
            t("a", "x".repeat(60)),
            t("b", "y".repeat(60)),
            t("c", "z".repeat(250)),
        ];
        let parts = transcript(&turns, 100);
        assert!(parts.iter().all(|p| p.len() <= 100), "{parts:?}");
        let joined = parts.concat();
        assert_eq!(joined.matches('x').count(), 60);
        assert_eq!(joined.matches('z').count(), 250);
        assert!(joined.find('x') < joined.find('y'));
        assert!(parts[0].starts_with("[2026-11-30T10:00:00Z user] xxx"));
        assert_eq!(transcript(&turns[..1], MAX_CHARS).len(), 1);
    }

    #[test]
    fn extended_harnesses_isolate_mcp_configs_and_strip_worker_secrets() {
        let (args, envs, dir) = built(HarnessKind::Antigravity, Some("tok"));
        let settings: Value = serde_json::from_str(after(&args, "--settings")).unwrap_or_default();
        assert_eq!(settings["agentMode"], "");
        assert_eq!(
            settings["permissions"]["allow"],
            json!(["mcp(superaligned_worker/*)"])
        );
        let denied = settings["permissions"]["deny"].to_string();
        for action in ["command", "unsandboxed", "read_file", "write_file"] {
            assert!(denied.contains(&format!("\"{action}(*)\"")), "{denied}");
        }
        let args: Vec<String> = args.into_iter().filter(|a| !a.starts_with('{')).collect();
        assert_eq!(
            args,
            vec![
                "agy",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--sandbox",
                "--settings",
                "--model",
                "m1",
            ]
        );
        assert!(!args.contains(&"-p".to_owned()));
        let agy_stdin = antigravity_stdin_payload("Call schema_get");
        assert!(agy_stdin.ends_with('\n'));
        let parsed_stdin: Value =
            serde_json::from_str(agy_stdin.trim()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            parsed_stdin,
            json!({"event": "user", "message": {"content": "Call schema_get"}})
        );
        let agy_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".agents/mcp_config.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        let server = &agy_cfg["mcpServers"]["superaligned_worker"];
        assert_eq!(server["serverUrl"], "http://127.0.0.1:8787/mcp");
        assert_eq!(server["headers"], json!({"Authorization": "Bearer tok"}));
        assert_eq!(server["enabledTools"], json!(TOOLS));
        for t in TOOLS {
            assert_eq!(server["tools"][t]["eager"], true, "{t}");
        }
        assert_eq!(env(&envs, "SUPERALIGNED_TOKEN"), Some(&None));
        let _ = std::fs::remove_dir_all(&dir);

        let (args, envs, dir) = built(HarnessKind::Pi, Some("secret-token-value"));
        assert_eq!(args[0], "pi");
        assert!(!args.contains(&"--no-tools".to_owned()));
        assert_eq!(after(&args, "--tools"), TOOLS.join(","));
        for off in [
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
        ] {
            assert!(args.contains(&off.to_owned()), "{off}");
        }
        for file in ["--system-prompt", "--append-system-prompt"] {
            assert_eq!(after(&args, file), "");
        }
        assert!(args.contains(&"--no-session".to_owned()));
        assert_eq!(after(&args, "--mode"), "json");
        let ext_path = after(&args, "-e");
        let ext_src = std::fs::read_to_string(ext_path).unwrap_or_default();
        assert!(ext_src.contains("http://127.0.0.1:8787/mcp"), "{ext_src}");
        assert!(ext_src.contains("pi.registerTool"), "{ext_src}");
        assert!(
            !ext_src.contains("secret-token-value"),
            "token must not be on disk"
        );
        assert_eq!(
            env(&envs, TOKEN_ENV),
            Some(&Some("secret-token-value".to_owned()))
        );
        let _ = std::fs::remove_dir_all(&dir);

        let (args, envs, dir) = built(HarnessKind::Plasma, Some("secret-token-value"));
        let own = args.iter().position(|a| a == "plasma").unwrap_or_default();
        assert_eq!(args[own + 1], "serve");
        assert!(!args.iter().any(|a| a.contains("secret-token-value")));
        assert_eq!(
            env(&envs, PLASMA_KEY_ENV),
            Some(&Some("secret-token-value".to_owned()))
        );
        assert_eq!(std::fs::read_dir(&dir).map_or(1, Iterator::count), 0);
        let _ = std::fs::remove_dir_all(&dir);

        let (args, _envs, dir) = built(HarnessKind::Cursor, Some("tok"));
        assert_eq!(args[0], "agent");
        assert_eq!(after(&args, "--output-format"), "stream-json");
        let cursor_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".cursor/mcp.json")).unwrap_or_default(),
        )
        .unwrap_or_default();
        assert_eq!(
            cursor_cfg,
            json!({"mcpServers": {"superaligned_worker": {"url": "http://127.0.0.1:8787/mcp", "headers": {"Authorization": "Bearer tok"}}}})
        );
        let rules = std::fs::read_to_string(dir.join(".cursor/cli.json")).unwrap_or_default();
        for rule in ["Shell(*)", "Read(*)", "Write(*)"] {
            assert!(rules.contains(rule), "{rules}");
        }
        let _ = std::fs::remove_dir_all(&dir);

        let (args, _envs, dir) = built(HarnessKind::Amp, None);
        assert_eq!(&args[..3], ["amp", "-x", "--stream-json"]);
        assert!(!args.iter().any(|a| a.contains("dangerously")));
        assert!(PathBuf::from(after(&args, "--mcp-config")).is_file());
        assert!(PathBuf::from(after(&args, "--settings-file")).is_file());
        assert_eq!(after(&args, "--plugin-ready-timeout"), "30");
        let plugin = std::fs::read_to_string(dir.join(".amp/plugins/only-memory.ts"));
        assert!(plugin.is_ok_and(|p| p.contains("startsWith('mcp__superaligned__')")));
        let _ = std::fs::remove_dir_all(&dir);

        let (args, envs, dir) = built(HarnessKind::Goose, Some("tok"));
        assert_eq!(&args[..3], ["goose", "run", "--no-session"]);
        assert_eq!(after(&args, "--output-format"), "stream-json");
        assert_eq!(env(&envs, "GOOSE_MODE"), Some(&Some("auto".to_owned())));
        assert_eq!(
            env(&envs, "CONTEXT_FILE_NAMES"),
            Some(&Some("[]".to_owned()))
        );
        assert_eq!(env(&envs, "XDG_CONFIG_HOME"), None);
        let _ = std::fs::remove_dir_all(&dir);

        let (args, _envs, dir) = built(HarnessKind::Copilot, Some("tok"));
        assert_eq!(args[0], "copilot");
        assert!(args.contains(&"--disable-builtin-mcps".to_owned()));
        assert_eq!(after(&args, "--allow-tool"), "superaligned");
        assert!(args.contains(&"--no-custom-instructions".to_owned()));
        let offered = args
            .iter()
            .find_map(|a| a.strip_prefix("--available-tools="))
            .unwrap_or_default();
        assert!(offered.split(',').all(|t| t.starts_with("superaligned-")));
        assert_eq!(offered.split(',').count(), TOOLS.len());
        assert!(after(&args, "--additional-mcp-config").starts_with('@'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_provider_reports_a_tool_call_in_its_own_output() {
        let h = |kind| InferenceProvider::Harness {
            kind,
            model: None,
            bin: None,
        };
        let t = "schema_get";
        assert!(called(
            &h(HarnessKind::ClaudeCode),
            r#"{"type":"tool_use","name":"mcp__superaligned__schema_get"}"#,
            t
        ));
        assert!(!called(
            &h(HarnessKind::ClaudeCode),
            r#"{"tools":["mcp__superaligned__schema_get"]}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Codex),
            r#"{"type":"mcp_tool_call","server":"superaligned","tool":"schema_get"}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::OpenCode),
            r#"{"part":{"tool":"superaligned_schema_get"}}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Pi),
            r#"{"type":"tool_execution_start","toolName":"schema_get"}"#,
            t
        ));
        assert!(called(&h(HarnessKind::Plasma), "schema_get\nbatch\n", t));
        assert!(called(
            &h(HarnessKind::Antigravity),
            r#"{"type":"tool_use","name":"schema_get"}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Antigravity),
            r#"{"type":"tool_use","name":"mcp_superaligned_worker_schema_get"}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Copilot),
            r#"{"type":"tool.execution_start","data":{"toolCallId":"c1","toolName":"superaligned-schema_get"}}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Cursor),
            r#"{"type":"tool_use","tool_name":"superaligned_schema_get"}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Cursor),
            r#"{"type":"tool_use","name":"mcp__superaligned_worker__schema_get"}"#,
            t
        ));
        assert!(!called(
            &h(HarnessKind::Cursor),
            r#"{"tools":["schema_get"]}"#,
            t
        ));
        assert!(called(&InferenceProvider::Passthrough, "schema_get\n", t));
        assert!(!called(&h(HarnessKind::OpenCode), "done", t));
    }

    #[test]
    fn opencode_v2_called_detects_completed_execute_invocations_and_rejects_spoofs() {
        let provider = InferenceProvider::Harness {
            kind: HarnessKind::OpenCode,
            model: None,
            bin: None,
        };
        let tool = "schema_get";

        assert!(called(
            &provider,
            r#"{"type":"tool_use","part":{"tool":"superaligned_schema_get","state":{"status":"completed"}}}"#,
            tool
        ));

        let v2_input_code = concat!(
            r#"{"type":"step_start","part":{}}"#,
            "\n",
            r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"const ont = await tools.superaligned.schema_get({ graph: 'default' });\nreturn ont;"}}}}"#,
            "\n",
            r#"{"type":"step_finish","part":{"reason":"stop"}}"#
        );
        assert!(called(&provider, v2_input_code, tool));

        let v2_whitespace_call = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"await tools.superaligned.schema_get ({ graph: 'default' })"}}}}"#;
        assert!(called(&provider, v2_whitespace_call, tool));

        let v2_optional_call = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"await tools.superaligned.schema_get?.({ graph: 'default' })"}}}}"#;
        assert!(called(&provider, v2_optional_call, tool));

        let v2_raw_input_json = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","rawInput":"{\"code\":\"await tools.superaligned.schema_get({})\"}"}}}"#;
        assert!(called(&provider, v2_raw_input_json, tool));

        let v2_raw_input_js = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","rawInput":"await tools.superaligned.schema_get({})"}}}"#;
        assert!(called(&provider, v2_raw_input_js, tool));

        let v2_prefix_then_real = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"tools.superaligned.schema_get_extra(); await tools.superaligned.schema_get({});"}}}}"#;
        assert!(called(&provider, v2_prefix_then_real, tool));

        let text_spoof = r#"{"type":"text","part":{"type":"text","text":"I called tools.superaligned.schema_get({ graph: 'default' })"}}"#;
        assert!(!called(&provider, text_spoof, tool));

        let errored_execute = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"error","input":{"code":"await tools.superaligned.schema_get({ graph: 'default' })"},"error":"permission denied"}}}"#;
        assert!(!called(&provider, errored_execute, tool));

        let running_execute = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"running","input":{"code":"await tools.superaligned.schema_get({ graph: 'default' })"}}}}"#;
        assert!(!called(&provider, running_execute, tool));

        let non_execute_tool = r#"{"type":"tool_use","part":{"tool":"search","state":{"status":"completed","input":{"code":"await tools.superaligned.schema_get({ graph: 'default' })"}}}}"#;
        assert!(!called(&provider, non_execute_tool, tool));

        let prefix_mismatch = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"await tools.superaligned.schema_get_extra({ graph: 'default' })"}}}}"#;
        assert!(!called(&provider, prefix_mismatch, tool));

        let batch_prefix_mismatch = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"await tools.superaligned.batch_extra({ graph: 'default' })"}}}}"#;
        assert!(!called(&provider, batch_prefix_mismatch, "batch"));

        let receiver_mismatch = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"await other.tools.superaligned.schema_get({}); mytools.superaligned.schema_get({});"}}}}"#;
        assert!(!called(&provider, receiver_mismatch, tool));

        let non_call_ref = r#"{"type":"tool_use","part":{"tool":"execute","state":{"status":"completed","input":{"code":"const fnRef = tools.superaligned.schema_get; console.log(fnRef);"}}}}"#;
        assert!(!called(&provider, non_call_ref, tool));
    }

    #[test]
    fn resolves_bare_program_via_path_and_pathext_and_keeps_explicit_paths() {
        let root = std::env::temp_dir().join(format!(
            "superaligned-agent-resolve-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(&first).unwrap_or_else(|e| panic!("mkdir first: {e}"));
        std::fs::create_dir_all(&second).unwrap_or_else(|e| panic!("mkdir second: {e}"));

        let copilot_cmd = first.join("copilot.cmd");
        let codex_cmd = second.join("codex.cmd");
        let codex_exe = second.join("codex.exe");
        std::fs::write(&copilot_cmd, b"@echo off\r\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&codex_cmd, b"@echo off\r\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&codex_exe, b"exe").unwrap_or_else(|e| panic!("{e}"));

        let dirs = vec![first.clone(), second.clone()];
        assert_eq!(
            resolve_program_with_dirs("copilot", &dirs, None),
            copilot_cmd
        );
        assert_eq!(
            resolve_program_with_dirs("codex", &dirs, Some(".COM;.EXE;.BAT;.CMD")),
            codex_exe
        );
        assert_eq!(
            resolve_program_with_dirs("codex", &dirs, Some(".CMD;.EXE")),
            codex_cmd
        );
        assert_eq!(
            resolve_program_with_dirs("missing", &dirs, None),
            PathBuf::from("missing")
        );
        assert_eq!(
            resolve_program_with_dirs("copilot.cmd", &dirs, None),
            PathBuf::from("copilot.cmd")
        );
        assert_eq!(
            resolve_program_with_dirs(r"C:\tools\copilot", &dirs, None),
            PathBuf::from(r"C:\tools\copilot")
        );
        assert_eq!(
            resolve_program_with_dirs("/usr/local/bin/copilot", &dirs, None),
            PathBuf::from("/usr/local/bin/copilot")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_goose_recipe_holds_only_our_tools_and_the_session_as_plain_text() {
        let text = "a {{ x }} {% include 'y' %} {# z #}\nextensions: \"b\" \\";
        let raw = goose_recipe("http://127.0.0.1:1/mcp", Some("tok"), text);
        for tag in ["{{", "{%", "{#"] {
            assert!(!raw.contains(tag), "{raw}");
        }
        let recipe: Value = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}: {raw}"));
        assert_eq!(recipe["prompt"], text);
        assert_eq!(
            recipe["extensions"],
            json!([{
                "type": "streamable_http",
                "name": "superaligned",
                "description": "superaligned",
                "uri": "http://127.0.0.1:1/mcp",
                "available_tools": TOOLS,
                "headers": {"Authorization": "Bearer tok"},
            }])
        );
        let odd = "\u{7f}\u{80}\u{85}\u{9f}\u{2028}\u{2029}\u{feff}\u{fffe}\u{ffff}";
        let text = format!("\0\u{1b}[31mé\u{a0}\u{1f600}{odd}");
        let raw = goose_recipe("u", None, &text);
        assert!(!raw.contains(|c| c < ' ' || odd.contains(c)), "{raw:?}");
        assert!(raw.contains("é\u{a0}\u{1f600}"), "{raw:?}");
        let recipe: Value = serde_json::from_str(&raw).unwrap_or_default();
        assert_eq!(recipe["prompt"], text);
        let open: Value = serde_json::from_str(&goose_recipe("u", None, "a")).unwrap_or_default();
        assert_eq!(open["extensions"][0]["headers"], Value::Null);
    }

    #[test]
    fn a_mention_of_a_file_is_broken_and_other_uses_of_the_sign_stay() {
        for (text, want) in [
            ("see @/a/b.png", "see @ /a/b.png"),
            ("(@~/x) @./y @../z", "(@ ~/x) @ ./y @ ../z"),
            ("@\"/a b/c\" @'/a'", "@ \"/a b/c\" @ '/a'"),
            ("@$HOME/x @%APPDATA%", "@ $HOME/x @ %APPDATA%"),
            (r"@C:\x.png @\\host\x", r"@ C:\x.png @ \\host\x"),
            ("@@/a", "@@ /a"),
            (
                "@c/../../../a.png (@c\\..\\..\\a.png)",
                "@ c/../../../a.png (@ c\\..\\..\\a.png)",
            ),
            ("@@#1/../../a", "@ @ #1/../../a"),
            ("@rob... see a/../b", "@rob... see a/../b"),
            (
                "rob@example.com @types/node é@",
                "rob@example.com @types/node é@",
            ),
        ] {
            assert_eq!(without_mentions(text), want);
        }
    }

    #[test]
    fn windows_copilot_prompt_flattens_newlines_only_for_batch_wrappers() {
        let multiline = "Line 1\r\nLine 2\nLine 3\rLine 4";
        assert_eq!(
            normalize_windows_copilot_prompt(Path::new(r"C:\npm\copilot.cmd"), multiline),
            "Line 1 Line 2 Line 3 Line 4"
        );
        assert_eq!(
            normalize_windows_copilot_prompt(Path::new(r"C:\npm\COPILOT.BAT"), multiline),
            "Line 1 Line 2 Line 3 Line 4"
        );
        assert_eq!(
            normalize_windows_copilot_prompt(Path::new(r"C:\bin\copilot.exe"), multiline),
            multiline
        );
        assert_eq!(
            normalize_windows_copilot_prompt(Path::new("/usr/bin/copilot"), multiline),
            multiline
        );
        assert_eq!(
            normalize_windows_copilot_prompt(Path::new(r"C:\npm\copilot.cmd"), "single line"),
            "single line"
        );
        #[cfg(not(windows))]
        assert_eq!(
            copilot_prompt(Path::new("/tmp/copilot.cmd"), multiline),
            multiline
        );
    }

    #[test]
    fn prompt_marks_subagent_and_single_task_orders_as_task_scoped() {
        assert!(PROMPT.contains("subagent, Task, or automation session"));
        assert!(PROMPT.contains("imperative orders for a single task"));
        assert!(PROMPT.contains("are task-scoped"));
    }

    #[test]
    fn prompt_guides_org_and_user_scope_for_operational_pointers() {
        assert!(PROMPT.contains("Shared operational pointers"));
        assert!(PROMPT.contains("scope=\"org\""));
        assert!(PROMPT.contains("scope=\"user\""));
    }

    #[test]
    fn prompt_limits_supersede_by_key_to_attributes_with_one_current_value() {
        assert_eq!(PROMPT.matches("supersede_by_key").count(), 1);
        assert!(PROMPT.contains(
            "supersede_by_key only when the attribute holds one current value and the new value replaces it"
        ));
        assert!(PROMPT.contains(
            "the same entity_ref, the same workspace, and exactly the same structured_attributes keys"
        ));
        assert!(PROMPT.contains(
            "When an attribute can hold several values at once (such as members, allergies, or supported languages), use a plain write to add a value, write with supersedes set to the old memory id to replace one value, and retract to remove one."
        ));
    }

    #[test]
    fn prompt_add_links_uses_target_id_schema() {
        assert!(PROMPT.contains("add_links"));
        assert!(PROMPT.contains("\"targetId\""));
        assert!(!PROMPT.contains("\"target\":"));
        assert!(!PROMPT.contains("\"type\":\"uses\""));
    }

    #[test]
    fn transcript_redacts_secrets_before_sending_to_extraction_model() {
        let api_key = format!("{}{}", "sk-", "abcdefghij0123456789xy");
        let db_val = "dbval99";
        let turns = vec![
            Turn {
                id: "t1".to_owned(),
                role: "user".to_owned(),
                content: format!(
                    "Set VARCO_MASTER_KEY=mk_live_998877 and postgres://superaligned:{db_val}@db:5432/superaligned"
                ),
                at: "2026-12-09T10:00:00Z".to_owned(),
                workspace: Some("superaligned".to_owned()),
                workspace_path: None,
                agent_id: None,
                harness: None,
                is_group: false,
                delivered_playbook_ids: Vec::new(),
                delivered_playbook_summaries: Vec::new(),
                cloud: false,
                batch: None,
                space: None,
                retries: 0,
            },
            Turn {
                id: "t2".to_owned(),
                role: "assistant".to_owned(),
                content: format!("Used Authorization: Bearer tok-live-4455 with {api_key}"),
                at: "2026-12-09T10:00:01Z".to_owned(),
                workspace: Some("superaligned".to_owned()),
                workspace_path: None,
                agent_id: None,
                harness: None,
                is_group: false,
                delivered_playbook_ids: Vec::new(),
                delivered_playbook_summaries: Vec::new(),
                cloud: false,
                batch: None,
                space: None,
                retries: 0,
            },
        ];
        let parts = transcript(&turns, MAX_CHARS);
        assert_eq!(parts.len(), 1);
        let body = &parts[0];
        for secret in ["mk_live_998877", db_val, "tok-live-4455", api_key.as_str()] {
            assert!(
                !body.contains(secret),
                "secret leaked in transcript: {body}"
            );
        }
        assert!(body.contains("VARCO_MASTER_KEY=[REDACTED]"), "{body}");
        assert!(
            body.contains("postgres://superaligned:[REDACTED]@db:5432/superaligned"),
            "{body}"
        );
        assert!(body.contains("Authorization: Bearer [REDACTED]"), "{body}");
    }

    #[cfg(unix)]
    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: i32) -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(u32::try_from(code).unwrap_or(1))
    }

    #[test]
    fn non_zero_exit_extracts_opencode_and_harness_json_errors_when_stderr_is_empty() {
        let opencode_stdout = concat!(
            r#"{"type":"error","timestamp":1775645000,"sessionID":"ses_123","#,
            r#""error":{"type":"provider.no-route","message":"Model unavailable: varco/deepseek-v4.1-flash"}}"#,
            "\n"
        );
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            opencode_stdout.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.starts_with("opencode exited with "), "{err}");
        assert!(
            err.contains("provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"),
            "{err}"
        );
        assert!(!err.ends_with(':'), "{err}");

        let opencode_named = r#"{"type":"error","error":{"name":"APIError","data":{"message":"429 Too Many Requests","statusCode":429}}}"#;
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            opencode_named.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.contains("APIError: 429 Too Many Requests"), "{err}");

        let claude_err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"Invalid API key"}"#;
        let err = evaluate_harness_output(
            "claude-code",
            exit_status(1),
            claude_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.contains("Invalid API key"), "{err}");

        let codex_err = r#"{"type":"turn.failed","error":{"message":"exceeded retry limit, last status: 503 Service Unavailable"}}"#;
        let err = evaluate_harness_output("codex", exit_status(1), codex_err.as_bytes(), b"", None)
            .err()
            .unwrap_or_else(|| panic!("expected error"));
        assert!(
            err.contains("exceeded retry limit, last status: 503 Service Unavailable"),
            "{err}"
        );

        let quota_err = r#"{"type":"result","status":"error","error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Quota exceeded"}}"#;
        let err = evaluate_harness_output(
            "antigravity",
            exit_status(1),
            quota_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(
            err.contains("429 RESOURCE_EXHAUSTED: Quota exceeded"),
            "{err}"
        );

        let copilot_err = r#"{"type":"session.error","data":{"errorType":"authentication","message":"Not logged in"}}"#;
        let err =
            evaluate_harness_output("copilot", exit_status(1), copilot_err.as_bytes(), b"", None)
                .err()
                .unwrap_or_else(|| panic!("expected error"));
        assert!(err.contains("authentication: Not logged in"), "{err}");

        let pretty_json = "{\n  \"error\": {\n    \"type\": \"invalid_request\",\n    \"message\": \"Unknown model\"\n  }\n}\n";
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            pretty_json.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.contains("invalid_request: Unknown model"), "{err}");

        let raw_data_meta =
            r#"{"type":"error","data":{"requestId":"req-secret-42","headers":{"x-key":"abc"}}}"#;
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            raw_data_meta.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(!err.contains("req-secret-42"), "{err}");
        assert!(!err.contains("x-key"), "{err}");
        assert!(err.ends_with(": error"), "{err}");

        let direct_beats_data = r#"{"type":"error","data":{"requestId":"r1","status":"ok"},"message":"upstream timeout"}"#;
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            direct_beats_data.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.ends_with(": upstream timeout"), "{err}");
    }

    #[test]
    fn non_zero_exit_handles_plain_stderr_combined_stdout_json_privacy_and_bounded_fallback() {
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            b"",
            b"permission denied\n",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(err.ends_with(": permission denied"), "{err}");

        let opencode_stdout = r#"{"type":"error","error":{"type":"provider.no-route","message":"Model unavailable: m1"}}"#;
        let combined = evaluate_harness_output(
            "opencode",
            exit_status(1),
            opencode_stdout.as_bytes(),
            b"WARN: fallback route disabled\n",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(
            combined.contains("WARN: fallback route disabled"),
            "{combined}"
        );
        assert!(
            combined.contains("provider.no-route: Model unavailable: m1"),
            "{combined}"
        );

        let deduped = evaluate_harness_output(
            "opencode",
            exit_status(1),
            opencode_stdout.as_bytes(),
            b"provider.no-route: Model unavailable: m1\n",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert_eq!(
            deduped
                .matches("provider.no-route: Model unavailable: m1")
                .count(),
            1,
            "{deduped}"
        );

        let normal_json_transcript = concat!(
            r#"{"type":"step_start","part":{}}"#,
            "\n",
            r#"{"type":"text","part":{"type":"text","text":"PRIVATE_USER_TRANSCRIPT_SECRET_999"}}"#,
            "\n"
        );
        let no_leak = evaluate_harness_output(
            "opencode",
            exit_status(1),
            normal_json_transcript.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(
            !no_leak.contains("PRIVATE_USER_TRANSCRIPT_SECRET_999"),
            "{no_leak}"
        );
        assert!(
            no_leak.ends_with(": no error detail in JSON stream"),
            "{no_leak}"
        );

        let long_prefix = "é".repeat(MAX_STDOUT_SNIPPET_CHARS + 120);
        let long_stdout = format!("{long_prefix}\nfatal: upstream proxy refused connection\n");
        let fallback = evaluate_harness_output(
            "opencode",
            exit_status(1),
            long_stdout.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        let detail = fallback
            .split_once(": ")
            .and_then(|(_, rest)| rest.split_once(": "))
            .map_or(fallback.as_str(), |(_, tail)| tail);
        assert!(detail.starts_with("..."), "{fallback}");
        assert!(
            detail.ends_with("fatal: upstream proxy refused connection"),
            "{fallback}"
        );
        assert!(
            detail.chars().count() <= MAX_STDOUT_SNIPPET_CHARS,
            "{fallback}"
        );

        let empty = evaluate_harness_output("opencode", exit_status(1), b"   \n", b"  \t ", None)
            .err()
            .unwrap_or_else(|| panic!("expected error"));
        assert!(empty.ends_with(": no output"), "{empty}");
    }

    #[test]
    fn redacts_mcp_token_bearer_and_authorization_secrets_from_errors_and_hints() {
        let token = "mcp-secret-token-7788";
        let stdout_err = format!(
            r#"{{"type":"error","error":{{"type":"auth","message":"rejected {token} with Authorization: Bearer live-bearer-9911 and authorization=raw-secret-2233"}}}}"#
        );
        let err = evaluate_harness_output(
            "opencode",
            exit_status(1),
            stdout_err.as_bytes(),
            b"",
            Some(token),
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(!err.contains(token), "{err}");
        assert!(!err.contains("live-bearer-9911"), "{err}");
        assert!(!err.contains("raw-secret-2233"), "{err}");
        assert!(err.contains("Authorization: Bearer ***"), "{err}");
        assert!(err.contains("authorization=***"), "{err}");

        let err_zero = evaluate_harness_output(
            "opencode",
            exit_status(0),
            stdout_err.as_bytes(),
            b"",
            Some(token),
        )
        .err()
        .unwrap_or_else(|| panic!("expected error"));
        assert!(!err_zero.contains(token), "{err_zero}");
        assert!(!err_zero.contains("live-bearer-9911"), "{err_zero}");

        let plain_hint = format!(
            "HTTP 401 \"Authorization\": \"Basic dXNlcjpwYXNz\" Bearer solo-tok-55 {token}"
        );
        let hint = extract_harness_output_hint(&plain_hint, Some(token))
            .unwrap_or_else(|| panic!("expected hint"));
        assert!(!hint.contains("dXNlcjpwYXNz"), "{hint}");
        assert!(!hint.contains("solo-tok-55"), "{hint}");
        assert!(!hint.contains(token), "{hint}");
        assert!(hint.contains("Basic ***"), "{hint}");
        assert!(hint.contains("Bearer ***"), "{hint}");
    }

    #[test]
    fn zero_exit_fails_on_unrecovered_fatal_json_error_events_and_preserves_prior_error_detail() {
        let opencode_err = concat!(
            r#"{"type":"step_start","sessionID":"ses_1","part":{}}"#,
            "\n",
            r#"{"type":"error","timestamp":1775645000,"sessionID":"ses_1","error":{"type":"provider.no-route","message":"Model unavailable: varco/deepseek-v4.1-flash"}}"#,
            "\n"
        );
        let err = evaluate_harness_output(
            "opencode",
            exit_status(0),
            opencode_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected fatal stream error on exit 0"));
        assert_eq!(
            err,
            "opencode failed: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"
        );

        let opencode_late_err = concat!(
            r#"{"type":"step_finish","part":{"reason":"stop"}}"#,
            "\n",
            r#"{"type":"error","error":{"type":"provider.no-route","message":"Model unavailable"}}"#,
            "\n"
        );
        let err = evaluate_harness_output(
            "opencode",
            exit_status(0),
            opencode_late_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected late error to fail"));
        assert!(
            err.contains("provider.no-route: Model unavailable"),
            "{err}"
        );

        let copilot_session_then_result = concat!(
            r#"{"type":"session.error","data":{"errorType":"authentication","message":"Token expired"}}"#,
            "\n",
            r#"{"type":"result","exitCode":1}"#,
            "\n"
        );
        let err = evaluate_harness_output(
            "copilot",
            exit_status(0),
            copilot_session_then_result.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected copilot error"));
        assert_eq!(err, "copilot failed: authentication: Token expired");

        let copilot_session_then_idle = concat!(
            r#"{"type":"session.error","data":{"errorType":"provider","message":"Model unavailable"}}"#,
            "\n",
            r#"{"type":"session.idle"}"#,
            "\n"
        );
        let err = evaluate_harness_output(
            "copilot",
            exit_status(0),
            copilot_session_then_idle.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected session.idle not to clear session.error"));
        assert_eq!(err, "copilot failed: provider: Model unavailable");

        let result_success_false = r#"{"type":"result","success":false,"message":"model refused"}"#;
        let err = evaluate_harness_output(
            "claude-code",
            exit_status(0),
            result_success_false.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected success:false to fail"));
        assert_eq!(err, "claude-code failed: model refused");

        let result_session_err =
            r#"{"type":"result","session":{"error":{"message":"session aborted"}}}"#;
        let err = evaluate_harness_output(
            "copilot",
            exit_status(0),
            result_session_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected session.error in result to fail"));
        assert_eq!(err, "copilot failed: session aborted");

        let result_errors_only = r#"{"type":"result","errors":["Quota exhausted"]}"#;
        let err = evaluate_harness_output(
            "claude-code",
            exit_status(0),
            result_errors_only.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected truthy errors array in result to fail"));
        assert_eq!(err, "claude-code failed: Quota exhausted");

        let camel_is_error = r#"{"type":"complete","isError":true,"message":"camelCase error"}"#;
        let err = evaluate_harness_output(
            "goose",
            exit_status(0),
            camel_is_error.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected camelCase isError to fail"));
        assert_eq!(err, "goose failed: camelCase error");

        let claude_err = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"errors":["Reached max turns"]}"#;
        let err = evaluate_harness_output(
            "claude-code",
            exit_status(0),
            claude_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected claude result error to fail"));
        assert_eq!(err, "claude-code failed: Reached max turns");

        let codex_err = r#"{"type":"turn.failed","error":{"message":"stream disconnected"}}"#;
        let err = evaluate_harness_output("codex", exit_status(0), codex_err.as_bytes(), b"", None)
            .err()
            .unwrap_or_else(|| panic!("expected codex turn.failed to fail"));
        assert_eq!(err, "codex failed: stream disconnected");

        let severity_err = r#"{"type":"error","severity":"error","message":"API key invalid"}"#;
        let err = evaluate_harness_output(
            "antigravity",
            exit_status(0),
            severity_err.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected severity error to fail"));
        assert_eq!(err, "antigravity failed: API key invalid");

        let pi_err = concat!(
            r#"{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"401 Unauthorized"}}"#,
            "\n",
            r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"error","errorMessage":"401 Unauthorized"}]}"#,
            "\n"
        );
        let err = evaluate_harness_output("pi", exit_status(0), pi_err.as_bytes(), b"", None)
            .err()
            .unwrap_or_else(|| panic!("expected pi error to fail"));
        assert_eq!(err, "pi failed: 401 Unauthorized");

        let pi_aborted =
            r#"{"type":"message_end","message":{"role":"assistant","stopReason":"aborted"}}"#;
        let err = evaluate_harness_output("pi", exit_status(0), pi_aborted.as_bytes(), b"", None)
            .err()
            .unwrap_or_else(|| panic!("expected pi aborted to fail"));
        assert_eq!(err, "pi failed: assistant aborted");

        let kind_err = r#"{"kind":"error","message":"kind-tagged failure"}"#;
        let err = evaluate_harness_output("plasma", exit_status(0), kind_err.as_bytes(), b"", None)
            .err()
            .unwrap_or_else(|| panic!("expected kind error to fail"));
        assert_eq!(err, "plasma failed: kind-tagged failure");

        let multiline_json_array = concat!(
            "[\n",
            "  {\n",
            "    \"type\": \"error\",\n",
            "    \"error\": {\n",
            "      \"type\": \"provider.no-route\",\n",
            "      \"message\": \"Model unavailable in array\"\n",
            "    }\n",
            "  },\n",
            "  {\"type\": \"step_start\", \"part\": {}}\n",
            "]\n"
        );
        let err = evaluate_harness_output(
            "opencode",
            exit_status(0),
            multiline_json_array.as_bytes(),
            b"",
            None,
        )
        .err()
        .unwrap_or_else(|| panic!("expected multi-line JSON array error to fail"));
        assert_eq!(
            err,
            "opencode failed: provider.no-route: Model unavailable in array"
        );

        let standalone_err = r#"{"error":"upstream gateway unreachable"}"#;
        let err =
            evaluate_harness_output("amp", exit_status(0), standalone_err.as_bytes(), b"", None)
                .err()
                .unwrap_or_else(|| panic!("expected top-level error object to fail"));
        assert_eq!(err, "amp failed: upstream gateway unreachable");
    }

    #[cfg(unix)]
    fn program(name: &str, script: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-{name}-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let text = format!("#!/bin/sh\ndir=$(dirname \"$0\")\n{script}");
        crate::fake::program(&dir.join(name), &text);
        dir
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn opencode_runs_only_with_a_model_that_the_person_chose() {
        let dir = program(
            "opencode",
            r#"case $1 in
api) case $4 in /api/session*) cat "$dir/sessions" ;; *) cat "$dir/docs" ;; esac ;;
debug) cat "$dir/agents" ;;
*) cat >/dev/null; printf '%s\n' "$@" >"$dir/args"; echo '{"type":"text"}' ;;
esac
"#,
        );
        let bin = dir.join("opencode").to_string_lossy().into_owned();
        let put = |name: &str, doc: Value| {
            std::fs::write(dir.join(name), doc.to_string()).unwrap_or_else(|e| panic!("{e}"));
        };
        let global = json!({"providerID": "acme", "model": "main", "variant": "high"});
        let on = |id: &str| json!({"providerID": "own", "id": id});
        put("sessions", json!({"data": [], "cursor": {}}));
        for (info, build, named, want) in [
            (json!({"model": global}), None, None, Some("acme/main#high")),
            (json!({"model": global}), Some("x"), None, Some("own/x")),
            (
                json!({"model": global, "default_agent": "mine"}),
                Some("x"),
                None,
                Some("own/y"),
            ),
            (json!({}), Some("x"), None, Some("own/x")),
            (json!({}), None, None, None),
            (json!({}), None, Some("acme/named"), Some("acme/named")),
        ] {
            let _ = std::fs::remove_file(dir.join("args"));
            put(
                "docs",
                json!([{"info": {"model": on("old")}}, {"type": "directory"}, {"info": info}]),
            );
            if info["model"].is_null() {
                put("docs", json!([{"info": info}]));
            }
            let mut agents = vec![
                json!({"id": "build"}),
                json!({"id": "mine", "model": on("y")}),
            ];
            if let Some(id) = build {
                agents[0]["model"] = on(id);
            }
            put("agents", json!(agents));
            let res = harness(HarnessKind::OpenCode, Some(&bin), named, &up().await, "hi").await;
            let args = std::fs::read_to_string(dir.join("args")).unwrap_or_default();
            let args: Vec<String> = args.lines().map(str::to_owned).collect();
            match want {
                Some(model) => {
                    assert!(res.is_ok(), "{res:?}");
                    assert_eq!(after(&args, "--model"), model);
                }
                None => {
                    assert!(res.is_err_and(|e| e.contains("no model that you chose")));
                    assert!(args.is_empty(), "{args:?}");
                }
            }
        }

        let ran = |model: &str, dir: &str| {
            json!({
                "model": {"providerID": "own", "id": model, "variant": "default"},
                "location": {"directory": dir},
            })
        };
        let killed = ran("ours", "/tmp/superaligned-worker-agent-1");
        for (sessions, want) in [
            (
                json!([killed, ran("z", "/work"), ran("old", "/work")]),
                Some("own/z"),
            ),
            (json!([{"id": "s"}, ran("z", "/work")]), Some("own/z")),
            (json!([killed]), None),
        ] {
            let _ = std::fs::remove_file(dir.join("args"));
            put("docs", json!([]));
            put("agents", json!([{"id": "build"}]));
            put("sessions", json!({"data": sessions, "cursor": {}}));
            let res = harness(HarnessKind::OpenCode, Some(&bin), None, &up().await, "hi").await;
            let args = std::fs::read_to_string(dir.join("args")).unwrap_or_default();
            let args: Vec<String> = args.lines().map(str::to_owned).collect();
            assert_eq!(res.is_ok(), want.is_some(), "{res:?}");
            let model = args.iter().skip_while(|a| *a != "--model").nth(1);
            assert_eq!(model.map(String::as_str), want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn goose_gets_no_path_of_a_picture_and_other_text_as_it_was() {
        let dir = program(
            "goose",
            r#"while [ $# -gt 0 ]; do [ "$1" = --recipe ] && cp "$2" "$dir/recipe"; shift; done
"#,
        );
        let bin = dir.join("goose").to_string_lossy().into_owned();
        let at = dir.join("é b").to_string_lossy().into_owned();
        std::fs::create_dir_all(&at).unwrap_or_else(|e| panic!("{e}"));
        for name in ["c.PNG", "c.jpg", "c.jpeg", "c.txt", r"a\b c.png"] {
            std::fs::write(dir.join("é b").join(name), "").unwrap_or_else(|e| panic!("{e}"));
        }
        let escaped = at.replace(' ', r"\ ");
        for (text, want) in [
            (
                format!("see {at}/c.PNG here"),
                format!("see {at}/c. PNG here"),
            ),
            (format!("\"{at}/c.jpg\""), format!("\"{at}/c. jpg\"")),
            (format!(r"{at}/a\b\ c.png"), format!(r"{at}/a\b\ c. png")),
            (
                format!("{at}/\u{e0041}c.P\u{e007f}NG"),
                format!("{at}/c. PNG"),
            ),
            (
                format!("{}/c.PNG", at.replace('é', "e\u{301}")),
                format!("{at}/c. PNG"),
            ),
            (
                format!("{}/c.PNG", at.replace('é', "e\u{e0001}\u{301}")),
                format!("{at}/c. PNG"),
            ),
            (format!("'{at}/c.jpeg'"), format!("'{at}/c. jpeg'")),
            (format!("{escaped}/c.PNG"), format!("{escaped}/c. PNG")),
            (
                format!("{at}/c.txt and assets/icon.PNG"),
                format!("{at}/c.txt and assets/icon.PNG"),
            ),
            (
                format!("{at}/gone.png https://example.com/a.png"),
                format!("{at}/gone.png https://example.com/a.png"),
            ),
        ] {
            let res = harness(HarnessKind::Goose, Some(&bin), None, &up().await, &text).await;
            assert!(res.is_ok(), "{res:?}");
            let raw = std::fs::read_to_string(dir.join("recipe")).unwrap_or_default();
            let recipe: Value = serde_json::from_str(&raw).unwrap_or_default();
            assert_eq!(recipe["prompt"], want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn goose_gets_only_the_names_of_the_skills_of_the_person() {
        let dir = program(
            "goose",
            r#"if [ "$1" = skills ]; then
  echo 'Name       | Description  | Description tokens | Content tokens | Location'
  echo 'deploy     | How | why    | 2                  | 9              | /home/me/.agents/skills/deploy'
  echo 'it"s: mine | How we do it | 2                  | 9              | /home/me/.claude/skills/mine'
  exit
fi
cat .agents/skills/*/SKILL.md >"$dir/skills"
echo '{"type":"complete"}'
"#,
        );
        let bin = dir.join("goose").to_string_lossy().into_owned();
        let res = harness(HarnessKind::Goose, Some(&bin), None, &up().await, "hello").await;
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("skills")).unwrap_or_default(),
            ["deploy", "it\\\"s: mine"]
                .map(|name| format!("---\nname: \"{name}\"\ndescription: \"\"\n---\n"))
                .concat()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn goose_runs_without_the_list_of_skills_only_when_it_is_too_old_for_it() {
        let run = async |says: &str| {
            let dir = program(
                "goose",
                &format!(
                    "if [ \"$1\" = skills ]; then {says}; fi\n: >\"$dir/ran\"\necho '{{\"type\":\"complete\"}}'\n"
                ),
            );
            let bin = dir.join("goose").to_string_lossy().into_owned();
            let res = harness(HarnessKind::Goose, Some(&bin), None, &up().await, "hello").await;
            let ran = dir.join("ran").exists();
            let _ = std::fs::remove_dir_all(&dir);
            (res.err(), ran)
        };
        let old = "echo \"error: unrecognized subcommand 'skills'\" >&2; exit 2";
        assert_eq!(run(old).await, (None, true));
        for (says, why) in [
            (
                "echo 'cannot read config.yaml' >&2; exit 1",
                "cannot read config.yaml",
            ),
            (
                "echo 'Name | Description'; echo 'a | SECRET'; kill -9 $$",
                "signal: 9",
            ),
        ] {
            let (err, ran) = run(says).await;
            let err = err.unwrap_or_default();
            assert!(err.starts_with("goose skills list "), "{err}");
            assert!(err.contains(why) && !err.contains("SECRET"), "{err}");
            assert!(!ran, "{says}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn copilot_gets_no_mention_of_a_file() {
        let dir = program(
            "copilot",
            r#"while [ $# -gt 0 ]; do [ "$1" = -p ] && printf %s "$2" >"$dir/text"; shift; done
"#,
        );
        let bin = dir.join("copilot").to_string_lossy().into_owned();
        let text = "@/a/b.png @c/../../../a.png @c\u{85}/../a.png @types/node rob@example.com";
        let res = harness(HarnessKind::Copilot, Some(&bin), None, &up().await, text).await;
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("text")).unwrap_or_default(),
            "@ /a/b.png @ c/../../../a.png @ c\u{85}/../a.png @types/node rob@example.com"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn amp_keeps_the_server_of_the_person_and_no_other_mcp_server() {
        let home = std::env::temp_dir().join(format!(
            "superaligned-amp-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let dir = home.join(".config/amp");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let env = aclp_hooks::HookEnv::with_paths(&home, &home);
        let put = |name: &str, text: &str| {
            std::fs::write(dir.join(name), text).unwrap_or_else(|e| panic!("{e}"));
        };
        let url = "http://127.0.0.1:1/mcp";
        let plain = amp_settings(&env, url).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(plain["amp.url"], Value::Null);
        assert_eq!(
            plain["amp.mcpPermissions"],
            json!([
                {"matches": {"url": url}, "action": "allow"},
                {"matches": {"url": "*"}, "action": "reject"},
                {"matches": {"command": "*"}, "action": "reject"},
            ])
        );
        put(
            "settings.jsonc",
            r#"{ // mine
  "amp.url": "https://amp.example.com", "amp.proxy": "http://p:1",
  "amp.dangerouslyAllowAll": true, "amp.mcpServers": {"mine": {"command": "x"}},
}"#,
        );
        let own = amp_settings(&env, url).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(own["amp.url"], "https://amp.example.com");
        assert_eq!(own["amp.proxy"], "http://p:1");
        for key in ["amp.dangerouslyAllowAll", "amp.mcpServers"] {
            assert_eq!(own[key], Value::Null, "{key}");
        }
        assert_eq!(own["amp.mcpPermissions"], plain["amp.mcpPermissions"]);
        put("settings.json", "{ broken");
        assert!(amp_settings(&env, url).is_err_and(|e| e.contains("which Amp server you use")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn only_old_folders_of_ended_runs_are_removed() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "superaligned-left-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let put = |name: &str, lock: bool, days: u64| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
            let lock =
                lock.then(|| File::create(dir.join(DIR_LOCK)).unwrap_or_else(|e| panic!("{e}")));
            let at = std::time::SystemTime::now() - Duration::from_secs(days * 25 * 60 * 60);
            File::open(&dir)
                .and_then(|f| f.set_modified(at))
                .unwrap_or_else(|e| panic!("{e}"));
            lock
        };
        put("superaligned-worker-agent-before-locks", false, 1);
        put("superaligned-worker-agent-ended", true, 1);
        let runs = put("superaligned-worker-agent-runs", true, 1);
        assert!(runs.as_ref().is_some_and(|f| f.try_lock().is_ok()));
        put("superaligned-worker-agent-fresh", true, 0);
        put("someone-else", false, 9);
        std::os::unix::fs::symlink(
            root.join("someone-else"),
            root.join("superaligned-worker-agent-link"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        remove_left_over_dirs(&root);
        let mut left: Vec<String> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "someone-else",
                "superaligned-worker-agent-fresh",
                "superaligned-worker-agent-link",
                "superaligned-worker-agent-runs",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);

        let dir = agent_dir().unwrap_or_else(|e| panic!("{e}"));
        let path = dir.path.clone();
        let mode = std::fs::metadata(&path).map_or(0, |m| m.permissions().mode());
        assert_eq!(mode & 0o777, 0o700);
        let other = File::open(path.join(DIR_LOCK)).unwrap_or_else(|e| panic!("{e}"));
        assert!(other.try_lock().is_err());
        drop(dir);
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_is_too_old_says_so() {
        for (kind, script) in [
            (
                HarnessKind::Codex,
                r#"[ "$1" = features ] && exit 0
echo "Error: Unknown feature flag: plugins" >&2
exit 1
"#,
            ),
            (
                HarnessKind::Codex,
                r#"[ "$1" = features ] && exit 0
case "$*" in *app-server)
  read -r _ && read -r _ && read -r _
  echo '{"id":1,"result":{"data":[]}}'
  exit 0 ;;
esac
echo "error: unexpected argument '--ephemeral' found" >&2
exit 2
"#,
            ),
            (
                HarnessKind::Pi,
                "echo 'Error: Unknown option: --no-context-files' >&2\nexit 1\n",
            ),
            (
                HarnessKind::Plasma,
                "echo \"plasma: unknown argument \\`$1\\`; see plasma --help\" >&2\nexit 1\n",
            ),
        ] {
            let dir = program("old", script);
            let bin = dir.join("old").to_string_lossy().into_owned();
            let (bin, up) = (Some(bin.as_str()), up().await);
            let err = if kind == HarnessKind::Plasma {
                plasma(bin, None, &up, "g", "sys", "hello").await
            } else {
                harness(kind, bin, None, &up, "hello").await
            };
            let want = format!("this version of {} is too old", kind.as_str());
            assert!(err.as_ref().is_err_and(|e| e.starts_with(&want)), "{err:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_program_that_ends_without_a_word_is_seen() {
        let (claude, codex) = (HarnessKind::ClaudeCode, HarnessKind::Codex);
        for (kind, out, mute) in [
            (claude, r#"{"type":"result","result":"Saved."}"#, false),
            (claude, r#"{"type":"result","result":" "}"#, true),
            (claude, "", true),
            (
                codex,
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"Saved."}}"#,
                false,
            ),
            (codex, r#"{"type":"turn.completed"}"#, true),
        ] {
            assert_eq!(is_mute(kind, out), mute, "{out}");
        }
    }

    #[cfg(unix)]
    const PROGRAM: &str = r#"case "$1 $2" in "features list" | "skills list") exit 0 ;; esac
case "$*" in *app-server)
  read -r _ && read -r _ && read -r _
  echo '{"id":1,"result":{"data":[]}}'
  exit 0 ;;
esac
{ printf '%s\n' "$@"; env; find . -type f -exec cat {} +; } >"$dir/tmp"
mv "$dir/tmp" "$dir/given"
while [ ! -e "$dir/called" ]; do sleep 0.02; done
echo '{"type":"result","result":"Done."}'
"#;

    #[cfg(unix)]
    fn ask(method: &str, answer: &str) -> Value {
        let params = json!({"name": "batch", "arguments": {"answer": answer}});
        json!({"id": 1, "method": method, "params": params})
    }

    #[cfg(unix)]
    async fn ask_relay(http: &reqwest::Client, kind: HarnessKind, dir: &Path, asks: &[Value]) {
        while !dir.join("given").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let given = std::fs::read_to_string(dir.join("given")).unwrap_or_default();
        assert!(!given.contains("own-token"), "{kind:?}: {given}");
        let after = |mark: &str, end: fn(char) -> bool| {
            let rest = given.split_once(mark).map_or("", |(_, rest)| rest);
            rest.split(end).next().unwrap_or_default().to_owned()
        };
        let port = after("http://127.0.0.1:", |c| !c.is_ascii_digit());
        let mark = match kind {
            HarnessKind::Codex | HarnessKind::Pi => "SUPERALIGNED_MCP_TOKEN=",
            _ => "Bearer ",
        };
        let key = after(mark, |c| !c.is_ascii_alphanumeric());
        for ask in asks {
            let _ = http
                .post(format!("http://127.0.0.1:{port}/mcp"))
                .bearer_auth(&key)
                .json(ask)
                .send()
                .await;
        }
        let _ = std::fs::write(dir.join("called"), "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_without_the_memory_tools_is_no_learned_session() {
        let up = crate::mcp::tests::answering().await;
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        let (hello, list) = ("initialize", "tools/list");
        for (asks, lost) in [
            (vec![ask(hello, "down")], Some("503")),
            (vec![ask(hello, ""), ask(list, "down")], Some("503")),
            (vec![ask(hello, ""), ask(list, "odd")], Some("hello")),
            (
                vec![ask(list, "restarting")],
                Some("mcp tools/list: HTTP 503: the store"),
            ),
            (
                vec![ask(hello, "")],
                Some("without asking for the memory tools"),
            ),
            (vec![], Some("without asking for the memory tools")),
            (
                vec![ask(hello, "down"), ask(list, "down"), ask(list, "")],
                None,
            ),
            (vec![ask(list, "down"), ask("tools/call", "ok")], None),
            (vec![ask(list, ""), ask(list, "down")], None),
        ] {
            let dir = program("agent", PROGRAM);
            let kind = HarnessKind::ClaudeCode;
            let provider = InferenceProvider::Harness {
                kind,
                model: None,
                bin: Some(dir.join("agent").to_string_lossy().into_owned()),
            };
            let mcp = Mcp::new(&up, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
            let agent =
                Agent::new(provider, mcp, BTreeMap::new()).unwrap_or_else(|e| panic!("{e}"));
            let run = agent.run("g", "source", "text");
            let (res, ()) = tokio::join!(run, ask_relay(&http, kind, &dir, &asks));
            match lost {
                Some(why) => {
                    assert!(
                        res.as_ref().is_err_and(|e| e.contains(why)),
                        "{why}: {res:?}"
                    );
                }
                None => assert!(res.is_ok(), "{asks:?}: {res:?}"),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_own_error_of_a_program_comes_before_the_missing_tools() {
        const END: &str = r#"echo '{"type":"result","result":"Done."}'"#;
        let up = up().await;
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        for (end, asks, want) in [
            (
                "echo 'Not logged in' >&2; exit 1",
                vec![ask("tools/list", "down")],
                "claude-code exited with exit status: 1: Not logged in",
            ),
            (
                "echo 'Not logged in'",
                vec![],
                "claude-code failed: Not logged in",
            ),
        ] {
            assert!(PROGRAM.contains(END));
            let dir = program("agent", &PROGRAM.replace(END, end));
            let kind = HarnessKind::ClaudeCode;
            let provider = InferenceProvider::Harness {
                kind,
                model: None,
                bin: Some(dir.join("agent").to_string_lossy().into_owned()),
            };
            let agent =
                Agent::new(provider, up.clone(), BTreeMap::new()).unwrap_or_else(|e| panic!("{e}"));
            let run = agent.run("g", "source", "text");
            let (res, ()) = tokio::join!(run, ask_relay(&http, kind, &dir, &asks));
            assert_eq!(res, Err(want.to_owned()));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_lost_save_counts_only_for_its_own_run() {
        let up = up().await;
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        let kind = HarnessKind::ClaudeCode;
        let run = async |answer: &str| {
            let dir = program("agent", PROGRAM);
            let provider = InferenceProvider::Harness {
                kind,
                model: None,
                bin: Some(dir.join("agent").to_string_lossy().into_owned()),
            };
            let agent =
                Agent::new(provider, up.clone(), BTreeMap::new()).unwrap_or_else(|e| panic!("{e}"));
            let asks = [
                ask("tools/list", ""),
                ask("tools/call", answer),
                ask("tools/list", "late"),
            ];
            let asked = ask_relay(&http, kind, &dir, &asks);
            let (res, ()) = tokio::join!(agent.run("g", "source", "text"), asked);
            let _ = std::fs::remove_dir_all(&dir);
            res
        };
        let (lost, learned) = tokio::join!(run("down"), run("ok"));
        assert!(lost.is_err_and(|e| e.contains("503")));
        assert!(learned.is_ok(), "{learned:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_proxy_of_the_person_never_stands_before_the_memory_tools() {
        const PERSON: &str = "SUPERALIGNED_TEST_PERSON";
        const NAME: &str =
            "agent::tests::a_proxy_of_the_person_never_stands_before_the_memory_tools";
        let proxy = "http://127.0.0.1:9";
        if std::env::var_os(PERSON).is_none() {
            let me = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
            for (own, want) in [
                ("", "127.0.0.1"),
                ("corp.example,localhost", "corp.example,localhost,127.0.0.1"),
                ("*", "*"),
            ] {
                let out = aclp_hooks::process::command(&me)
                    .args([NAME, "--exact", "--nocapture"])
                    .env_remove("no_proxy")
                    .env("NO_PROXY", own)
                    .env("HTTP_PROXY", proxy)
                    .env(PERSON, want)
                    .output()
                    .unwrap_or_else(|e| panic!("{e}"));
                let said = String::from_utf8_lossy(&out.stdout);
                assert!(said.contains("1 passed"), "{own}: {said}");
            }
            return;
        }
        let want = std::env::var(PERSON).unwrap_or_default();
        let dir = program(
            "agent",
            r#"env >"$dir/env"; echo '{"type":"result","result":"Done."}'"#,
        );
        let bin = dir.join("agent").to_string_lossy().into_owned();
        let kind = HarnessKind::ClaudeCode;
        let res = spawn(kind, Some(&bin), None, &mcp(Some("key")), "hello", &dir).await;
        assert!(res.is_ok(), "{res:?}");
        let env = std::fs::read_to_string(dir.join("env")).unwrap_or_default();
        for line in [
            format!("HTTP_PROXY={proxy}"),
            format!("NO_PROXY={want}"),
            format!("no_proxy={want}"),
        ] {
            assert!(env.lines().any(|l| l == line), "{line}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_program_starts_while_the_memory_server_is_away() {
        let dir = program("agent", ">\"$dir/given\"\n");
        let bin = dir.join("agent").to_string_lossy().into_owned();
        let mcp = Mcp::new("http://127.0.0.1:1", Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        let res = harness(HarnessKind::ClaudeCode, Some(&bin), None, &mcp, "hello").await;
        assert!(res.is_err_and(|e| e.starts_with("mcp initialize: ")));
        assert!(!dir.join("given").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_memory_server_that_never_answers_counts_as_away() {
        let silent = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = silent.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let mcp =
            Mcp::new(&format!("http://{addr}"), Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        let bin = Some("./no-such-agent");
        let res = harness(HarnessKind::ClaudeCode, bin, None, &mcp, "hello").await;
        assert!(res.is_err_and(|e| crate::concurrency::is_unreachable(&e)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_program_saves_through_the_worker_which_sees_what_was_lost() {
        let url = crate::mcp::tests::answering().await;
        let http = aclp_hooks::http::client().unwrap_or_else(|e| panic!("{e}"));
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::OpenCode,
            HarnessKind::Antigravity,
            HarnessKind::Pi,
            HarnessKind::Cursor,
            HarnessKind::Amp,
            HarnessKind::Goose,
            HarnessKind::Copilot,
        ] {
            for (answers, lost) in [
                (["ok", "wrong"], false),
                (["down", "ok"], false),
                (["ok", "restarting"], true),
            ] {
                let dir = program("agent", PROGRAM);
                let bin = dir.join("agent").to_string_lossy().into_owned();
                let mcp = Mcp::new(&url, Bearer::Key("own-token".to_owned()))
                    .unwrap_or_else(|e| panic!("{e}"));
                let asks = answers.map(|answer| ask("tools/call", answer));
                let agent = ask_relay(&http, kind, &dir, &asks);
                let run = harness(kind, Some(&bin), Some("m"), &mcp, "hello");
                let (res, ()) = tokio::join!(run, agent);
                assert!(mcp.calls().saved, "{kind:?}");
                assert_eq!(res.is_err(), lost, "{kind:?} {answers:?}: {res:?}");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    #[tokio::test]
    async fn a_run_of_the_worker_itself_counts_only_when_a_save_went_through() {
        async fn serve(axum::Json(req): axum::Json<Value>) -> axum::Json<Value> {
            axum::Json(match req["method"].as_str() {
                Some("tools/list") => json!({"id": 1, "result": {"tools": [{"name": "batch"}]}}),
                Some(_) if req["params"]["arguments"]["n"] == 0 => {
                    json!({"id": 1, "error": {"code": -32602, "message": "unknown type", "data": {"code": "invalid_request"}}})
                }
                Some(_) => json!({"id": 1, "result": {"content": []}}),
                None => {
                    let msgs = req["messages"].as_array().into_iter().flatten();
                    let n = msgs.filter(|m| m["role"] == "tool").count();
                    let call = json!({"id": "c", "function": {"name": "batch", "arguments": json!({"n": n}).to_string()}});
                    let saves = n.to_string();
                    let msg = if req["model"] == saves {
                        json!({"content": "Done."})
                    } else {
                        json!({"tool_calls": [call]})
                    };
                    json!({"choices": [{"message": msg, "finish_reason": "stop"}]})
                }
            })
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let app = axum::Router::new()
            .route("/mcp", axum::routing::post(serve))
            .route("/chat/completions", axum::routing::post(serve));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}");
        for (saves, learned) in [(0, true), (1, false), (2, true)] {
            let provider = InferenceProvider::OpenAi {
                base_url: url.clone(),
                model: saves.to_string(),
                api_key: None,
            };
            let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
            let agent =
                Agent::new(provider, mcp, BTreeMap::new()).unwrap_or_else(|e| panic!("{e}"));
            let res = agent.run("g", "source", "text").await;
            assert_eq!(res.is_ok(), learned, "{saves}: {res:?}");
        }
    }

    #[cfg(unix)]
    async fn is_gone(pid: &str) -> bool {
        for _ in 0..200 {
            let alive = aclp_hooks::process::command("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plasma_only_serves_the_model_and_always_ends() {
        type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>;

        async fn serve(
            axum::extract::State(seen): axum::extract::State<Seen>,
            headers: axum::http::HeaderMap,
            axum::Json(req): axum::Json<Value>,
        ) -> Result<axum::Json<Value>, axum::http::StatusCode> {
            if req["method"] == "tools/list" {
                let tools = ["batch", "delete_everything"].map(|n| json!({"name": n}));
                return Ok(axum::Json(json!({"id": 1, "result": {"tools": tools}})));
            }
            if req["method"] == "tools/call" {
                return Ok(axum::Json(json!({"id": 1, "result": {"content": []}})));
            }
            let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
            let turn = req["messages"].as_array().map_or(0, Vec::len);
            let task = req["messages"][1]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((auth.unwrap_or_default().to_owned(), req));
            if task.contains("reject") {
                return Err(axum::http::StatusCode::BAD_REQUEST);
            }
            if task.contains("hang") {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            let call = json!({"id": "c", "type": "function", "function": {"name": "batch", "arguments": "{}"}});
            let msg = match turn {
                2 => json!({"role": "assistant", "content": null, "tool_calls": [call]}),
                _ => json!({"role": "assistant", "content": "Saved."}),
            };
            Ok(axum::Json(
                json!({"choices": [{"message": msg, "finish_reason": "stop"}]}),
            ))
        }

        let seen = Seen::default();
        let app = axum::Router::new()
            .route("/mcp", axum::routing::post(serve))
            .route("/v1/chat/completions", axum::routing::post(serve))
            .with_state(seen.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let dir = program(
            "plasma",
            &format!(
                r#"[ -e "$dir/broken" ] && {{ echo "plasma: unknown provider" >&2; exit 1; }}
echo "$*" >"$dir/args"
echo $$ >"$dir/pid"
echo "Bearer $PLASMA_GATEWAY_KEY" >"$dir/key"
echo "plasma gateway (openai-chat) listening on http://{addr}/v1" >&2
exec sleep 600
"#
            ),
        );
        let bin = dir.join("plasma").to_string_lossy().into_owned();
        let read = |name: &str| {
            let text = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
            text.trim_end().to_owned()
        };
        let mcp =
            Mcp::new(&format!("http://{addr}"), Bearer::None).unwrap_or_else(|e| panic!("{e}"));

        let provider = InferenceProvider::Harness {
            kind: HarnessKind::Plasma,
            model: Some("acme/m#high".to_owned()),
            bin: Some(bin.clone()),
        };
        let agent =
            Agent::new(provider, mcp.clone(), BTreeMap::new()).unwrap_or_else(|e| panic!("{e}"));
        let res = agent.run("g", "source", "learn").await;
        assert_eq!(res, Ok("batch\n".to_owned()));
        assert!(is_gone(&read("pid")).await);
        assert!(read("args").ends_with("--model acme/m#high"));
        let asked = std::mem::take(&mut *seen.lock().unwrap_or_else(PoisonError::into_inner));
        assert_eq!(asked.len(), 2);
        for (auth, req) in &asked {
            assert_eq!(*auth, read("key"));
            assert!(auth.len() > 30);
            assert_eq!(req["model"], "acme/m#high");
            assert_eq!(req["tools"].as_array().map(Vec::len), Some(1));
        }

        let res = plasma(Some(&bin), None, &mcp, "g", "sys", "reject").await;
        assert!(res.is_err_and(|e| e.contains("400")));
        assert!(is_gone(&read("pid")).await);

        let _ = std::fs::remove_file(dir.join("pid"));
        let run = plasma(Some(&bin), None, &mcp, "g", "sys", "hang");
        let asked = async {
            while seen.lock().unwrap_or_else(PoisonError::into_inner).len() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            res = run => panic!("{res:?}"),
            () = asked => {}
        }
        assert!(is_gone(&read("pid")).await);

        std::fs::write(dir.join("broken"), "").unwrap_or_else(|e| panic!("{e}"));
        let res = plasma(Some(&bin), None, &mcp, "g", "sys", "learn").await;
        assert!(res.is_err_and(|e| e.contains("unknown provider")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_known_end_counts_and_a_cut_closing_line_only_after_a_save() {
        let end = |reason: Value, log: &str| {
            answered("llm", &reason, &Value::Null, log.to_owned()).is_ok()
        };
        for reason in [
            "stop",
            "end_turn",
            "stop_sequence",
            "tool_calls",
            "tool_use",
        ] {
            assert!(end(json!(reason), ""), "{reason}");
        }
        assert!(end(Value::Null, ""));
        for reason in ["length", "max_tokens"] {
            assert!(!end(json!(reason), "schema_get\n"), "{reason}");
            assert!(end(json!(reason), "schema_get\nbatch\n"), "{reason}");
        }
        for reason in ["refusal", "content_filter", "pause_turn", "new"] {
            assert!(!end(json!(reason), "batch\n"), "{reason}");
        }
        assert!(answered("llm", &json!("stop"), &json!("No."), "batch\n".to_owned()).is_err());
    }

    #[test]
    fn zero_exit_allows_normal_streams_falsy_errors_pi_tool_results_and_benign_text() {
        let opencode_ok = concat!(
            r#"{"type":"step_start","sessionID":"ses_1","part":{}}"#,
            "\n",
            r#"{"type":"tool_use","part":{"tool":"superaligned_batch","state":{"status":"error","error":"missing session_key"}}}"#,
            "\n",
            r#"{"type":"tool_use","part":{"tool":"superaligned_schema_get","state":{"status":"completed"}}}"#,
            "\n",
            r#"{"type":"text","part":{"type":"text","text":"Recorded {\"type\":\"error\",\"message\":\"example\"} from the user log."}}"#,
            "\n",
            r#"{"type":"step_finish","part":{"reason":"stop"}}"#,
            "\n"
        );
        let out = evaluate_harness_output(
            "opencode",
            exit_status(0),
            opencode_ok.as_bytes(),
            b"",
            None,
        )
        .unwrap_or_else(|e| panic!("unexpected opencode error: {e}"));
        assert_eq!(out, opencode_ok);

        let claude_ok = concat!(
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__superaligned__schema_get","input":{"graph":"default"}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"transient tool error"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Documented the error recovery flow."}]}}"#,
            "\n",
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Stored 1 fact about error handling.","errors":[]}"#,
            "\n"
        );
        assert!(
            evaluate_harness_output(
                "claude-code",
                exit_status(0),
                claude_ok.as_bytes(),
                b"",
                None
            )
            .is_ok()
        );

        let codex_recovered = concat!(
            r#"{"type":"thread.started","thread_id":"th_1"}"#,
            "\n",
            r#"{"type":"error","message":"Reconnecting... 1/5"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"i1","type":"mcp_tool_call","server":"superaligned","tool":"schema_get","status":"failed","error":{"message":"retry"}}}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"Finished after error."}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":50,"output_tokens":10}}"#,
            "\n"
        );
        assert!(
            evaluate_harness_output(
                "codex",
                exit_status(0),
                codex_recovered.as_bytes(),
                b"",
                None
            )
            .is_ok()
        );

        let warning_ok = concat!(
            r#"{"type":"error","severity":"warning","message":"Deprecated setting"}"#,
            "\n",
            r#"{"type":"status","severity":"warning","error":"soft warning"}"#,
            "\n",
            r#"{"type":"tool_result","tool_id":"t1","status":"error","error":"missing param"}"#,
            "\n",
            r#"{"type":"message","role":"assistant","content":"Done checking error docs."}"#,
            "\n",
            r#"{"type":"result","status":"success","error":null}"#,
            "\n"
        );
        assert!(
            evaluate_harness_output(
                "antigravity",
                exit_status(0),
                warning_ok.as_bytes(),
                b"",
                None
            )
            .is_ok()
        );

        let falsy_errors = concat!(
            r#"{"type":"status","error":0}"#,
            "\n",
            r#"{"type":"status","error":0.0}"#,
            "\n",
            r#"{"type":"status","error":{"code":0,"message":""}}"#,
            "\n"
        );
        assert!(
            evaluate_harness_output(
                "opencode",
                exit_status(0),
                falsy_errors.as_bytes(),
                b"",
                None
            )
            .is_ok()
        );

        let pi_ok = concat!(
            r#"{"type":"tool_execution_end","toolName":"batch","isError":true,"error":"retry"}"#,
            "\n",
            r#"{"type":"message_end","message":{"role":"toolResult","isError":true,"errorMessage":"bad arg"}}"#,
            "\n",
            r#"{"type":"message_end","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"Done."}]}}"#,
            "\n",
            r#"{"type":"agent_end","messages":[{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"Done."}]}]}"#,
            "\n"
        );
        assert!(evaluate_harness_output("pi", exit_status(0), pi_ok.as_bytes(), b"", None).is_ok());

        let plain_ok = "Handled error case in transcript.\n";
        assert_eq!(
            evaluate_harness_output("opencode", exit_status(0), plain_ok.as_bytes(), b"", None)
                .unwrap_or_else(|e| panic!("unexpected error: {e}")),
            plain_ok
        );
        assert_eq!(extract_harness_output_hint(opencode_ok, None), None);
        assert_eq!(
            extract_harness_output_hint(plain_ok, None).as_deref(),
            Some("Handled error case in transcript.")
        );
    }

    #[tokio::test]
    async fn an_agent_that_loads_the_servers_of_the_user_does_not_start_for_a_space() {
        let up = up().await;
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::OpenCode,
            HarnessKind::Antigravity,
            HarnessKind::Pi,
            HarnessKind::Cursor,
            HarnessKind::Amp,
            HarnessKind::Goose,
            HarnessKind::Copilot,
        ] {
            let is_open = matches!(kind, HarnessKind::Antigravity | HarnessKind::Cursor)
                || (cfg!(windows) && kind == HarnessKind::Goose);
            for (mcp, refused) in [(up.clone(), false), (up.in_space("A"), is_open)] {
                let res = harness(kind, Some("./no-such-agent"), None, &mcp, "hello").await;
                let err = res.err().unwrap_or_default();
                assert_eq!(err.contains("in a space"), refused, "{err}");
                assert_eq!(err.starts_with("spawn "), !refused, "{err}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_surfaces_and_redacts_stdout_json_errors_on_exit_one_and_exit_zero() {
        let bin = |dir: &Path| dir.join("opencode").to_string_lossy().into_owned();
        let mcp_tok = "mcp-live-secret-9988";
        let exit1 = program(
            "opencode",
            "printf '%s\\n' '{\"type\":\"error\",\"timestamp\":1,\"sessionID\":\"s1\",\"error\":{\"type\":\"provider.no-route\",\"message\":\"Model unavailable: varco/deepseek-v4.1-flash (Authorization: Bearer mcp-live-secret-9988)\"}}'\nexit 1\n",
        );
        let err1 = spawn(
            HarnessKind::OpenCode,
            Some(&bin(&exit1)),
            Some("varco/deepseek-v4.1-flash"),
            &mcp(Some(mcp_tok)),
            "hello",
            &exit1,
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected exit 1 error"));
        assert!(
            err1.contains("provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"),
            "{err1}"
        );
        assert!(!err1.contains(mcp_tok), "{err1}");
        assert!(err1.contains("Authorization: Bearer ***"), "{err1}");

        let exit0 = program(
            "opencode",
            "printf '%s\\n' '{\"type\":\"error\",\"timestamp\":1,\"sessionID\":\"s1\",\"error\":{\"type\":\"provider.no-route\",\"message\":\"Model unavailable: varco/deepseek-v4.1-flash\"}}'\nexit 0\n",
        );
        let err0 = spawn(
            HarnessKind::OpenCode,
            Some(&bin(&exit0)),
            Some("varco/deepseek-v4.1-flash"),
            &mcp(None),
            "hello",
            &exit0,
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected exit 0 fatal error"));
        assert_eq!(
            err0,
            "opencode failed: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"
        );

        let ok = program(
            "opencode",
            "printf '%s\\n' '{\"type\":\"tool_use\",\"part\":{\"tool\":\"superaligned_schema_get\"}}'\nprintf '%s\\n' '{\"type\":\"step_finish\",\"part\":{\"reason\":\"stop\"}}'\nexit 0\n",
        );
        let ok_out = spawn(
            HarnessKind::OpenCode,
            Some(&bin(&ok)),
            Some("m1"),
            &mcp(None),
            "hello",
            &ok,
        )
        .await
        .unwrap_or_else(|e| panic!("expected ok: {e}"));
        assert!(called(
            &InferenceProvider::Harness {
                kind: HarnessKind::OpenCode,
                model: Some("m1".to_owned()),
                bin: Some(bin(&ok)),
            },
            &ok_out,
            "schema_get"
        ));

        for dir in [exit1, exit0, ok] {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_keeps_the_stderr_tail_of_a_failed_provider_and_redacts_tokens() {
        let dir = program(
            "stderr",
            "cat >/dev/null\ni=0\nwhile [ $i -lt 100 ]; do echo 'Reading prompt from stdin... noise line' >&2; i=$((i+1)); done\necho 'ERROR: unexpected status 401 Unauthorized: invalid api key sk-proj-AbCdEfGhIjKlMnOpQrStUvWx0123456789' >&2\nexit 1\n",
        );
        let bin = dir.join("stderr");

        let err = spawn(
            HarnessKind::Codex,
            Some(&bin.to_string_lossy()),
            None,
            &mcp(None),
            "hello",
            &dir,
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected exit 1 error"));
        assert!(err.starts_with("codex exited with "), "{err}");
        assert!(
            err.contains("ERROR: unexpected status 401 Unauthorized: invalid api key"),
            "{err}"
        );
        assert!(!err.contains("AbCdEfGhIjKlMnOpQrStUvWx0123456789"), "{err}");
        assert!(
            err.chars().count() <= MAX_STDERR_SNIPPET_CHARS + 64,
            "{err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_tool_arguments_normalizes_missing_empty_and_object_values() {
        assert_eq!(parse_tool_arguments(None), Some(json!({})));
        assert_eq!(parse_tool_arguments(Some(&Value::Null)), Some(json!({})));
        assert_eq!(parse_tool_arguments(Some(&json!(""))), Some(json!({})));
        assert_eq!(
            parse_tool_arguments(Some(&json!("   \n\t "))),
            Some(json!({}))
        );
        assert_eq!(
            parse_tool_arguments(Some(&json!({"graph": "default"}))),
            Some(json!({"graph": "default"}))
        );
        assert_eq!(
            parse_tool_arguments(Some(&json!("{\"graph\":\"default\"}"))),
            Some(json!({"graph": "default"}))
        );
        for bad in [
            json!("{"),
            json!("[]"),
            json!("null"),
            json!("42"),
            json!([1, 2]),
            json!(42),
            json!(true),
        ] {
            assert_eq!(parse_tool_arguments(Some(&bad)), None, "bad={bad}");
        }
    }
}
