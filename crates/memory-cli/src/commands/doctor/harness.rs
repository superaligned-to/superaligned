use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use memory_core::js_json::JsonValue;
use memory_service::env_compat::Env;

use crate::harness::aclp::{
    self, ACLP_HARNESSES, SERVER_ID, hook_adapter_path, hook_config_path, legacy_plugin_path,
    registry_path,
};
use crate::harness::install::strip_jsonc;
use crate::harness::legacy::{is_adapter_handler, is_legacy_handler, is_legacy_plugin};
use crate::harness::plan::{HERMES_FILES, path_join};
use crate::harness::templates::{HOOK_ADAPTER, adapter_version};

pub type Handshake = Box<dyn Fn(&Spawn) -> Result<u64, String> + Send + Sync>;

pub struct Spawn {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub init: JsonValue,
    pub resolve: JsonValue,
}

pub struct Install<'a> {
    pub home: &'a str,
    pub hermes: &'a str,
    pub env: &'a Env,
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub executable: &'a dyn Fn(&str) -> bool,
    pub handshake: &'a Handshake,
}

fn json(raw: Option<String>) -> Option<JsonValue> {
    let raw = raw?;
    JsonValue::from_json_str(&raw)
        .or_else(|_| JsonValue::from_json_str(&strip_jsonc(&raw)))
        .ok()
}

fn arr(v: Option<&JsonValue>) -> Vec<JsonValue> {
    v.and_then(JsonValue::as_array)
        .map(<[_]>::to_vec)
        .unwrap_or_default()
}

fn text(v: Option<&JsonValue>) -> Option<&str> {
    v.and_then(JsonValue::as_str)
}

fn handlers(cfg: &JsonValue, event: &str) -> Vec<JsonValue> {
    arr(cfg.get("hooks").and_then(|h| h.get(event)))
        .iter()
        .flat_map(|g| arr(g.get("hooks")))
        .collect()
}

fn events(cfg: &JsonValue) -> Vec<String> {
    match cfg.get("hooks") {
        Some(JsonValue::Object(o)) => o.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    }
}

fn has_token(raw: &str) -> bool {
    raw.match_indices("mn_").any(|(i, _)| {
        let pre = raw[..i].chars().next_back();
        !pre.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && raw[i + 3..]
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .count()
                >= 40
    })
}

fn leaks(raw: &str) -> bool {
    raw.contains("Bearer ") || raw.contains("\"token\"") || has_token(raw)
}

fn memory_entries(reg: Option<&JsonValue>) -> Vec<JsonValue> {
    arr(reg.and_then(|r| r.get("servers")))
        .into_iter()
        .filter(|e| {
            text(
                e.get("manifest")
                    .and_then(|m| m.get("server"))
                    .and_then(|s| s.get("id")),
            ) == Some(SERVER_ID)
        })
        .collect()
}

fn serves(entry: &JsonValue, h: &str) -> bool {
    arr(entry.get("harnesses"))
        .iter()
        .any(|x| x.as_str() == Some(h))
}

const OPENCLAW_FILES: [&str; 3] = ["index.mjs", "package.json", "openclaw.plugin.json"];

fn openclaw_dir(home: &str) -> String {
    path_join(&[home, ".openclaw", "extensions", "memory"])
}

fn hermes_plugin_dir(hermes: &str) -> String {
    path_join(&[hermes, "plugins", "memory"])
}

