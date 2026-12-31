use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use superaligned_engine::core::compat::{env_value, state_dir};
use superaligned_migrate::operations_hash;

use crate::args::has;
use crate::cloud::{
    Bearer, LEGACY_CLOUD_URL, is_personal_cloud_origin, origin_of, same_cloud_origin, send_failure,
};
use crate::commands::export::{is_pack, run_pack_import};
use crate::commands::service::find_worker_binary;
use crate::commands::tool::{base_of, token_of};
use crate::commands::worker::{WorkerConfigSummary, load_worker_config_summary};
use crate::graph_state::{active_graph, parse_graph_name};
use crate::harness::settings::read_settings;
use crate::http::client;
use crate::install_paths::hook_binary_path;
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

mod app_sessions;
mod concurrency;
mod openclaw_db;
mod sources;
pub use concurrency::{effective_concurrency, is_throttle_error};

const MAX_CHUNK_CHARS: usize = 16_000;
const MAX_OPS_PER_BATCH: usize = 25;
const APPLY_TIMEOUT: Duration = Duration::from_secs(60);
const IMPORT_AGAIN_HINT: &str =
    "nothing new to import; add --reset-checkpoint to import these items again";

pub fn import_usage() -> Vec<String> {
    crate::help::for_topic("import")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ImportSource {
    OpenClaw,
    ClaudeMemory,
    ClaudeMd(Vec<String>),
    AgentsMd(Vec<String>),
    CursorRules(Vec<String>),
    SkillMd(Vec<String>),
    ChatGpt(Vec<String>),
    Claude(Vec<String>),
    Obsidian(Vec<String>),
    Files(Vec<String>),
}

impl ImportSource {
    fn tag(&self) -> &'static str {
        match self {
            Self::OpenClaw => "openclaw",
            Self::ClaudeMemory => "claude-memory",
            Self::ClaudeMd(_) => "claude-md",
            Self::AgentsMd(_) => "agents-md",
            Self::CursorRules(_) => "cursor-rules",
            Self::SkillMd(_) => "skill-md",
            Self::ChatGpt(_) => "chatgpt",
            Self::Claude(_) => "claude",
            Self::Obsidian(_) => "obsidian",
            Self::Files(_) => "files",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ImportArgs {
    source: ImportSource,
    dir: Option<String>,
    graph: Option<String>,
    agent: Option<String>,
    include_groups: bool,
    dry_run: bool,
    reset_checkpoint: bool,
    passthrough: bool,
    json: bool,
    url: Option<String>,
    concurrency: Option<usize>,
}

fn parse_import_args(argv: &[String]) -> Result<ImportArgs, String> {
    let mut dir: Option<String> = None;
    let mut graph: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut url: Option<String> = None;
    let mut concurrency: Option<usize> = None;
    let mut include_groups = false;
    let mut dry_run = false;
    let mut reset_checkpoint = false;
    let mut passthrough = false;
    let mut json = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            positionals.push(tok.to_owned());
            continue;
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        let is_bare = matches!(
            name,
            "--include-groups" | "--dry-run" | "--reset-checkpoint" | "--no-model" | "--json"
        );
        let is_valued = matches!(
            name,
            "--dir" | "--graph" | "--agent" | "--url" | "--concurrency"
        );
        if !is_bare && !is_valued {
            return Err(format!("unknown flag: {name}"));
        }
        if is_bare {
            if eq.is_some() {
                return Err(format!("{name} takes no value"));
            }
            match name {
                "--include-groups" => include_groups = true,
                "--dry-run" => dry_run = true,
                "--reset-checkpoint" => reset_checkpoint = true,
                "--no-model" => passthrough = true,
                "--json" => json = true,
                _ => {}
            }
            continue;
        }
        let val = match eq {
            Some(idx) => Some(tok[idx + 1..].to_owned()),
            None => match argv.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        let Some(v) = val.filter(|s| !s.is_empty()) else {
            return Err(format!("{name} requires a value"));
        };
        match name {
            "--dir" => dir = Some(v),
            "--graph" => graph = Some(v),
            "--agent" => agent = Some(v),
            "--url" => url = Some(v),
            "--concurrency" => {
                let parsed = v.parse::<usize>().map_err(|_| {
                    format!("--concurrency requires a positive integer >= 1, got {v:?}")
                })?;
                if parsed == 0 {
                    return Err("--concurrency must be >= 1".to_owned());
                }
                concurrency = Some(parsed);
            }
            _ => {}
        }
    }

    if positionals.is_empty() {
        return Err(
            "missing import source: name a source from the list below or one or more files"
                .to_owned(),
        );
    }
    let source = match positionals[0].as_str() {
        "openclaw" => {
            if positionals.len() > 1 {
                return Err(format!("unexpected argument: {}", positionals[1]));
            }
            ImportSource::OpenClaw
        }
        "claude-memory" => {
            if positionals.len() > 1 {
                return Err(format!("unexpected argument: {}", positionals[1]));
            }
            if dir.is_some() || agent.is_some() || include_groups {
                return Err(
                    "--dir, --agent, and --include-groups are only supported with `superaligned import openclaw`"
                        .to_owned(),
                );
            }
            ImportSource::ClaudeMemory
        }
        "claude-md" | "agents-md" | "cursor-rules" | "skill-md" | "chatgpt" | "claude"
        | "obsidian" => {
            if dir.is_some() || agent.is_some() || include_groups {
                return Err(
                    "--dir, --agent, and --include-groups are only supported with `superaligned import openclaw`"
                        .to_owned(),
                );
            }
            let rest_paths = positionals[1..].to_vec();
            match positionals[0].as_str() {
                "claude-md" => ImportSource::ClaudeMd(rest_paths),
                "agents-md" => ImportSource::AgentsMd(rest_paths),
                "cursor-rules" => ImportSource::CursorRules(rest_paths),
                "skill-md" => ImportSource::SkillMd(rest_paths),
                "chatgpt" => ImportSource::ChatGpt(rest_paths),
                "claude" => ImportSource::Claude(rest_paths),
                _ => ImportSource::Obsidian(rest_paths),
            }
        }
        _ => {
            if dir.is_some() || agent.is_some() || include_groups {
                return Err(
                    "--dir, --agent, and --include-groups are only supported with `superaligned import openclaw`"
                        .to_owned(),
                );
            }
            ImportSource::Files(positionals)
        }
    };

    Ok(ImportArgs {
        source,
        dir,
        graph,
        agent,
        include_groups,
        dry_run,
        reset_checkpoint,
        passthrough,
        json,
        url,
        concurrency,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Doc,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportItem {
    pub kind: ItemKind,
    pub source_key: String,
    pub display_path: String,
    pub session_key: String,
    pub document_ref: Option<String>,
    pub workspace: Option<String>,
    pub category: &'static str,
    pub text: String,
    pub sha256: String,
    pub turn_count: Option<usize>,
    pub db: Option<DbSession>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbSession {
    pub db: PathBuf,
    pub cold: PathBuf,
    pub id: String,
}

pub fn item_text(item: &ImportItem) -> Result<Cow<'_, str>, String> {
    let Some(s) = &item.db else {
        return Ok(Cow::Borrowed(&item.text));
    };
    let mut text = None;
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    openclaw_db::for_each_window(
        &s.db,
        &s.cold,
        Some(&s.id),
        &mut warnings,
        &mut errors,
        |_, events| {
            text = Some(parse_openclaw_events(events, false, None, "", None).transcript);
        },
    )?;
    if let Some((_, e)) = errors.into_iter().next() {
        return Err(e);
    }
    text.map(Cow::Owned)
        .ok_or_else(|| format!("session {} not found in {}", s.id, s.db.display()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryOutcome {
    pub items: Vec<ImportItem>,
    pub skipped_groups: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointEntry {
    pub sha256: String,
    pub graph: String,
    pub imported_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub written: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<String>,
}

pub type CheckpointMap = BTreeMap<String, CheckpointEntry>;

#[must_use]
pub fn sha256_hex(text: &str) -> String {
    superaligned_engine::core::content_hash::sha256_hex(text)
}

#[must_use]
pub fn checkpoint_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("import-state.json")
}

pub fn load_checkpoint(path: &Path) -> Result<CheckpointMap, String> {
    if !path.exists() {
        return Ok(CheckpointMap::new());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(CheckpointMap::new());
    }
    serde_json::from_str::<CheckpointMap>(&raw)
        .map_err(|e| format!("invalid checkpoint JSON in {}: {e}", path.display()))
}

pub fn save_checkpoint(path: &Path, map: &CheckpointMap) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let mut body = serde_json::to_string_pretty(map)
        .map_err(|e| format!("could not serialize checkpoint: {e}"))?;
    body.push('\n');
    let path_str = path.to_string_lossy().into_owned();
    write_private(&path_str, &body).map_err(|e| format!("could not write {path_str}: {e}"))
}

fn expand_path(raw: &str, home: &str, base: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        Path::new(home).join(rest)
    } else if trimmed == "~" {
        PathBuf::from(home)
    } else {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        }
    }
}

fn canonical_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn collect_markdown_in_dir(root: &Path, out: &mut Vec<PathBuf>) {
    if !root.is_dir() {
        return;
    }
    for name in ["MEMORY.md", "USER.md"] {
        let candidate = root.join(name);
        if candidate.is_file() {
            out.push(candidate);
        }
    }
    let memory_dir = root.join("memory");
    if memory_dir.is_dir() {
        let mut stack = vec![memory_dir];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            children.sort();
            for p in children {
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                {
                    out.push(p);
                }
            }
        }
    }
}

#[derive(Default)]
struct OpenClawConfigWorkspaces {
    default_ws: Option<PathBuf>,
    agent_ws: Vec<(Option<String>, PathBuf)>,
    default_agents: BTreeSet<String>,
    agents_without_ws: BTreeSet<String>,
}

fn read_openclaw_config_workspaces(openclaw_dir: &Path, home: &str) -> OpenClawConfigWorkspaces {
    let mut out = OpenClawConfigWorkspaces::default();
    let cfg_path = openclaw_dir.join("openclaw.json");
    let Ok(raw) = std::fs::read_to_string(&cfg_path) else {
        return out;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };
    out.default_ws = doc
        .pointer("/agents/defaults/workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| expand_path(s, home, openclaw_dir));

    if let Some(arr) = doc.pointer("/agents/list").and_then(Value::as_array) {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let is_default = obj.get("default").and_then(Value::as_bool) == Some(true);
            let id = obj
                .get("id")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(ws) = obj
                .get("workspace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(ref agent_id) = id
                    && is_default
                {
                    out.default_agents.insert(agent_id.clone());
                }
                out.agent_ws.push((id, expand_path(ws, home, openclaw_dir)));
            } else if let Some(agent_id) = id {
                if is_default {
                    out.default_agents.insert(agent_id.clone());
                }
                out.agents_without_ws.insert(agent_id);
            }
        }
    }
    out
}

fn looks_like_group_marker(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains(":group:")
        || lower.contains(":channel:")
        || lower.contains("_group_")
        || lower.contains("_channel_")
        || lower.contains("-group-")
        || lower.contains("-channel-")
        || lower.ends_with("_group")
        || lower.ends_with("-group")
        || lower.ends_with(":group")
        || lower.ends_with("_channel")
        || lower.ends_with("-channel")
        || lower.ends_with(":channel")
}

fn object_indicates_group(obj: &Map<String, Value>) -> bool {
    for key in ["chatType", "chat_type"] {
        if let Some(v) = obj.get(key).and_then(Value::as_str)
            && matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "group" | "channel" | "supergroup"
            )
        {
            return true;
        }
    }
    for key in ["isGroup", "is_group"] {
        if obj.get(key).and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    for key in [
        "sessionKey",
        "session_key",
        "key",
        "channel",
        "sessionId",
        "id",
    ] {
        if let Some(v) = obj.get(key).and_then(Value::as_str)
            && looks_like_group_marker(v)
        {
            return true;
        }
    }
    for nested in ["metadata", "session", "message", "data"] {
        if let Some(sub) = obj.get(nested).and_then(Value::as_object)
            && object_indicates_group(sub)
        {
            return true;
        }
    }
    false
}

fn extract_content_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.trim().to_owned(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                match item {
                    Value::String(s) => {
                        let t = s.trim();
                        if !t.is_empty() {
                            parts.push(t.to_owned());
                        }
                    }
                    Value::Object(obj) => {
                        let block_type = obj
                            .get("type")
                            .and_then(Value::as_str)
                            .map(str::to_ascii_lowercase);
                        let is_text = match block_type.as_deref() {
                            None | Some("text" | "input_text" | "output_text") => true,
                            Some(_) => false,
                        };
                        if is_text
                            && let Some(text) = obj
                                .get("text")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            parts.push(text.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn extract_message_obj(val: &Value) -> Option<&Map<String, Value>> {
    let obj = val.as_object()?;
    if obj.get("role").and_then(Value::as_str).is_some() && obj.contains_key("content") {
        return Some(obj);
    }
    if let Some(msg) = obj.get("message").and_then(Value::as_object)
        && msg.get("role").and_then(Value::as_str).is_some()
    {
        return Some(msg);
    }
    if obj.get("event").and_then(Value::as_str) == Some("message")
        && let Some(data) = obj.get("data").and_then(Value::as_object)
        && data.get("role").and_then(Value::as_str).is_some()
    {
        return Some(data);
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSession {
    pub is_group: bool,
    pub session_key: String,
    pub workspace: Option<String>,
    pub transcript: String,
    pub turn_count: usize,
}

pub fn parse_openclaw_session(
    path: &Path,
    agent_id: &str,
    default_workspace: Option<&str>,
) -> Result<ParsedSession, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or(stem);
    Ok(parse_openclaw_events(
        raw.lines(),
        looks_like_group_marker(fname) || looks_like_group_marker(stem),
        None,
        &format!("openclaw:{agent_id}:{stem}"),
        default_workspace,
    ))
}

fn parse_openclaw_events<S: AsRef<str>>(
    events: impl IntoIterator<Item = S>,
    mut is_group: bool,
    mut session_key: Option<String>,
    fallback_key: &str,
    default_workspace: Option<&str>,
) -> ParsedSession {
    let mut workspace: Option<String> = default_workspace.map(str::to_owned);
    let mut turns: Vec<String> = Vec::new();

    for line in events {
        let trimmed = line.as_ref().trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(obj) = val.as_object() {
            if object_indicates_group(obj) {
                is_group = true;
            }
            if session_key.is_none() {
                for key in ["sessionKey", "session_key", "key"] {
                    if let Some(k) = obj
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        session_key = Some(k.to_owned());
                        break;
                    }
                }
            }
            if workspace.is_none() {
                for key in ["workspace", "cwd"] {
                    if let Some(w) = obj
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        workspace = Some(w.to_owned());
                        break;
                    }
                }
            }
        }
        let Some(msg) = extract_message_obj(&val) else {
            continue;
        };
        let Some(role) = msg
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_ascii_lowercase)
        else {
            continue;
        };
        let speaker = match role.as_str() {
            "user" => "User",
            "assistant" => "Assistant",
            _ => continue,
        };
        let Some(content_val) = msg.get("content") else {
            continue;
        };
        let text = extract_content_text(content_val);
        if text.is_empty() {
            continue;
        }
        turns.push(format!("{speaker}: {text}"));
    }

    let turn_count = turns.len();
    let transcript = turns.join("\n\n");
    ParsedSession {
        is_group,
        session_key: session_key.unwrap_or_else(|| fallback_key.to_owned()),
        workspace,
        transcript,
        turn_count,
    }
}

pub fn discover_openclaw(
    openclaw_dir: &Path,
    home: &str,
    agent_filter: Option<&str>,
    include_groups: bool,
) -> Result<DiscoveryOutcome, String> {
    if !openclaw_dir.exists() {
        return Err(format!(
            "OpenClaw directory not found: {}",
            openclaw_dir.display()
        ));
    }

    let mut outcome = DiscoveryOutcome::default();
    let cfg = read_openclaw_config_workspaces(openclaw_dir, home);
    let mut agent_workspace_map: BTreeMap<String, String> = BTreeMap::new();
    for (id, ws) in &cfg.agent_ws {
        if let Some(agent_id) = id {
            agent_workspace_map
                .entry(agent_id.clone())
                .or_insert_with(|| canonical_string(ws));
        }
    }

    let root_ws = openclaw_dir.join("workspace");
    let inherited_default_ws = cfg
        .default_ws
        .as_ref()
        .filter(|p| p.is_dir())
        .map(|p| canonical_string(p))
        .or_else(|| root_ws.is_dir().then(|| canonical_string(&root_ws)));
    let inherits_default_ws = |agent_id: &str| -> bool {
        let has_explicit_ws = agent_workspace_map.contains_key(agent_id)
            || openclaw_dir
                .join("agents")
                .join(agent_id)
                .join("workspace")
                .is_dir();
        !has_explicit_ws
            && (agent_id == "main"
                || cfg.default_agents.contains(agent_id)
                || cfg.agents_without_ws.contains(agent_id))
    };

    let mut doc_candidates: Vec<(PathBuf, Option<String>, Option<String>)> = Vec::new();
    match agent_filter {
        None => {
            let mut found = Vec::new();
            collect_markdown_in_dir(&root_ws, &mut found);
            let ws_str = root_ws.is_dir().then(|| canonical_string(&root_ws));
            for p in found {
                doc_candidates.push((p, None, ws_str.clone()));
            }
            if let Some(ref def_ws) = cfg.default_ws {
                let mut found = Vec::new();
                collect_markdown_in_dir(def_ws, &mut found);
                let ws_str = def_ws.is_dir().then(|| canonical_string(def_ws));
                for p in found {
                    doc_candidates.push((p, None, ws_str.clone()));
                }
            }
        }
        Some(filter) if inherits_default_ws(filter) => {
            if let Some(ref def_ws) = cfg.default_ws {
                let mut found = Vec::new();
                collect_markdown_in_dir(def_ws, &mut found);
                let ws_str = def_ws.is_dir().then(|| canonical_string(def_ws));
                for p in found {
                    doc_candidates.push((p, Some(filter.to_owned()), ws_str.clone()));
                }
            }
            let mut found = Vec::new();
            collect_markdown_in_dir(&root_ws, &mut found);
            let ws_str = root_ws.is_dir().then(|| canonical_string(&root_ws));
            for p in found {
                doc_candidates.push((p, Some(filter.to_owned()), ws_str.clone()));
            }
        }
        Some(_) => {}
    }

    for (id, ws) in &cfg.agent_ws {
        if let Some(filter) = agent_filter
            && id.as_deref() != Some(filter)
        {
            continue;
        }
        let mut found = Vec::new();
        collect_markdown_in_dir(ws, &mut found);
        let ws_str = ws.is_dir().then(|| canonical_string(ws));
        for p in found {
            doc_candidates.push((p, id.clone(), ws_str.clone()));
        }
    }

    let agents_dir = openclaw_dir.join("agents");
    let mut agent_dirs: Vec<(String, PathBuf)> = Vec::new();
    if agents_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&agents_dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(agent_id) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned)
            else {
                continue;
            };
            if let Some(filter) = agent_filter
                && agent_id != filter
            {
                continue;
            }
            agent_dirs.push((agent_id, path));
        }
    }
    agent_dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (agent_id, agent_path) in &agent_dirs {
        let agent_ws = agent_path.join("workspace");
        let default_ws = agent_workspace_map
            .get(agent_id)
            .cloned()
            .or_else(|| agent_ws.is_dir().then(|| canonical_string(&agent_ws)))
            .or_else(|| {
                inherits_default_ws(agent_id)
                    .then(|| inherited_default_ws.clone())
                    .flatten()
            });

        let mut ws_found = Vec::new();
        collect_markdown_in_dir(&agent_ws, &mut ws_found);
        for p in ws_found {
            doc_candidates.push((p, Some(agent_id.clone()), default_ws.clone()));
        }

        let mut direct_found = Vec::new();
        collect_markdown_in_dir(agent_path, &mut direct_found);
        for p in direct_found {
            doc_candidates.push((p, Some(agent_id.clone()), default_ws.clone()));
        }
    }

    let mut seen_docs = BTreeSet::new();
    let mut doc_items = Vec::new();
    for (path, agent_id, workspace) in doc_candidates {
        let canon = canonical_string(&path);
        if !seen_docs.insert(canon.clone()) {
            continue;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                outcome
                    .warnings
                    .push(format!("skipped unreadable {}: {e}", path.display()));
                continue;
            }
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let display = path
            .strip_prefix(openclaw_dir)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| path.display().to_string());
        let session_key = match agent_id {
            Some(ref id) => format!("openclaw:doc:{id}:{display}"),
            None => format!("openclaw:doc:{display}"),
        };
        doc_items.push(ImportItem {
            kind: ItemKind::Doc,
            source_key: format!("openclaw:doc:{canon}"),
            display_path: display.clone(),
            session_key,
            document_ref: Some(display),
            workspace,
            category: "fact",
            sha256: sha256_hex(trimmed),
            text: trimmed.to_owned(),
            turn_count: None,
            db: None,
        });
    }
    doc_items.sort_by(|a, b| a.source_key.cmp(&b.source_key));
    outcome.items.extend(doc_items);

    let mut session_items = Vec::new();
    for (agent_id, agent_path) in &agent_dirs {
        let agent_ws = agent_path.join("workspace");
        let default_ws = agent_workspace_map
            .get(agent_id)
            .cloned()
            .or_else(|| agent_ws.is_dir().then(|| canonical_string(&agent_ws)))
            .or_else(|| {
                inherits_default_ws(agent_id)
                    .then(|| inherited_default_ws.clone())
                    .flatten()
            });

        let sessions_dir = agent_path.join("sessions");
        let db = agent_path.join("agent").join("openclaw-agent.sqlite");
        if db.is_file() {
            let canon = canonical_string(&db);
            let display = db
                .strip_prefix(openclaw_dir)
                .map(|r| r.display().to_string())
                .unwrap_or_else(|_| db.display().to_string());
            let mut warnings = Vec::new();
            let mut errors = Vec::new();
            let cold = sessions_dir.join("cold");
            let res = openclaw_db::for_each_window(
                &db,
                &cold,
                None,
                &mut warnings,
                &mut errors,
                |w, events| {
                    let parsed = parse_openclaw_events(
                        events,
                        w.is_group || looks_like_group_marker(&w.session_key),
                        Some(w.session_key.clone()),
                        &w.session_key,
                        default_ws.as_deref(),
                    );
                    if parsed.is_group && !include_groups {
                        outcome.skipped_groups += 1;
                        return;
                    }
                    if parsed.turn_count == 0 || parsed.transcript.trim().is_empty() {
                        return;
                    }
                    let digest = sha256_hex(&parsed.transcript);
                    let doc_ref = format!("{display}#{}", w.session_id);
                    session_items.push(ImportItem {
                        kind: ItemKind::Session,
                        source_key: format!("openclaw:session:{canon}#{}", w.session_id),
                        display_path: doc_ref.clone(),
                        session_key: parsed.session_key,
                        document_ref: Some(doc_ref),
                        workspace: parsed.workspace,
                        category: "fact",
                        text: String::new(),
                        sha256: digest,
                        turn_count: Some(parsed.turn_count),
                        db: Some(DbSession {
                            db: db.clone(),
                            cold: cold.clone(),
                            id: w.session_id.clone(),
                        }),
                    });
                },
            );
            outcome.warnings.extend(warnings);
            for (sid, e) in errors {
                session_items.retain(|i: &ImportItem| {
                    i.db.as_ref().is_none_or(|d| d.db != db || d.id != sid)
                });
                outcome.errors.push(e);
            }
            if let Err(e) = res {
                outcome.errors.push(e);
            }
            continue;
        }

        if !sessions_dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&sessions_dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            })
            .collect();
        files.sort();

        for file in files {
            let parsed = match parse_openclaw_session(&file, agent_id, default_ws.as_deref()) {
                Ok(p) => p,
                Err(e) => {
                    outcome.warnings.push(e);
                    continue;
                }
            };
            if parsed.is_group && !include_groups {
                outcome.skipped_groups += 1;
                continue;
            }
            if parsed.turn_count == 0 || parsed.transcript.trim().is_empty() {
                continue;
            }
            let canon = canonical_string(&file);
            let display = file
                .strip_prefix(openclaw_dir)
                .map(|r| r.display().to_string())
                .unwrap_or_else(|_| file.display().to_string());
            let digest = sha256_hex(&parsed.transcript);
            session_items.push(ImportItem {
                kind: ItemKind::Session,
                source_key: format!("openclaw:session:{canon}"),
                display_path: display.clone(),
                session_key: parsed.session_key,
                document_ref: Some(display),
                workspace: parsed.workspace,
                category: "fact",
                text: parsed.transcript,
                sha256: digest,
                turn_count: Some(parsed.turn_count),
                db: None,
            });
        }
    }
    outcome.items.extend(session_items);
    Ok(outcome)
}

fn discover_files(paths: &[String], cwd: &str) -> Result<DiscoveryOutcome, String> {
    let mut outcome = DiscoveryOutcome::default();
    let mut seen = BTreeSet::new();
    let base = Path::new(cwd);
    for raw in paths {
        let p = Path::new(raw);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        };
        if !full.is_file() {
            return Err(format!("file not found: {raw}"));
        }
        let canon = canonical_string(&full);
        if !seen.insert(canon.clone()) {
            continue;
        }
        let text =
            std::fs::read_to_string(&full).map_err(|e| format!("could not read {raw}: {e}"))?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fname = full
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(raw.as_str());
        outcome.items.push(ImportItem {
            kind: ItemKind::Doc,
            source_key: format!("file:{canon}"),
            display_path: raw.clone(),
            session_key: format!("doc:{fname}"),
            document_ref: Some(raw.clone()),
            workspace: None,
            category: "fact",
            sha256: sha256_hex(trimmed),
            text: trimmed.to_owned(),
            turn_count: None,
            db: None,
        });
    }
    Ok(outcome)
}

