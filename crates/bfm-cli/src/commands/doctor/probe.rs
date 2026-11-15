use std::any::Any;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bfm_core::compat::Env;
use bfm_core::json::num;
use serde_json::Value;

use crate::harness::aclp_cli::{Aclp, OLD_SERVER, SERVER, is_ours};
use crate::harness::plan::path_join;

type Reader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Stage = Box<dyn Fn(&str) -> Result<Scratch, String> + Send + Sync>;

const START_MS: u64 = 10_000;
const PROMPT_MS: u64 = 20_000;
const PROBE_PROMPT: &str = "bfm doctor hook probe: synthetic prompt, nothing to remember";

pub struct Spawn {
    pub cmd: String,
    pub stdin: String,
    pub env: Vec<(String, String)>,
    pub cwd: String,
    pub timeout_ms: u64,
}

pub struct Spawned {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub ms: u64,
    pub timed_out: bool,
}

pub struct Scratch {
    pub dir: String,
    pub health: Box<dyn Fn() -> Option<String> + Send + Sync>,
    pub guard: Box<dyn Any + Send + Sync>,
}

pub struct Probe {
    pub home: String,
    pub env: Env,
    pub read: Reader,
    pub exists: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub aclp: Aclp,
    pub spawn: Box<dyn Fn(&Spawn) -> Spawned + Send + Sync>,
    pub scratch: Stage,
    pub prompt: bool,
}

#[derive(Default)]
pub struct Report {
    pub out: Vec<String>,
    pub err: Vec<String>,
}

struct CommandHook {
    id: &'static str,
    cfg: fn(&str, &Env) -> String,
    start: &'static str,
    ask: &'static str,
    payload: fn(&str, &str, &str, Option<&str>) -> String,
    shape: Shape,
}

#[derive(Clone, Copy)]
enum Shape {
    Additional,
    Modified,
    Plain,
    None,
}

struct Plugin {
    id: &'static str,
    path: fn(&str, &Env) -> String,
}

fn var<'a>(env: &'a Env, k: &str) -> Option<&'a str> {
    env.get(k).map(String::as_str).filter(|v| !v.is_empty())
}

fn rooted(env: &Env, k: &str, home: &str, dflt: &str) -> String {
    var(env, k)
        .filter(|v| v.starts_with('/'))
        .map_or_else(|| path_join(&[home, dflt]), str::to_owned)
}

fn xdg(env: &Env, home: &str) -> String {
    rooted(env, "XDG_CONFIG_HOME", home, ".config")
}

fn payload_claude(event: &str, sid: &str, cwd: &str, prompt: Option<&str>) -> String {
    let mut v = serde_json::json!({"hook_event_name": event, "session_id": sid, "cwd": cwd});
    if let (Some(p), Some(o)) = (prompt, v.as_object_mut()) {
        o.insert("prompt".to_owned(), serde_json::Value::String(p.to_owned()));
    }
    v.to_string()
}

fn payload_cursor(event: &str, sid: &str, cwd: &str, prompt: Option<&str>) -> String {
    let mut v = serde_json::json!({"hook_event_name": event, "conversation_id": sid, "cwd": cwd});
    if let (Some(p), Some(o)) = (prompt, v.as_object_mut()) {
        o.insert("prompt".to_owned(), serde_json::Value::String(p.to_owned()));
    }
    v.to_string()
}

fn payload_copilot(_: &str, sid: &str, cwd: &str, prompt: Option<&str>) -> String {
    let mut v = serde_json::json!({"sessionId": sid, "cwd": cwd});
    if let (Some(p), Some(o)) = (prompt, v.as_object_mut()) {
        o.insert("prompt".to_owned(), serde_json::Value::String(p.to_owned()));
        o.insert(
            "transformedPrompt".to_owned(),
            serde_json::Value::String(p.to_owned()),
        );
    }
    v.to_string()
}

fn cfg_claude(home: &str, _: &Env) -> String {
    path_join(&[home, ".claude", "settings.json"])
}

fn cfg_codex(home: &str, env: &Env) -> String {
    path_join(&[&rooted(env, "CODEX_HOME", home, ".codex"), "hooks.json"])
}