pub(super) fn managed_native_settings(harness: &str, home: &str, raw: &str) -> Option<Vec<String>> {
    let parsed = JsonValue::from_json_str(raw).ok();
    let mut settings = Vec::new();
    let mut owned = false;
    let mut pending = parsed.iter().collect::<Vec<_>>();
    while let Some(item) = pending.pop() {
        match item {
            JsonValue::Object(entries) => {
                if let Some(command) = item.get("command").and_then(JsonValue::as_str)
                    && let Some(path) =
                        crate::harness::native::managed_command_settings_file(command, harness)
                {
                    owned = true;
                    if let Some(path) = path {
                        settings.push(path);
                    }
                }
                if let Some(executable) = item.get("exec").and_then(JsonValue::as_str) {
                    let args: Option<Vec<String>> = item
                        .get("args")
                        .and_then(JsonValue::as_array)
                        .and_then(|items| {
                            items
                                .iter()
                                .map(JsonValue::as_str)
                                .collect::<Option<Vec<_>>>()
                                .map(|items| items.into_iter().map(str::to_owned).collect())
                        });
                    if let Some(args) = args
                        && let Some(path) = crate::harness::native::managed_exec_settings_file(
                            executable, &args, harness,
                        )
                    {
                        owned = true;
                        if let Some(path) = path {
                            settings.push(path);
                        }
                    }
                }
                for (_key, child) in entries {
                    pending.push(child);
                }
            }
            JsonValue::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    let dir = path_join(&[home, ".memory", "agents", "native"]);
    let factory = path_join(&[&dir, &format!("{harness}.mjs")]);
    let expected_url = url::Url::from_file_path(&factory)
        .ok()
        .and_then(|url| serde_json::to_string(url.as_str()).ok());
    if let Some(expected_url) = expected_url {
        let prefix = format!(
            "// Managed by memory.\nimport create from {expected_url};\nexport default create("
        );
        if raw.starts_with(&prefix)
            && raw.ends_with(");\n")
            && let Some(config) = raw
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(");\n"))
            && let Ok(config) = serde_json::from_str::<serde_json::Value>(config)
        {
            owned = true;
            if let Some(path) = config
                .get("settingsFile")
                .and_then(serde_json::Value::as_str)
            {
                settings.push(path.to_owned());
            }
        }
    }
    if owned {
        settings.sort();
        settings.dedup();
        Some(settings)
    } else {
        None
    }
}

pub fn installed(i: &Install) -> Vec<&'static str> {
    let reg = json((i.read)(&registry_path(i.home)));
    let entries = memory_entries(reg.as_ref());
    let mut out = Vec::new();
    for h in ["claude-code", "codex"] {
        let cfg = json((i.read)(&hook_config_path(h, i.home)));
        let hooked = cfg.as_ref().is_some_and(|c| {
            events(c).iter().any(|e| {
                handlers(c, e)
                    .iter()
                    .any(|x| is_adapter_handler(x) || is_legacy_handler(x))
            })
        });
        if hooked || entries.iter().any(|e| serves(e, h)) {
            out.push(h);
        }
    }
    if entries.iter().any(|e| serves(e, "opencode"))
        || (i.read)(&aclp::opencode_plugin_path(i.home)).is_some()
        || (i.read)(&legacy_plugin_path("opencode", i.home)).is_some()
    {
        out.push("opencode");
    }
    if (i.read)(&path_join(&[i.hermes, "memory.json"])).is_some()
        || (i.read)(&path_join(&[&hermes_plugin_dir(i.hermes), "__init__.py"])).is_some()
    {
        out.push("hermes");
    }
    if (i.read)(&path_join(&[&openclaw_dir(i.home), "openclaw.plugin.json"])).is_some() {
        out.push("openclaw");
    }
    for harness in crate::harness::native::IDS {
        if let Ok(path) = crate::harness::native::config_path(harness, i.home, i.env)
            && let Some(raw) = (i.read)(&path)
            && managed_native_settings(harness, i.home, &raw).is_some()
        {
            out.push(harness);
        }
    }
    out
}