#[must_use]
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(1);
    if trimmed.chars().count() <= limit {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for para in trimmed.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let p_len = p.chars().count();
        if p_len > limit {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let mut buf = String::new();
            let mut count = 0usize;
            for ch in p.chars() {
                if count >= limit {
                    chunks.push(std::mem::take(&mut buf));
                    count = 0;
                }
                buf.push(ch);
                count += 1;
            }
            if !buf.is_empty() {
                chunks.push(buf);
            }
            continue;
        }
        let sep_len = if current.is_empty() { 0 } else { 2 };
        if current_len + sep_len + p_len > limit {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
            current_len += 2;
        }
        current.push_str(p);
        current_len += p_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[derive(Clone)]
enum ExecutionMode {
    Worker {
        bin: String,
        worker_config: PathBuf,
        provider: String,
        server_url: String,
        server_override: Option<String>,
    },
    Passthrough {
        server_url: String,
        token: Bearer,
    },
}

impl ExecutionMode {
    fn label(&self) -> String {
        match self {
            Self::Worker { provider, .. } => format!("learn from the text with {provider}"),
            Self::Passthrough { server_url, .. } => {
                format!("store the text as it is ({server_url})")
            }
        }
    }

    fn server(&self) -> String {
        let (Self::Worker { server_url, .. } | Self::Passthrough { server_url, .. }) = self;
        if is_personal_cloud_origin(server_url) {
            return LEGACY_CLOUD_URL.to_owned();
        }
        origin_of(server_url).unwrap_or_else(|_| server_url.clone())
    }
}

fn select_execution_mode(
    args: &ImportArgs,
    explicit_config: Option<&str>,
    worker_cfg: Option<&WorkerConfigSummary>,
    sys: &Sys,
) -> Result<ExecutionMode, String> {
    if !args.passthrough
        && let Some(cfg) = worker_cfg
        && cfg.exists
        && !cfg.is_passthrough()
    {
        let env_path = env_value(&sys.env, "PATH").unwrap_or_default();
        if !env_path.is_empty()
            && let Some(bin) = find_worker_binary(&hook_binary_path(), &env_path)
        {
            return Ok(ExecutionMode::Worker {
                bin,
                worker_config: cfg.path.clone(),
                provider: cfg.provider.clone(),
                server_url: args
                    .url
                    .clone()
                    .or_else(|| read_settings(&sys.env).url)
                    .unwrap_or_else(|| cfg.server_url.clone()),
                server_override: args.url.clone(),
            });
        }
        if cfg.provider == "cloud" {
            return Err(
                "could not find superaligned-worker on PATH, and Superaligned Cloud needs it to learn from these files; pass --no-model to store them as written"
                    .to_owned(),
            );
        }
    }
    let server_url = base_of(explicit_config, args.url.as_deref(), sys)?;
    let token = match token_of(&server_url, sys) {
        Bearer::None => worker_cfg
            .filter(|c| same_cloud_origin(&c.server_url, &server_url))
            .map(|c| c.token.clone())
            .unwrap_or_default(),
        token => token,
    };
    Ok(ExecutionMode::Passthrough { server_url, token })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Applied {
    written: Vec<String>,
    kept: Vec<String>,
}

async fn post_operations(
    http: &reqwest::Client,
    server_url: &str,
    token: &Bearer,
    graph: &str,
    body: &Value,
) -> Result<Result<Value, (u16, String)>, String> {
    let url = format!(
        "{}/v1/graphs/{graph}/apply",
        server_url.trim_end_matches('/')
    );
    let req = http
        .post(&url)
        .header("content-type", "application/json")
        .timeout(APPLY_TIMEOUT)
        .body(body.to_string());
    let res = token
        .send(req)
        .await
        .map_err(|e| send_failure(server_url, &e))?;
    let status = res.status().as_u16();
    let ok = (200..300).contains(&status);
    let text = res.text().await;
    if ok {
        let text = text.map_err(|e| format!("could not read the reply from {server_url}: {e}"))?;
        return serde_json::from_str(&text)
            .map(Ok)
            .map_err(|e| format!("invalid reply from {server_url}: {e}"));
    }
    let text = text.unwrap_or_default();
    let msg = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.trim().to_owned());
    Ok(Err((status, msg)))
}

async fn retract_dropped(
    http: &reqwest::Client,
    server_url: &str,
    token: &Bearer,
    graph: &str,
    document: &str,
    id: &str,
) -> Result<(), String> {
    let body = json!({
        "operations": [{
            "op": "retract",
            "target_id": id,
            "reason": format!("no longer in {document}"),
        }],
    });
    match post_operations(http, server_url, token, graph, &body).await? {
        Ok(_) | Err((404 | 409, _)) => Ok(()),
        Err((status, msg)) => Err(format!("HTTP {status}: {msg}")),
    }
}

async fn apply_passthrough(
    shared_http: Option<&reqwest::Client>,
    server_url: &str,
    token: &Bearer,
    graph: &str,
    item: &ImportItem,
    text: &str,
    previous: &[String],
) -> Result<Applied, String> {
    let mut applied = Applied::default();
    let chunks = chunk_text(text, MAX_CHUNK_CHARS);
    if chunks.is_empty() {
        return Ok(applied);
    }
    let owned_http;
    let http = match shared_http {
        Some(c) => c,
        None => {
            owned_http = client()?;
            &owned_http
        }
    };
    let hash_prefix = &item.sha256[..item.sha256.len().min(16)];
    let src = sha256_hex(&item.source_key);
    let src_prefix = &src[..16];
    let after = if previous.is_empty() {
        String::new()
    } else {
        format!(":{}", &sha256_hex(&previous.join(","))[..16])
    };

    for (batch_idx, chunk_batch) in chunks.chunks(MAX_OPS_PER_BATCH).enumerate() {
        let mut ops = Vec::with_capacity(chunk_batch.len());
        for chunk in chunk_batch {
            let mut op = Map::new();
            op.insert("op".to_owned(), json!("write"));
            op.insert("content".to_owned(), json!(chunk));
            op.insert("category".to_owned(), json!(item.category));
            op.insert("condition".to_owned(), json!("if_absent_by_hash"));
            op.insert("session_key".to_owned(), json!(item.session_key));
            if let Some(ref doc_ref) = item.document_ref
                && !doc_ref.trim().is_empty()
            {
                op.insert("document_ref".to_owned(), json!(doc_ref));
            }
            if let Some(ref ws) = item.workspace
                && !ws.trim().is_empty()
            {
                op.insert("workspace".to_owned(), json!(ws));
            }
            ops.push(Value::Object(op));
        }
        let ops_hash = operations_hash(&ops);
        let body = json!({
            "idempotency_key": format!("import:{graph}:{src_prefix}:{hash_prefix}:{batch_idx}:{ops_hash}{after}"),
            "session_key": item.session_key,
            "operations": ops,
        });
        let reply = post_operations(http, server_url, token, graph, &body)
            .await?
            .map_err(|(status, msg)| format!("HTTP {status}: {msg}"))?;
        for result in reply["results"].as_array().into_iter().flatten() {
            if let Some(id) = result["kept_id"].as_str() {
                applied.kept.push(id.to_owned());
            } else if let Some(id) = result["id"].as_str() {
                applied.written.push(id.to_owned());
            }
        }
    }
    Ok(applied)
}

async fn apply_via_worker(
    bin: &str,
    worker_config: &Path,
    server_override: Option<&str>,
    graph: &str,
    item: &ImportItem,
    text: &str,
) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!(
        "sa-import-{}-{}.txt",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let werr =
        |e: std::io::Error| format!("could not write temp import file {}: {e}", tmp.display());
    let mut f = crate::platform::private_opts()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(werr)?;
    let written = f.write_all(text.as_bytes());
    drop(f);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(werr(e));
    }

    let mut cmd = crate::platform::tokio_command(bin);
    cmd.arg("import")
        .arg("--config")
        .arg(worker_config)
        .arg("--graph")
        .arg(graph)
        .arg("--session-key")
        .arg(&item.session_key);
    if let Some(ref ws) = item.workspace
        && !ws.trim().is_empty()
    {
        cmd.arg("--workspace").arg(ws);
    }
    if let Some(url) = server_override {
        cmd.arg("--server-url").arg(url);
    }
    cmd.arg(&tmp);

    let output = cmd.output().await;
    let _ = std::fs::remove_file(&tmp);

    match output {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let detail = if stderr.is_empty() { stdout } else { stderr };
            Err(format!("superaligned-worker import failed: {detail}"))
        }
        Err(e) => Err(format!("could not run {bin}: {e}")),
    }
}