fn cfg_cursor(home: &str, _: &Env) -> String {
    path_join(&[home, ".cursor", "hooks.json"])
}

fn cfg_gemini(home: &str, env: &Env) -> String {
    path_join(&[
        &rooted(env, "GEMINI_CLI_HOME", home, ".gemini"),
        "settings.json",
    ])
}

fn cfg_copilot(home: &str, env: &Env) -> String {
    path_join(&[
        &rooted(env, "COPILOT_HOME", home, ".copilot"),
        "hooks",
        "aclp.json",
    ])
}

fn cfg_kiro(home: &str, _: &Env) -> String {
    path_join(&[home, ".kiro", "hooks", "aclp.json"])
}

const COMMAND_HOOKS: [CommandHook; 6] = [
    CommandHook {
        id: "claude-code",
        cfg: cfg_claude,
        start: "SessionStart",
        ask: "UserPromptSubmit",
        payload: payload_claude,
        shape: Shape::Additional,
    },
    CommandHook {
        id: "codex",
        cfg: cfg_codex,
        start: "SessionStart",
        ask: "UserPromptSubmit",
        payload: payload_claude,
        shape: Shape::Additional,
    },
    CommandHook {
        id: "cursor",
        cfg: cfg_cursor,
        start: "sessionStart",
        ask: "beforeSubmitPrompt",
        payload: payload_cursor,
        shape: Shape::None,
    },
    CommandHook {
        id: "gemini-cli",
        cfg: cfg_gemini,
        start: "SessionStart",
        ask: "BeforeAgent",
        payload: payload_claude,
        shape: Shape::Additional,
    },
    CommandHook {
        id: "copilot-cli",
        cfg: cfg_copilot,
        start: "sessionStart",
        ask: "userPromptTransformed",
        payload: payload_copilot,
        shape: Shape::Modified,
    },
    CommandHook {
        id: "kiro-cli",
        cfg: cfg_kiro,
        start: "SessionStart",
        ask: "PromptSubmit",
        payload: payload_claude,
        shape: Shape::Plain,
    },
];

fn plugin_opencode(home: &str, env: &Env) -> String {
    path_join(&[&xdg(env, home), "opencode", "plugins", "aclp.js"])
}

fn plugin_omp(home: &str, env: &Env) -> String {
    let dir = rooted(env, "PI_CODING_AGENT_DIR", home, ".omp/agent");
    path_join(&[&dir, "extensions", "aclp.ts"])
}

fn plugin_amp(home: &str, env: &Env) -> String {
    path_join(&[&xdg(env, home), "amp", "plugins", "aclp.ts"])
}

fn plugin_cline(home: &str, _: &Env) -> String {
    path_join(&[home, ".cline", "plugins", "aclp.ts"])
}

const PLUGINS: [Plugin; 4] = [
    Plugin {
        id: "opencode",
        path: plugin_opencode,
    },
    Plugin {
        id: "omp",
        path: plugin_omp,
    },
    Plugin {
        id: "amp",
        path: plugin_amp,
    },
    Plugin {
        id: "cline-cli",
        path: plugin_cline,
    },
];

fn words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut open = false;

    for c in cmd.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, c) if c.is_whitespace() => {
                if open || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }

    if open || !cur.is_empty() {
        out.push(cur);
    }

    out
}

fn collect(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) if s.contains("aclp-hook") => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        Value::Object(o) => o.iter().for_each(|(_, x)| collect(x, out)),
        _ => {}
    }
}

fn hook_command(raw: &str, harness: &str, event: &str) -> Option<String> {
    let doc = serde_json::from_str::<Value>(raw)
        .or_else(|_| serde_json::from_str::<Value>(&crate::harness::install::strip_jsonc(raw)))
        .ok()?;
    let mut all = Vec::new();
    collect(&doc, &mut all);
    all.into_iter().find(|c| {
        let w = words(c);
        matches!(w.as_slice(), [.., h, e] if h == harness && e == event)
    })
}