fn check_bundles(i: &Install, hs: &[&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    for h in hs {
        let (dir, files): (String, Vec<&str>) = match *h {
            "hermes" => (
                hermes_plugin_dir(i.hermes),
                HERMES_FILES.iter().map(|(n, _)| *n).collect(),
            ),
            "openclaw" => (openclaw_dir(i.home), OPENCLAW_FILES.to_vec()),
            _ => continue,
        };
        let missing: Vec<&str> = files
            .into_iter()
            .filter(|f| (i.read)(&path_join(&[&dir, f])).is_none())
            .collect();
        if missing.is_empty() {
            out.push(format!("{h} plugin: {dir}"));
        } else {
            err.push(format!(
                "{h} plugin: {dir} is missing {}. Run: memory install {h}",
                missing.join(", ")
            ));
        }
    }
    if hs.contains(&"hermes") {
        let p = path_join(&[i.hermes, "memory.json"]);
        let cfg = json((i.read)(&p));
        match text(cfg.as_ref().and_then(|c| c.get("command"))) {
            Some(c) if c.starts_with('/') && (i.executable)(c) => {
                out.push(format!("hermes config: {p} runs {c}"));
            }
            _ => err.push(format!(
                "hermes config: {p} does not name an executable memory. Run: memory install hermes"
            )),
        }
    }
}

fn check_hooks(i: &Install, h: &str, out: &mut Vec<String>, err: &mut Vec<String>) {
    let path = hook_config_path(h, i.home);
    let Some(cfg) = json((i.read)(&path)) else {
        err.push(format!(
            "harness hooks ({h}): {path} is missing or does not parse. Run: memory install {h}"
        ));
        return;
    };
    let want = aclp::hooks(h, i.home);
    let mut found = Vec::new();
    let mut missing = Vec::new();
    if let JsonValue::Object(evs) = &want {
        for (event, groups) in evs {
            let have = arr(cfg.get("hooks").and_then(|x| x.get(event)));
            for g in arr(Some(groups)) {
                let label = format!("{event} {}", text(g.get("matcher")).unwrap_or_default());
                if have.contains(&g) {
                    found.push(label);
                } else {
                    missing.push(label);
                }
            }
        }
    }
    if !found.is_empty() {
        out.push(format!(
            "harness hooks ({h}): {} registered in {path}",
            found.join(", ")
        ));
    }
    if !missing.is_empty() {
        err.push(format!(
            "harness hooks ({h}): {path} does not register the adapter for {}. Run: memory install {h}",
            missing.join(", ")
        ));
    }
    let legacy: Vec<String> = events(&cfg)
        .into_iter()
        .filter(|e| handlers(&cfg, e).iter().any(is_legacy_handler))
        .collect();
    if !legacy.is_empty() {
        err.push(format!(
            "harness hooks ({h}): {path} still runs the removed memory hook on {}. Run: memory install {h}",
            legacy.join(", ")
        ));
    }
    let ours: Vec<JsonValue> = events(&cfg)
        .iter()
        .flat_map(|e| handlers(&cfg, e))
        .filter(is_adapter_handler)
        .collect();
    if ours.iter().any(|x| leaks(&x.to_json_string())) {
        err.push(format!(
            "harness hooks ({h}): {path} carries a credential in a memory handler. Run: memory install {h}"
        ));
    }
}

fn check_adapter(i: &Install, h: &str, out: &mut Vec<String>, err: &mut Vec<String>) {
    let path = hook_adapter_path(i.home);
    let want = adapter_version(HOOK_ADAPTER).unwrap_or_default();
    let label = |v: &str| v[3..].split(';').next().unwrap_or_default().to_owned();
    match (i.read)(&path) {
        None => err.push(format!(
            "aclp adapter: {path} does not exist. Run: memory install {h}"
        )),
        Some(raw) => match adapter_version(&raw) {
            Some(v) if v == want => out.push(format!("aclp adapter: {path} ({})", label(v))),
            got => err.push(format!(
                "aclp adapter: {path} is {}, this memory ships {}. Run: memory install {h}",
                got.map_or_else(|| "not a vendored adapter".to_owned(), label),
                label(want)
            )),
        },
    }
}

fn spawn_of(entry: &JsonValue, home: &str) -> Option<Spawn> {
    let transport = entry.get("manifest")?.get("transport")?;
    let mut argv = vec![text(transport.get("command"))?.to_owned()];
    argv.extend(
        arr(transport.get("args"))
            .iter()
            .filter_map(|a| a.as_str().map(str::to_owned)),
    );
    let mut env = vec![
        ("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()),
        ("HOME".to_owned(), home.to_owned()),
    ];
    if let Some(JsonValue::Object(e)) = entry.get("env") {
        env.extend(
            e.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))),
        );
    }
    let grants = entry.get("grants")?.clone();
    let scope = arr(grants.get("scopes")).into_iter().next()?;
    let conn = format!("doctor-{}", std::process::id());
    let init = JsonValue::from_json_str(&format!(
        r#"{{"jsonrpc":"2.0","id":"init","method":"initialize","params":{{"versions":["0.1"],"installation_id":{},"connection_id":{},"host":{{"name":"memory-doctor","version":"{}"}},"capabilities":{{"boundaries":["model.before_request"],"profiles":["events-v1"],"residency":"append_only"}},"grants":{},"limits":{{"max_frame_bytes":4194304,"max_inflight_resolves":8}}}}}}"#,
        entry.get("installation_id").cloned().unwrap_or(JsonValue::String("doctor".to_owned())).to_json_string(),
        JsonValue::String(conn.clone()).to_json_string(),
        crate::harness::plan::VERSION,
        grants.to_json_string(),
    ))
    .ok()?;
    let resolve = JsonValue::from_json_str(&format!(
        r#"{{"jsonrpc":"2.0","id":"probe","method":"context/resolve","params":{{"connection_id":{},"session_id":"doctor","model_request_id":"doctor-1","boundary":"model.before_request","generation":0,"scope":{},"cause_event_ids":[],"input":{{"current_task":"memory doctor probe"}},"truncations":[],"budget":{{"max_tokens":1000,"max_items":1,"max_bytes":8192,"tokenizer":{{"id":"aclp-hooks-estimate","revision":"1"}}}},"timeout_ms":4000}}}}"#,
        JsonValue::String(conn).to_json_string(),
        scope.to_json_string(),
    ))
    .ok()?;
    Some(Spawn {
        argv,
        env,
        init,
        resolve,
    })
}