async fn apply_item(
    mode: &ExecutionMode,
    shared_http: Option<&reqwest::Client>,
    target_graph: &str,
    item: &ImportItem,
    previous: &[String],
) -> Result<Option<Applied>, String> {
    let text = item_text(item)?;
    match mode {
        ExecutionMode::Worker {
            bin,
            worker_config,
            server_override,
            ..
        } => apply_via_worker(
            bin,
            worker_config,
            server_override.as_deref(),
            target_graph,
            item,
            &text,
        )
        .await
        .map(|()| None),
        ExecutionMode::Passthrough { server_url, token } => apply_passthrough(
            shared_http,
            server_url,
            token,
            target_graph,
            item,
            &text,
            previous,
        )
        .await
        .map(Some),
    }
}

fn checkpoint_key(item: &ImportItem, server: &str) -> String {
    format!("{server} {}", item.source_key)
}

fn imported_entry<'a>(
    checkpoint: &'a CheckpointMap,
    item: &ImportItem,
    server: &str,
    graph: &str,
) -> Option<&'a CheckpointEntry> {
    checkpoint
        .get(&checkpoint_key(item, server))
        .or_else(|| checkpoint.get(&item.source_key))
        .filter(|e| e.graph == graph)
}

pub async fn run_import(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let mut stdout = std::io::stdout();
    run_import_with_progress(argv, explicit_config, sys, &mut stdout).await
}