fn registry_json(raw: &str) -> Result<String, String> {
    let doc = serde_json::from_str::<Value>(raw).map_err(|e| format!("servers.json: {e}"))?;
    let entry = doc
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|s| {
            let named = |n: &str| {
                s.iter()
                    .find(|e| e.get("name").and_then(Value::as_str) == Some(n))
            };
            named(SERVER).or_else(|| named(OLD_SERVER))
        })
        .cloned()
        .ok_or_else(|| format!("servers.json has no {SERVER} entry"))?;
    let auth = entry
        .get("auth")
        .and_then(|a| a.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("none");
    if auth != "none" {
        return Err(format!(
            "{SERVER} needs {auth} credentials, which the probe does not use"
        ));
    }
    Ok(Value::Object(
        vec![
            ("version".to_owned(), num(1.0)),
            ("servers".to_owned(), Value::Array(vec![entry])),
        ]
        .into_iter()
        .collect(),
    )
    .to_string())
}

enum Delivery {
    Ok,
    Failed(String),
}

fn delivery(health: Option<String>) -> Delivery {
    let Some(raw) = health else {
        return Delivery::Failed(format!(
            "nothing was delivered to {SERVER}; check that it is registered for this harness with the event on"
        ));
    };
    let entry = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|d| d.get(SERVER).or_else(|| d.get(OLD_SERVER)).cloned());
    match entry {
        None => Delivery::Failed(format!("nothing was delivered to {SERVER}")),
        Some(e) if e.get("ok").and_then(Value::as_bool) == Some(true) => Delivery::Ok,
        Some(e) => Delivery::Failed(
            e.get("error")
                .and_then(Value::as_str)
                .unwrap_or("delivery failed")
                .to_owned(),
        ),
    }
}

fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}

