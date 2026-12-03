use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::buffer::Turn;
use crate::config::{HarnessKind, InferenceProvider};
use crate::mcp::{Mcp, SERVER, TOOLS};

pub const PROMPT: &str = "You keep a knowledge graph up to date from what an agent session or document says. You work only through the bfm graph tools; every call names the graph you are given.

Keep: durable facts, decisions and their reasons, preferences, people, projects, services and other named things as entities, and corrections to what the graph already holds.
Skip: chatter, greetings, acknowledgements, tool noise, transient status, and secrets such as keys, tokens and passwords.

1. Call graph_ontology_get first and use only the node and edge types it declares.
2. Read before you write: search for what the graph already holds (graph_search_lexical, graph_query) and inspect matches (graph_node_get, graph_edges_list, graph_traverse).
3. Link new knowledge to existing nodes by id. When something changed or was wrong, update the node (set_node), close it, or retract it with a reason instead of adding a duplicate.
4. Write with graph_apply in as few batches as you can, passing the session_key you are given. Operations look like {\"op\":\"write\",\"content\":\"...\",\"category\":\"fact\"}, {\"op\":\"add_node\",\"ref_id\":\"p\",\"type\":\"project\",\"properties\":{\"name\":\"...\"}}, {\"op\":\"add_edge\",\"type\":\"uses\",\"from\":\"p\",\"to\":\"<node id>\"}, {\"op\":\"set_node\",\"id\":\"<node id>\",\"type\":\"project\",\"properties\":{}}, {\"op\":\"retract\",\"target_id\":\"<id>\",\"reason\":\"...\"}. A ref_id names a node created in the same batch.
5. If a tool returns an error, fix the call and retry. If nothing is worth keeping, write nothing.

Follow the graph instructions when there are any. When you are done, reply with one short line.";

pub const CHECK: &str = "Call graph_ontology_get once for the graph named below, write nothing, and reply with one short line.";

pub const MAX_CHARS: usize = 24_000;
pub const MAX_ROUNDS: usize = 24;
const TIMEOUT: Duration = Duration::from_secs(600);
const TOKEN_ENV: &str = "SUPERALIGNED_MCP_TOKEN";

const STRIPPED: &[&str] = &[
    "SUPERALIGNED_TOKEN",
    "SUPERALIGNED_WORKER_TOKEN",
    "SUPERALIGNED_ACLP_TOKEN",
    "SUPERALIGNED_DATABASE_URL",
    "SUPERALIGNED_LLM_API_KEY",
    "SUPERALIGNED_ADMIN_TOKEN",
    "BFM_TOKEN",
    "BFM_WORKER_TOKEN",
    "BFM_WORKER_AUTH_TOKEN",
    "BFM_DATABASE_URL",
    "BFM_LLM_API_KEY",
    "BFM_AUTH_TOKEN",
    "BFM_ADMIN_TOKEN",
];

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
        let line = format!("[{} {}{ws}] {}\n", t.at, t.role, t.content.trim());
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

#[must_use]
pub fn called(provider: &InferenceProvider, out: &str, tool: &str) -> bool {
    let marker = match provider {
        InferenceProvider::Harness {
            kind: HarnessKind::ClaudeCode,
            ..
        } => format!("\"name\":\"mcp__{SERVER}__{tool}\""),
        InferenceProvider::Harness {
            kind: HarnessKind::Codex,
            ..
        } => format!("\"server\":\"{SERVER}\",\"tool\":\"{tool}\""),
        InferenceProvider::Harness {
            kind: HarnessKind::OpenCode,
            ..
        } => format!("\"tool\":\"{SERVER}_{tool}\""),
        _ => format!("{tool}\n"),
    };
    out.contains(&marker)
}

pub fn command(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    dir: &Path,
) -> Result<Command, String> {
    let mut cmd = Command::new(bin.unwrap_or(match kind {
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::Codex => "codex",
        HarnessKind::OpenCode => "opencode",
    }));
    match kind {
        HarnessKind::ClaudeCode => {
            let mut server = json!({"type": "http", "url": mcp.url});
            if let Some(t) = &mcp.token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let p = dir.join("mcp.json");
            std::fs::write(&p, json!({"mcpServers": {SERVER: server}}).to_string())
                .map_err(|e| format!("write mcp config: {e}"))?;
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
                r#"{"disableAllHooks":true}"#,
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
                "--disable",
                "hooks",
                "-c",
                "web_search=\"disabled\"",
                "-c",
            ])
            .arg(format!("mcp_servers.{SERVER}.url=\"{}\"", mcp.url))
            .arg("-c")
            .arg(format!(
                "mcp_servers.{SERVER}.enabled_tools=[{}]",
                tools.join(",")
            ))
            .arg("-c")
            .arg(format!(
                "mcp_servers.{SERVER}.default_tools_approval_mode=\"approve\""
            ));
            if let Some(t) = &mcp.token {
                cmd.arg("-c")
                    .arg(format!(
                        "mcp_servers.{SERVER}.bearer_token_env_var=\"{TOKEN_ENV}\""
                    ))
                    .env(TOKEN_ENV, t);
            }
        }
        HarnessKind::OpenCode => {
            let mut server = json!({"type": "remote", "url": mcp.url});
            if let Some(t) = &mcp.token {
                server["headers"] = json!({"Authorization": format!("Bearer {t}")});
            }
            let mut perms = vec![json!({"action": "*", "resource": "*", "effect": "deny"})];
            perms.extend(TOOLS.iter().map(
                |t| json!({"action": format!("{SERVER}_{t}"), "resource": "*", "effect": "allow"}),
            ));
            let cfg = json!({"mcp": {"servers": {SERVER: server}}, "permissions": perms});
            cmd.args(["run", "--standalone", "--format", "json", "--archived"])
                .env("OPENCODE_CONFIG_CONTENT", cfg.to_string());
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
    cmd.current_dir(dir)
        .env("PWD", dir)
        .env("ACLP_CONFIG_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(cmd)
}

async fn harness(
    kind: HarnessKind,
    bin: Option<&str>,
    model: Option<&str>,
    mcp: &Mcp,
    prompt: &str,
) -> Result<String, String> {
    let dir = std::env::temp_dir().join(format!(
        "bfm-worker-agent-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create agent dir: {e}"))?;
    let res = spawn(kind, bin, model, mcp, prompt, &dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    res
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
    let mut child = command(kind, bin, model, mcp, dir)?
        .spawn()
        .map_err(|e| format!("spawn {name}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("{name} timed out"))?
        .map_err(|e| format!("wait for {name}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("{name} exited with {}: {}", out.status, err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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
    let mut msgs = vec![
        json!({"role": "system", "content": PROMPT}),
        json!({"role": "user", "content": task}),
    ];
    let mut log = String::new();
    for _ in 0..MAX_ROUNDS {
        let mut req = http
            .post(&url)
            .json(&json!({"model": model, "messages": msgs, "tools": tools}));
        if let Some(k) = api_key {
            req = req.bearer_auth(k);
        }
        let res = req.send().await.map_err(|e| format!("llm request: {e}"))?;
        let status = res.status();
        if !status.is_success() {
            let text = res.text().await.unwrap_or_default();
            return Err(format!("llm returned HTTP {status}: {text}"));
        }
        let raw: Value = res
            .json()
            .await
            .map_err(|e| format!("decode llm response: {e}"))?;
        let msg = raw
            .pointer("/choices/0/message")
            .cloned()
            .ok_or_else(|| "llm response has no choices[0].message".to_owned())?;
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        msgs.push(msg);
        if calls.is_empty() {
            return Ok(log);
        }
        for c in calls {
            let name = c.pointer("/function/name").and_then(Value::as_str);
            let name = name.unwrap_or_default();
            let args = c
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .and_then(|a| serde_json::from_str::<Value>(a).ok());
            let out = match args {
                Some(a) => mcp.call(name, a).await?,
                None => "error: arguments are not a JSON object".to_owned(),
            };
            log.push_str(name);
            log.push('\n');
            msgs.push(json!({"role": "tool", "tool_call_id": c["id"], "content": out}));
        }
    }
    Ok(log)
}

pub struct Agent {
    pub provider: InferenceProvider,
    pub mcp: Mcp,
    pub instructions: BTreeMap<String, String>,
    http: reqwest::Client,
}

impl Agent {
    pub fn new(
        provider: InferenceProvider,
        mcp: Mcp,
        instructions: BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| format!("build llm http client: {e}"))?;
        Ok(Self {
            provider,
            mcp,
            instructions,
            http,
        })
    }

    pub async fn run(&self, graph: &str, source: &str, body: &str) -> Result<String, String> {
        let task = task(
            graph,
            self.instructions.get(graph).map(String::as_str),
            source,
            body,
        );
        match &self.provider {
            InferenceProvider::Passthrough => Ok(String::new()),
            InferenceProvider::OpenAi {
                base_url,
                model,
                api_key,
            } => {
                chat(
                    &self.http,
                    base_url,
                    model,
                    api_key.as_deref(),
                    &self.mcp,
                    graph,
                    &task,
                )
                .await
            }
            InferenceProvider::Harness { kind, model, bin } => {
                let prompt = format!("{PROMPT}\n\n{task}");
                harness(*kind, bin.as_deref(), model.as_deref(), &self.mcp, &prompt).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    type Envs = Vec<(String, Option<String>)>;

    fn mcp(token: Option<&str>) -> Mcp {
        Mcp::new("http://127.0.0.1:8787/", token.map(str::to_owned))
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn built(kind: HarnessKind, token: Option<&str>) -> (Vec<String>, Envs, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("bfm-agent-ut-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cmd =
            command(kind, None, Some("m1"), &mcp(token), &dir).unwrap_or_else(|e| panic!("{e}"));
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
        assert!(TOOLS.contains(&"graph_apply"));
        assert!(TOOLS.contains(&"graph_ontology_get"));
        for t in TOOLS {
            for bad in [
                "erase",
                "delete",
                "create",
                "import",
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
    fn claude_gets_only_the_bfm_server_and_its_allowlisted_tools() {
        let (args, envs, dir) = built(HarnessKind::ClaudeCode, Some("tok"));
        assert_eq!(args[0], "claude");
        assert!(args.contains(&"--strict-mcp-config".to_owned()));
        assert_eq!(after(&args, "--tools"), "");
        assert_eq!(after(&args, "--model"), "m1");
        assert_eq!(after(&args, "--output-format"), "stream-json");
        let allowed: Vec<&str> = after(&args, "--allowedTools").split(',').collect();
        assert_eq!(allowed.len(), TOOLS.len());
        assert!(allowed.iter().all(|t| t.starts_with("mcp__bfm__graph_")));
        let cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(after(&args, "--mcp-config")).unwrap_or_default(),
        )
        .unwrap_or_default();
        assert_eq!(
            cfg,
            json!({"mcpServers": {"bfm": {"type": "http", "url": "http://127.0.0.1:8787/mcp", "headers": {"Authorization": "Bearer tok"}}}})
        );
        assert!(!args.iter().any(|a| a.contains("tok\"") || a == "tok"));
        assert_eq!(env(&envs, "SUPERALIGNED_TOKEN"), Some(&None));
        assert_eq!(env(&envs, "BFM_WORKER_TOKEN"), Some(&None));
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
            "mcp_servers.bfm.url=\"http://127.0.0.1:8787/mcp\"".to_owned(),
            format!(
                "mcp_servers.bfm.enabled_tools=[{}]",
                TOOLS.map(|t| format!("\"{t}\"")).join(",")
            ),
            "mcp_servers.bfm.default_tools_approval_mode=\"approve\"".to_owned(),
            "mcp_servers.bfm.bearer_token_env_var=\"SUPERALIGNED_MCP_TOKEN\"".to_owned(),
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
    fn opencode_denies_everything_but_the_allowlisted_bfm_tools() {
        let (args, envs, dir) = built(HarnessKind::OpenCode, None);
        assert_eq!(&args[..2], ["opencode", "run"]);
        assert_eq!(after(&args, "--format"), "json");
        let cfg: Value = env(&envs, "OPENCODE_CONFIG_CONTENT")
            .and_then(Option::as_deref)
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        assert_eq!(
            cfg["mcp"]["servers"]["bfm"],
            json!({"type": "remote", "url": "http://127.0.0.1:8787/mcp"})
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
        assert_eq!(allowed, TOOLS.map(|t| format!("bfm_{t}")));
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
            is_group: false,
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
    fn each_provider_reports_a_tool_call_in_its_own_output() {
        let h = |kind| InferenceProvider::Harness {
            kind,
            model: None,
            bin: None,
        };
        let t = "graph_ontology_get";
        assert!(called(
            &h(HarnessKind::ClaudeCode),
            r#"{"type":"tool_use","name":"mcp__bfm__graph_ontology_get"}"#,
            t
        ));
        assert!(!called(
            &h(HarnessKind::ClaudeCode),
            r#"{"tools":["mcp__bfm__graph_ontology_get"]}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::Codex),
            r#"{"type":"mcp_tool_call","server":"bfm","tool":"graph_ontology_get"}"#,
            t
        ));
        assert!(called(
            &h(HarnessKind::OpenCode),
            r#"{"part":{"tool":"bfm_graph_ontology_get"}}"#,
            t
        ));
        assert!(called(
            &InferenceProvider::Passthrough,
            "graph_ontology_get\n",
            t
        ));
        assert!(!called(&h(HarnessKind::OpenCode), "done", t));
    }
}