pub async fn run_import_with_progress(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
    progress: &mut (dyn std::io::Write + Send),
) -> CommandResult {
    if argv.is_empty() {
        return CommandResult {
            exit_code: 1,
            out: import_usage(),
            err: Vec::new(),
        };
    }
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(import_usage());
    }
    if argv
        .iter()
        .any(|a| !a.starts_with("--") && is_pack(a, &sys.cwd))
    {
        return run_pack_import(argv, explicit_config, sys).await;
    }
    let args = match parse_import_args(argv) {
        Ok(a) => a,
        Err(e) => {
            let mut err = vec![e];
            err.extend(import_usage());
            return CommandResult::fail(err);
        }
    };

    let target_graph = match &args.graph {
        Some(g) => match parse_graph_name(g) {
            Ok(parsed) => parsed.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };

    let mut discovery = match &args.source {
        ImportSource::OpenClaw => {
            let openclaw_dir = match &args.dir {
                Some(raw) => expand_path(raw, &sys.home, Path::new(&sys.cwd)),
                None => Path::new(&sys.home).join(".openclaw"),
            };
            match discover_openclaw(
                &openclaw_dir,
                &sys.home,
                args.agent.as_deref(),
                args.include_groups,
            ) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::ClaudeMemory => match sources::discover_claude_memory(&sys.home) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        ImportSource::ClaudeMd(paths) => {
            match sources::discover_markdown_source("claude-md", paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::AgentsMd(paths) => {
            match sources::discover_markdown_source("agents-md", paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::CursorRules(paths) => {
            match sources::discover_markdown_source("cursor-rules", paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::SkillMd(paths) => {
            match sources::discover_markdown_source("skill-md", paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::ChatGpt(paths) => {
            match sources::discover_chatgpt_export(paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::Claude(paths) => {
            match sources::discover_claude_export(paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::Obsidian(paths) => {
            match sources::discover_obsidian(paths, &sys.cwd, &sys.home) {
                Ok(d) => d,
                Err(e) => return CommandResult::fail(vec![e]),
            }
        }
        ImportSource::Files(files) => match discover_files(files, &sys.cwd) {
            Ok(d) => d,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };

    let app_ids = app_sessions::load(&sys.home);
    let found = discovery.items.len();
    discovery
        .items
        .retain(|item| !app_sessions::owns(&app_ids, item));
    let skipped_app_sessions = found - discovery.items.len();
    let app_line = (skipped_app_sessions > 0)
        .then(|| format!("skipped (chats of Superaligned Desktop): {skipped_app_sessions}"));

    let ckpt_path = checkpoint_path(&sys.home);
    let mut checkpoint = match load_checkpoint(&ckpt_path) {
        Ok(m) => m,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let worker_cfg = load_worker_config_summary(&sys.home).ok();
    let mode = match select_execution_mode(&args, explicit_config, worker_cfg.as_ref(), sys) {
        Ok(m) => m,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let worker_max_concurrency = worker_cfg.as_ref().and_then(|c| c.max_concurrency);
    let cap = concurrency::resolve_max_concurrency(args.concurrency, worker_max_concurrency, &mode);
    let server = mode.server();
    let is_imported = |checkpoint: &CheckpointMap, item: &ImportItem| {
        !args.reset_checkpoint
            && imported_entry(checkpoint, item, &server, &target_graph)
                .is_some_and(|e| e.sha256 == item.sha256)
    };

    let source_tag = args.source.tag();

    if args.dry_run {
        let mut doc_lines = Vec::new();
        let mut session_lines = Vec::new();
        let mut skipped_cached = 0usize;
        let mut by_workspace: BTreeMap<Option<String>, usize> = BTreeMap::new();
        for item in &discovery.items {
            let cached = is_imported(&checkpoint, item);
            if cached {
                skipped_cached += 1;
            }
            *by_workspace.entry(item.workspace.clone()).or_insert(0) += 1;
            let tag = if cached { " [already imported]" } else { "" };
            match item.kind {
                ItemKind::Doc => doc_lines.push(format!("  {}{tag}", item.display_path)),
                ItemKind::Session => {
                    let turns = item.turn_count.unwrap_or(0);
                    session_lines.push(format!("  {} ({turns} turns){tag}", item.display_path));
                }
            }
        }
        let total = discovery.items.len();
        let pending_count = total.saturating_sub(skipped_cached);
        if args.json {
            let workspaces: Vec<Value> = by_workspace
                .into_iter()
                .map(|(workspace, count)| json!({ "workspace": workspace, "count": count }))
                .collect();
            let payload = json!({
                "source": source_tag,
                "graph": target_graph,
                "total": total,
                "pending": pending_count,
                "already_imported": skipped_cached,
                "skipped_groups": discovery.skipped_groups,
                "skipped_app_sessions": skipped_app_sessions,
                "workspaces": workspaces,
                "warnings": discovery.warnings,
                "errors": discovery.errors,
            });
            let line = serde_json::to_string(&payload).unwrap_or_else(|_| payload.to_string());
            return CommandResult {
                exit_code: u32::from(!discovery.errors.is_empty()),
                out: vec![line],
                err: discovery.errors,
            };
        }
        let effective = effective_concurrency(pending_count, cap);
        let mut out = vec![
            format!("target graph: {target_graph}"),
            format!("mode: {}", mode.label()),
            format!("concurrency: {effective} (max {cap} for {pending_count} pending item(s))"),
        ];
        for w in &discovery.warnings {
            out.push(format!("warning: {w}"));
        }
        out.push(format!("docs: {}", doc_lines.len()));
        out.extend(doc_lines);
        out.push(format!("sessions: {}", session_lines.len()));
        out.extend(session_lines);
        out.push(format!("skipped (already imported): {skipped_cached}"));
        if pending_count == 0 && skipped_cached > 0 {
            out.push(IMPORT_AGAIN_HINT.to_owned());
        }
        out.push(format!(
            "skipped (group chats): {}",
            discovery.skipped_groups
        ));
        out.extend(app_line);
        out.push("dry run: no items were imported".to_owned());
        return CommandResult {
            exit_code: u32::from(!discovery.errors.is_empty()),
            out,
            err: discovery.errors,
        };
    }

    let mut out: Vec<String> = Vec::new();
    for w in &discovery.warnings {
        out.push(format!("warning: {w}"));
    }

    let mut skipped_cached = 0usize;
    let mut pending: VecDeque<(usize, ImportItem)> = VecDeque::new();
    for (idx, item) in discovery.items.into_iter().enumerate() {
        if is_imported(&checkpoint, &item) {
            skipped_cached += 1;
        } else {
            pending.push_back((idx, item));
        }
    }

    let pending_total = pending.len();
    let effective = effective_concurrency(pending_total, cap);
    let mut on_done = |done: usize| {
        if args.json {
            let line = json!({
                "source": source_tag,
                "done": done,
                "total": pending_total,
            });
            let _ = writeln!(progress, "{line}");
            let _ = progress.flush();
        }
    };
    let exec = match concurrency::execute_pending_items(
        pending,
        effective,
        &mode,
        &target_graph,
        &ckpt_path,
        &mut checkpoint,
        &mut on_done,
    )
    .await
    {
        Ok(res) => res,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let mut err = discovery.errors;
    err.extend(exec.failures);

    if args.json {
        let summary = json!({
            "source": source_tag,
            "graph": target_graph,
            "imported_docs": exec.imported_docs,
            "imported_sessions": exec.imported_sessions,
            "already_imported": skipped_cached,
            "skipped_groups": discovery.skipped_groups,
            "skipped_app_sessions": skipped_app_sessions,
            "failed": err.len(),
            "errors": err,
        });
        let line = serde_json::to_string(&summary).unwrap_or_else(|_| summary.to_string());
        return CommandResult {
            exit_code: u32::from(!err.is_empty()),
            out: vec![line],
            err,
        };
    }

    out.push(format!("target graph: {target_graph}"));
    out.push(format!("mode: {}", mode.label()));
    out.push(format!("concurrency: {effective} (max {cap})"));
    out.push(format!("imported docs: {}", exec.imported_docs));
    out.push(format!("imported sessions: {}", exec.imported_sessions));
    out.push(format!("skipped (already imported): {skipped_cached}"));
    if pending_total == 0 && skipped_cached > 0 {
        out.push(IMPORT_AGAIN_HINT.to_owned());
    }
    out.push(format!(
        "skipped (group chats): {}",
        discovery.skipped_groups
    ));
    out.extend(app_line);
    out.push(format!("failed: {}", err.len()));

    CommandResult {
        exit_code: u32::from(!err.is_empty()),
        out,
        err,
    }
}

#[cfg(test)]
mod tests;