fn check_registry(i: &Install, hs: &[&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    let path = registry_path(i.home);
    let reg = json((i.read)(&path));
    let hooked: Vec<&str> = hs
        .iter()
        .copied()
        .filter(|h| ACLP_HARNESSES.contains(h))
        .collect();
    if hooked.is_empty() {
        return;
    }
    let Some(reg) = reg else {
        err.push(format!(
            "aclp registry: {path} is missing or does not parse. Run: memory install {}",
            hooked[0]
        ));
        return;
    };
    let entries = memory_entries(Some(&reg));
    if entries.iter().any(|e| leaks(&e.to_json_string())) {
        err.push(format!(
            "aclp registry: {path} carries a credential. Run: memory install {}",
            hooked[0]
        ));
    }
    for h in &hooked {
        let n = entries.iter().filter(|e| serves(e, h)).count();
        if n != 1 {
            err.push(format!(
                "aclp registry: {h} is served by {n} memory entries in {path}, expected 1. Run: memory install {h}"
            ));
        }
    }
    for e in &entries {
        let id = text(e.get("id")).unwrap_or_default();
        let fix = text(arr(e.get("harnesses")).first())
            .unwrap_or("claude-code")
            .to_owned();
        let m = e.get("manifest");
        let cmd = text(
            m.and_then(|m| m.get("transport"))
                .and_then(|t| t.get("command")),
        )
        .unwrap_or_default();
        if text(m.and_then(|m| m.get("manifest_version"))) != Some("0.1") {
            err.push(format!(
                "aclp registry: entry {id} is not an ACLP 0.1 manifest. Run: memory install {fix}"
            ));
            continue;
        }
        if !cmd.starts_with('/') || !(i.executable)(cmd) {
            err.push(format!(
                "aclp registry: entry {id} runs {cmd}, which is not an executable file. Run: memory install {fix}"
            ));
            continue;
        }
        let Some(spawn) = spawn_of(e, i.home) else {
            err.push(format!(
                "aclp registry: entry {id} has no grants with a scope. Run: memory install {fix}"
            ));
            continue;
        };
        match (i.handshake)(&spawn) {
            Ok(ms) => out.push(format!(
                "aclp handshake ({id}): {} initialized, resolved and exited in {ms} ms",
                spawn.argv.join(" ")
            )),
            Err(m) => err.push(format!(
                "aclp handshake ({id}): {} failed: {m}. Run: memory install {fix}",
                spawn.argv.join(" ")
            )),
        }
    }
}

fn check_plugins(i: &Install, hs: &[&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    for h in ["opencode"] {
        let p = legacy_plugin_path(h, i.home);
        let Some(raw) = (i.read)(&p) else {
            continue;
        };
        if is_legacy_plugin(&raw) {
            err.push(format!(
                "legacy plugin: {p} still talks to memory over HTTP. Run: memory install {h}"
            ));
        } else {
            out.push(format!(
                "warning: {p} was not written by memory; remove it if it still talks to memory"
            ));
        }
    }
    if hs.contains(&"opencode") {
        let p = aclp::opencode_plugin_path(i.home);
        match (i.read)(&p) {
            Some(raw) if leaks(&raw) => err.push(format!(
                "opencode plugin: {p} carries a credential. Run: memory install opencode"
            )),
            Some(_) => out.push(format!("opencode plugin: {p}")),
            None => err.push(format!(
                "opencode plugin: {p} does not exist. Run: memory install opencode"
            )),
        }
    }
}

fn check_native_bundle(
    i: &Install,
    harness: &str,
    loader: &str,
    raw: &str,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) {
    let source = match harness {
        "omp" => include_str!("../../../assets/native/omp.mjs"),
        "amp" => include_str!("../../../assets/native/amp.mjs"),
        "cline-cli" => include_str!("../../../assets/native/cline-cli.mjs"),
        _ => return,
    };
    let dir = path_join(&[i.home, ".memory", "agents", "native"]);
    let factory = path_join(&[&dir, &format!("{harness}.mjs")]);
    let imported = raw
        .lines()
        .find_map(|line| line.strip_prefix("import create from ")?.strip_suffix(';'))
        .and_then(|value| serde_json::from_str::<String>(value).ok())
        .and_then(|value| url::Url::parse(&value).ok())
        .and_then(|url| url.to_file_path().ok());
    if imported.as_deref() != Some(std::path::Path::new(&factory)) {
        err.push(format!("native plugin ({harness}): {loader} does not import the managed factory {factory}. Run: memory install {harness}"));
    }
    for (path, expected) in [
        (factory, source),
        (
            path_join(&[&dir, "process.mjs"]),
            include_str!("../../../assets/native/process.mjs"),
        ),
    ] {
        match (i.read)(&path) {
            Some(actual) if actual == expected => out.push(format!("native plugin ({harness}): {path} matches the shipped module")),
            Some(_) => err.push(format!("native plugin ({harness}): {path} does not match the shipped module. Run: memory install {harness}")),
            None => err.push(format!("native plugin ({harness}): {path} is missing. Run: memory install {harness}")),
        }
    }
}

pub fn check_install(i: &Install, out: &mut Vec<String>, err: &mut Vec<String>) -> Option<bool> {
    let hs = installed(i);
    if hs.is_empty() {
        let mut paths: Vec<String> = ["claude-code", "codex"]
            .iter()
            .map(|h| hook_config_path(h, i.home))
            .collect();
        paths.push(registry_path(i.home));
        paths.extend(crate::harness::native::IDS.iter().filter_map(|harness| {
            crate::harness::native::config_path(harness, i.home, i.env).ok()
        }));
        err.push(format!(
            "harness hooks: not installed - no harness config at {}. Run: memory install claude-code",
            paths.join(" or ")
        ));
        return None;
    }
    let before = err.len();
    for h in &hs {
        if matches!(*h, "claude-code" | "codex") {
            check_hooks(i, h, out, err);
        }
        if crate::harness::native::IDS.contains(h) {
            let Ok(path) = crate::harness::native::config_path(h, i.home, i.env) else {
                continue;
            };
            if let Some(raw) = (i.read)(&path) {
                let files = managed_native_settings(h, i.home, &raw).unwrap_or_default();
                let files = if files.is_empty() {
                    vec![crate::harness::settings::settings_path(i.env, i.home)]
                } else {
                    files
                };
                check_native_bundle(i, h, &path, &raw, out, err);
                out.push(format!(
                    "native hooks ({h}): {path}; settings: {}",
                    files.join(", ")
                ));
                if leaks(&raw) {
                    err.push(format!(
                        "native hooks ({h}): {path} carries a credential. Run: memory install {h}"
                    ));
                }
            }
        }
    }
    if let Some(h) = hs.iter().find(|h| matches!(**h, "claude-code" | "codex")) {
        check_adapter(i, h, out, err);
    }
    check_registry(i, &hs, out, err);
    check_plugins(i, &hs, out, err);
    check_bundles(i, &hs, out, err);
    Some(err.len() > before)
}

fn read_line(rx: &mpsc::Receiver<String>, deadline: Instant) -> Result<JsonValue, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    let line = rx
        .recv_timeout(left)
        .map_err(|_| "no answer within 5 s".to_owned())?;
    let v = JsonValue::from_json_str(&line).map_err(|e| format!("not JSON: {e}"))?;
    if let Some(e) = v.get("error") {
        return Err(format!("error {}", e.to_json_string()));
    }
    Ok(v)
}

pub fn live_handshake(s: &Spawn) -> Result<u64, String> {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    let Some((cmd, args)) = s.argv.split_first() else {
        return Err("empty command".to_owned());
    };
    let mut child = Command::new(cmd)
        .args(args)
        .env_clear()
        .envs(s.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    if let Some(o) = child.stdout.take() {
        std::thread::spawn(move || {
            for l in BufReader::new(o).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
    }
    let stderr = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = e.read_to_string(&mut buf);
            buf
        })
    });
    let mut talk = || -> Result<(), String> {
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        writeln!(stdin, "{}", s.init.to_json_string()).map_err(|e| e.to_string())?;
        read_line(&rx, deadline)?;
        writeln!(stdin, "{}", s.resolve.to_json_string()).map_err(|e| e.to_string())?;
        read_line(&rx, deadline)?;
        drop(stdin);
        loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(st) if st.success() => return Ok(()),
                Some(st) => return Err(format!("exited with {st}")),
                None if Instant::now() >= deadline => {
                    return Err("did not exit within 5 s".to_owned());
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    };
    let res = talk();
    if res.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let tail = stderr
        .and_then(|h| h.join().ok())
        .map(|t| t.trim().to_owned())
        .unwrap_or_default();
    res.map(|()| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
        .map_err(|m| {
            if tail.is_empty() {
                m
            } else {
                format!("{m}; stderr: {tail}")
            }
        })
}

pub fn is_executable(p: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