fn context_bytes(shape: Shape, stdout: &str, prompt: &str) -> Option<usize> {
    let text = stdout.trim();
    if text.is_empty() {
        return Some(0);
    }
    match shape {
        Shape::None => None,
        Shape::Plain => Some(text.len()),
        Shape::Additional => {
            let doc = serde_json::from_str::<Value>(text).ok()?;
            let ctx = doc
                .get("hookSpecificOutput")
                .and_then(|h| h.get("additionalContext"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(ctx.len())
        }
        Shape::Modified => {
            let doc = serde_json::from_str::<Value>(text).ok()?;
            let m = doc
                .get("modifiedTransformedPrompt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(m.trim_end().len().saturating_sub(prompt.len()))
        }
    }
}

fn kib(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else {
        format!("{:.1} KiB", n as f64 / 1024.0)
    }
}

fn run_one(
    p: &Probe,
    cmd: &str,
    stdin: String,
    cwd: &str,
    registry: &str,
    timeout_ms: u64,
) -> Result<(Spawned, Delivery), String> {
    let scratch = (p.scratch)(registry)?;
    let spawned = (p.spawn)(&Spawn {
        cmd: cmd.to_owned(),
        stdin,
        env: vec![("ACLP_CONFIG_DIR".to_owned(), scratch.dir.clone())],
        cwd: cwd.to_owned(),
        timeout_ms,
    });
    let delivered = delivery((scratch.health)());
    drop(scratch.guard);
    Ok((spawned, delivered))
}

fn fault(s: &Spawned, d: &Delivery) -> Option<String> {
    if s.timed_out {
        return Some(format!("timed out after {} ms", s.ms));
    }
    if s.code != Some(0) {
        return Some(format!(
            "exit {}: {}",
            s.code
                .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
            first_line(&s.stderr)
        ));
    }
    if s.stderr.contains("aclp-hook:") {
        return Some(first_line(&s.stderr));
    }
    match d {
        Delivery::Ok => None,
        Delivery::Failed(e) => Some(e.clone()),
    }
}

fn command_hook(p: &Probe, n: &CommandHook, registry: &str, rep: &mut Report) {
    let id = n.id;
    let path = (n.cfg)(&p.home, &p.env);
    let Some(raw) = (p.read)(&path) else {
        rep.err
            .push(format!("hook probe ({id}): {path} is missing"));
        return;
    };
    let Some(start) = hook_command(&raw, id, n.start) else {
        rep.err.push(format!(
            "hook probe ({id}): {path} has no aclp hook for {}. Run: bfm install {id}",
            n.start
        ));
        return;
    };
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let sid = format!("doctor-probe-{}", tag.get(..8).unwrap_or(&tag));
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let body = (n.payload)(n.start, &sid, &cwd, None);

    let (spawned, delivered) = match run_one(p, &start, body, &cwd, registry, START_MS) {
        Ok(r) => r,
        Err(e) => {
            rep.err.push(format!("hook probe ({id}): {e}"));
            return;
        }
    };

    if let Some(f) = fault(&spawned, &delivered) {
        rep.err
            .push(format!("hook probe ({id}): {} failed: {f}", n.start));
        return;
    }

    let mut line = format!(
        "hook probe ({id}): ok - {} exit 0 in {} ms, delivered to {SERVER}",
        n.start, spawned.ms
    );

    if p.prompt {
        let Some(ask) = hook_command(&raw, id, n.ask) else {
            rep.err.push(format!(
                "hook probe ({id}): {path} has no aclp hook for {}",
                n.ask
            ));
            return;
        };
        let body = (n.payload)(n.ask, &sid, &cwd, Some(PROBE_PROMPT));
        match run_one(p, &ask, body, &cwd, registry, PROMPT_MS) {
            Err(e) => {
                rep.err.push(format!("hook probe ({id}): {e}"));
                return;
            }
            Ok((s, d)) => {
                if let Some(f) = fault(&s, &d) {
                    rep.err
                        .push(format!("hook probe ({id}): {} failed: {f}", n.ask));
                    return;
                }
                let got = match context_bytes(n.shape, &s.stdout, PROBE_PROMPT) {
                    None => "no context path for this harness".to_owned(),
                    Some(0) => "no context returned".to_owned(),
                    Some(b) => format!("context {}", kib(b)),
                };
                line.push_str(&format!("; {} in {} ms, {got}", n.ask, s.ms));
            }
        }
    }

    rep.out.push(line);
}

fn runtime_url(plugin: &str) -> Option<String> {
    let at = plugin.find("file://")?;
    let rest = &plugin[at..];
    let end = rest.find(['"', '\'', '`']).unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

fn plugin(p: &Probe, pl: &Plugin, rep: &mut Report) {
    let id = pl.id;
    let path = (pl.path)(&p.home, &p.env);
    let Some(raw) = (p.read)(&path) else {
        rep.err.push(format!(
            "hook probe ({id}): {path} is missing. Run: bfm install {id}"
        ));
        return;
    };
    let Some(url) = runtime_url(&raw) else {
        rep.err
            .push(format!("hook probe ({id}): {path} names no aclp runtime"));
        return;
    };
    let file = url.strip_prefix("file://").unwrap_or(&url);
    if !(p.exists)(file) {
        rep.err.push(format!(
            "hook probe ({id}): {path} imports {file}, which is missing"
        ));
        return;
    }
    let js = "import(process.argv[1]).then(()=>process.exit(0),e=>{console.error(String(e&&e.message||e));process.exit(1)})";
    let res = (p.spawn)(&Spawn {
        cmd: format!("node -e '{js}' '{url}'"),
        stdin: String::new(),
        env: Vec::new(),
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        timeout_ms: START_MS,
    });
    if res.code == Some(0) && !res.timed_out {
        rep.out.push(format!(
            "hook probe ({id}): static only - {path} loads {file} (node import ok); the plugin runs inside {id}, so no event was sent"
        ));
    } else {
        rep.err.push(format!(
            "hook probe ({id}): the runtime {file} does not load: {}",
            first_line(&res.stderr)
        ));
    }
}

pub fn run(p: &Probe) -> Report {
    let mut rep = Report::default();
    let hooks = match &p.aclp.hooks {
        Ok(h) => h,
        Err(e) => {
            rep.out.push(format!("warning: hook probe skipped: {e}"));
            return rep;
        }
    };
    let installed = |id: &str| hooks.iter().any(|h| h.harness == id && h.installed);
    let wanted: Vec<&CommandHook> = COMMAND_HOOKS.iter().filter(|n| installed(n.id)).collect();
    let plugins: Vec<&Plugin> = PLUGINS.iter().filter(|x| installed(x.id)).collect();

    if wanted.is_empty() && plugins.is_empty() {
        rep.out
            .push("hook probe: no aclp hooks are installed".to_owned());
        return rep;
    }

    let registered = p
        .aclp
        .servers
        .as_ref()
        .ok()
        .is_some_and(|rows| rows.iter().any(|r| is_ours(&r.name)));
    if !registered {
        rep.err.push(format!(
            "hook probe: {SERVER} is not registered with aclp, so no hook reaches it. Run: bfm install <harness>"
        ));
        return rep;
    }

    let reg_path = path_join(&[&xdg(&p.env, &p.home), "aclp", "servers.json"]);
    let registry = match (p.read)(&reg_path)
        .ok_or_else(|| format!("{reg_path} is missing"))
        .and_then(|r| registry_json(&r))
    {
        Ok(r) => r,
        Err(e) => {
            rep.err.push(format!("hook probe: {e}"));
            return rep;
        }
    };

    rep.out.push(
        "hook probe: sending synthetic session.started events (session ids doctor-probe-*) through each hook; no memory is written"
            .to_owned(),
    );
    if p.prompt {
        rep.out.push(
            "warning: hook probe --with-prompt records one synthetic user turn per harness in the ingest log and a recall log entry; the idle flush sends the turn to extraction (one model call, expected to yield no memory)"
                .to_owned(),
        );
    }

    for n in wanted {
        command_hook(p, n, &registry, &mut rep);
    }
    for pl in plugins {
        plugin(p, pl, &mut rep);
    }

    rep
}

struct TempDir(String);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn real_scratch(registry: &str) -> Result<Scratch, String> {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("memory-probe-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make a scratch dir: {e}"))?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let guard = TempDir(dir.to_string_lossy().into_owned());
    std::fs::write(dir.join("servers.json"), registry)
        .map_err(|e| format!("could not stage the registry: {e}"))?;
    let _ = std::fs::set_permissions(
        dir.join("servers.json"),
        std::fs::Permissions::from_mode(0o600),
    );
    let health = dir.join("health.json");
    Ok(Scratch {
        dir: dir.to_string_lossy().into_owned(),
        health: Box::new(move || std::fs::read_to_string(&health).ok()),
        guard: Box::new(guard),
    })
}

fn real_spawn(s: &Spawn) -> Spawned {
    let started = Instant::now();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(&s.cmd)
        .current_dir(Path::new(&s.cwd))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &s.env {
        cmd.env(k, v);
    }
    let failed = |e: String| Spawned {
        code: None,
        stdout: String::new(),
        stderr: e,
        ms: started.elapsed().as_millis() as u64,
        timed_out: false,
    };
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return failed(e.to_string()),
    };
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(s.stdin.as_bytes());
    }
    let drain = |mut r: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = String::new();
            let _ = r.read_to_string(&mut b);
            b
        })
    };
    let out = child.stdout.take().map(|r| drain(Box::new(r)));
    let err = child.stderr.take().map(|r| drain(Box::new(r)));
    let limit = Duration::from_millis(s.timeout_ms);
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    Spawned {
        code,
        stdout: out.and_then(|h| h.join().ok()).unwrap_or_default(),
        stderr: err.and_then(|h| h.join().ok()).unwrap_or_default(),
        ms: started.elapsed().as_millis() as u64,
        timed_out,
    }
}

pub fn real(home: &str, env: &Env, prompt: bool) -> Probe {
    let path = env.get("PATH").cloned().unwrap_or_default();
    let run_home = home.to_owned();
    let base = crate::harness::aclp_cli::base(env);
    let aclp = crate::harness::aclp_cli::probe(&base, &move |a: &[String]| {
        crate::harness::install::run_command(a, &run_home, &path)
    });
    Probe {
        home: home.to_owned(),
        env: env.clone(),
        read: Box::new(|p| std::fs::read_to_string(p).ok()),
        exists: Box::new(|p| Path::new(p).exists()),
        aclp,
        spawn: Box::new(real_spawn),
        scratch: Box::new(real_scratch),
        prompt,
    }
}

#[cfg(test)]
mod tests;
