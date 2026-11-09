use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use memory_core::js_json::JsonValue;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::agent::{Event, Session, SessionSpec, ToolReply};
use crate::config::expand_tilde;
use crate::llm::cli::workspace;
use crate::llm::codex::{DISABLED_TOOLS, Spawner, summarize_stderr};
use crate::llm::{CompletionUsage, LlmError, TransportFuture};

pub const SUPPORTED: [&str; 1] = ["0.165"];

const EXTRA_DISABLED: [&str; 13] = [
    "apply_patch_freeform",
    "multi_agent_v2",
    "multi_agent_mode",
    "view_image",
    "js_repl",
    "code_mode",
    "standalone_web_search",
    "web_search_request",
    "web_search_cached",
    "search_tool",
    "tool_search",
    "skill_search",
    "runtime_agent_instances",
];

const PROBE_TIMEOUT_MS: u64 = 60_000;
const NOT_HANDLED: i32 = -32601;

#[must_use]
pub fn app_server_args() -> Vec<String> {
    let mut args = vec!["app-server".to_owned()];

    for f in DISABLED_TOOLS.iter().chain(EXTRA_DISABLED.iter()) {
        args.push("--disable".to_owned());
        args.push((*f).to_owned());
    }

    args.push("-c".to_owned());
    args.push("web_search=\"disabled\"".to_owned());

    args
}

pub trait Wire: Send {
    fn send<'a>(&'a mut self, line: String) -> TransportFuture<'a, Result<(), LlmError>>;

    fn recv<'a>(&'a mut self) -> TransportFuture<'a, Result<String, LlmError>>;

    fn close<'a>(&'a mut self) -> TransportFuture<'a, ()>;
}

#[derive(Clone, Debug)]
pub struct CodexCfg {
    pub exe: String,
    pub home: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
struct Opts {
    cwd: String,
    model: Option<String>,
    effort: Option<String>,
}

pub struct ChildWire {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: BufReader<ChildStdout>,
    tail: Arc<Mutex<String>>,
    root: PathBuf,
    work: PathBuf,
}

impl ChildWire {
    pub async fn spawn(cfg: &CodexCfg) -> Result<Self, LlmError> {
        let root = workspace("codex-app").await?;

        match Self::start(cfg, &root).await {
            Ok(wire) => Ok(wire),
            Err(err) => {
                let _ = tokio::fs::remove_dir_all(&root).await;
                Err(err)
            }
        }
    }

    async fn start(cfg: &CodexCfg, root: &Path) -> Result<Self, LlmError> {
        let home = root.join("home");
        let work = root.join("work");

        for dir in [&home, &work] {
            tokio::fs::create_dir_all(dir).await.map_err(|e| {
                LlmError::message(format!("could not create {}: {e}", dir.display()))
            })?;
        }

        link_login(&expand_tilde(&cfg.home), &home).await?;

        let mut env = cfg.env.clone();
        env.insert("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned());

        for (key, dir) in [
            ("HOME", ""),
            ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_DATA_HOME", "xdg-data"),
            ("XDG_CACHE_HOME", "xdg-cache"),
            ("XDG_STATE_HOME", "xdg-state"),
        ] {
            let path = if dir.is_empty() {
                work.clone()
            } else {
                root.join(dir)
            };

            env.insert(key.to_owned(), path.to_string_lossy().into_owned());
        }

        let mut child = Command::new(&cfg.exe)
            .env_clear()
            .envs(&env)
            .args(app_server_args())
            .current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| LlmError::message(format!("could not start {}: {e}", cfg.exe)))?;

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LlmError::message("codex app-server has no stdout"))?;
        let tail = Arc::new(Mutex::new(String::new()));

        if let Some(stderr) = child.stderr.take() {
            let keep = Arc::clone(&tail);

            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();

                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }

                    if let Ok(mut last) = keep.lock() {
                        *last = line;
                    }
                }
            });
        }

        Ok(Self {
            child,
            stdin,
            lines: BufReader::new(stdout),
            tail,
            root: root.to_path_buf(),
            work,
        })
    }

    #[must_use]
    pub fn work(&self) -> &Path {
        &self.work
    }

    fn last_line(&self) -> String {
        self.tail.lock().map(|t| t.clone()).unwrap_or_default()
    }
}

impl Drop for ChildWire {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Wire for ChildWire {
    fn send<'a>(&'a mut self, line: String) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            let Some(stdin) = self.stdin.as_mut() else {
                return Err(LlmError::message("codex app-server stdin is closed"));
            };

            let mut buf = line.into_bytes();
            buf.push(b'\n');

            stdin.write_all(&buf).await.map_err(|e| {
                LlmError::message(format!("could not write to codex app-server: {e}"))
            })?;

            stdin
                .flush()
                .await
                .map_err(|e| LlmError::message(format!("could not write to codex app-server: {e}")))
        })
    }

    fn recv<'a>(&'a mut self) -> TransportFuture<'a, Result<String, LlmError>> {
        Box::pin(async move {
            match read_line(&mut self.lines).await {
                Ok(Some(line)) => Ok(line),
                Ok(None) => {
                    let last = self.last_line();

                    Err(LlmError::message(if last.is_empty() {
                        "codex app-server exited before the turn completed".to_owned()
                    } else {
                        format!("codex app-server exited: {last}")
                    }))
                }
                Err(e) => Err(LlmError::message(format!(
                    "could not read from codex app-server: {e}"
                ))),
            }
        })
    }

    fn close<'a>(&'a mut self) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            self.stdin = None;
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        })
    }
}

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

async fn read_line<R: AsyncBufReadExt + Unpin>(r: &mut R) -> std::io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    let n = (&mut *r)
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_until(b'\n', &mut buf)
        .await?;

    if n == 0 {
        return Ok(None);
    }

    if buf.last() == Some(&b'\n') {
        buf.pop();

        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if buf.len() > MAX_LINE_BYTES {
        return Err(std::io::Error::other(format!(
            "a line over {MAX_LINE_BYTES} bytes"
        )));
    }

    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

async fn link_login(src_home: &str, dst_home: &Path) -> Result<(), LlmError> {
    let src = Path::new(src_home).join("auth.json");

    if tokio::fs::metadata(&src).await.is_err() {
        return Err(LlmError::message(format!(
            "codex is not logged in: {} was not found",
            src.display()
        )));
    }

    let dst = dst_home.join("auth.json");

    #[cfg(unix)]
    let linked = tokio::fs::symlink(&src, &dst).await;
    #[cfg(not(unix))]
    let linked = tokio::fs::copy(&src, &dst).await.map(|_| ());

    linked.map_err(|e| LlmError::message(format!("could not link the codex login: {e}")))
}

pub async fn connect(
    spec: SessionSpec,
    cfg: &CodexCfg,
) -> Result<CodexSession<ChildWire>, LlmError> {
    let wire = ChildWire::spawn(cfg).await?;
    let cwd = wire.work().to_string_lossy().into_owned();

    Ok(CodexSession::new(
        wire,
        spec,
        Opts {
            cwd,
            model: cfg.model.clone(),
            effort: cfg.effort.clone(),
        },
    ))
}

enum Msg {
    Response {
        id: JsonValue,
        res: Result<JsonValue, String>,
    },
    Request {
        id: JsonValue,
        method: String,
        params: JsonValue,
    },
    Note {
        method: String,
        params: JsonValue,
    },
}

pub struct CodexSession<W: Wire> {
    wire: W,
    spec: SessionSpec,
    opts: Opts,
    seq: u32,
    thread: Option<String>,
    turn: Option<String>,
    queue: VecDeque<Result<Event, LlmError>>,
    calls: HashMap<String, JsonValue>,
    seen: (f64, f64),
    failure: Option<String>,
    stopped: bool,
}

impl<W: Wire> CodexSession<W> {
    fn new(wire: W, spec: SessionSpec, opts: Opts) -> Self {
        Self {
            wire,
            spec,
            opts,
            seq: 0,
            thread: None,
            turn: None,
            queue: VecDeque::new(),
            calls: HashMap::new(),
            seen: (0.0, 0.0),
            failure: None,
            stopped: false,
        }
    }

    async fn read(&mut self) -> Result<Msg, LlmError> {
        loop {
            let line = self.wire.recv().await?;

            if let Some(msg) = parse(&line) {
                return Ok(msg);
            }
        }
    }

    async fn request(&mut self, method: &str, params: JsonValue) -> Result<JsonValue, LlmError> {
        self.seq += 1;

        let id = JsonValue::Number(f64::from(self.seq));
        let msg = obj(vec![
            ("id", id.clone()),
            ("method", s(method)),
            ("params", params),
        ]);

        self.wire.send(msg.to_json_string()).await?;

        loop {
            match self.read().await? {
                Msg::Response { id: rid, res } if rid == id => {
                    return res.map_err(|e| LlmError::message(format!("codex {method}: {e}")));
                }
                other => self.absorb(other).await?,
            }
        }
    }

    async fn open(&mut self) -> Result<(), LlmError> {
        self.request(
            "initialize",
            obj(vec![
                (
                    "clientInfo",
                    obj(vec![
                        ("name", s("memory")),
                        ("version", s(env!("CARGO_PKG_VERSION"))),
                    ]),
                ),
                (
                    "capabilities",
                    obj(vec![("experimentalApi", JsonValue::Bool(true))]),
                ),
            ]),
        )
        .await?;

        self.wire
            .send(obj(vec![("method", s("initialized"))]).to_json_string())
            .await?;

        let tools = self
            .spec
            .tools
            .iter()
            .map(|t| {
                obj(vec![
                    ("type", s("function")),
                    ("name", s(&t.name)),
                    ("description", s(&t.desc)),
                    ("inputSchema", t.schema.clone()),
                ])
            })
            .collect();

        let mut params = vec![
            ("dynamicTools", JsonValue::Array(tools)),
            ("developerInstructions", s(&self.spec.system)),
            ("sandbox", s("read-only")),
            ("approvalPolicy", s("never")),
            ("ephemeral", JsonValue::Bool(true)),
            ("environments", JsonValue::Array(Vec::new())),
            ("cwd", s(&self.opts.cwd)),
        ];

        if let Some(model) = &self.opts.model {
            params.push(("model", s(model)));
        }

        if let Some(effort) = &self.opts.effort {
            params.push(("config", obj(vec![("model_reasoning_effort", s(effort))])));
        }

        let res = self.request("thread/start", obj(params)).await?;

        self.thread = text_at(&res, &["thread", "id"]).map(str::to_owned);

        if self.thread.is_none() {
            return Err(LlmError::message(
                "codex thread/start returned no thread id",
            ));
        }

        Ok(())
    }

    async fn absorb(&mut self, msg: Msg) -> Result<(), LlmError> {
        match msg {
            Msg::Response { .. } => {}
            Msg::Request { id, method, params } => {
                if method == "item/tool/call"
                    && let Some((call, name, args)) = tool_call(&params)
                {
                    self.calls.insert(call.clone(), id);
                    self.queue.push_back(Ok(Event::ToolCall {
                        id: call,
                        name,
                        args,
                    }));
                } else {
                    self.reject(id, &method).await?;
                }
            }
            Msg::Note { method, params } => self.note(&method, &params),
        }

        Ok(())
    }

    async fn reject(&mut self, id: JsonValue, method: &str) -> Result<(), LlmError> {
        let msg = obj(vec![
            ("id", id),
            (
                "error",
                obj(vec![
                    ("code", JsonValue::Number(f64::from(NOT_HANDLED))),
                    ("message", s(&format!("memory does not handle {method}"))),
                ]),
            ),
        ]);

        self.wire.send(msg.to_json_string()).await
    }

    fn note(&mut self, method: &str, params: &JsonValue) {
        match method {
            "item/agentMessage/delta" => {
                if let Some(delta) = text_at(params, &["delta"]) {
                    self.queue.push_back(Ok(Event::Text(delta.to_owned())));
                }
            }
            "thread/tokenUsage/updated" => self.usage(params),
            "error" => {
                let retry = matches!(params.get("willRetry"), Some(JsonValue::Bool(true)));

                if !retry {
                    self.failure = text_at(params, &["error", "message"]).map(str::to_owned);
                }
            }
            "turn/completed" => self.finish(params),
            _ => {}
        }
    }

    fn usage(&mut self, params: &JsonValue) {
        let total = |key: &str| num_at(params, &["tokenUsage", "total", key]).unwrap_or(0.0);
        let (inp, out) = (total("inputTokens"), total("outputTokens"));
        let (din, dout) = ((inp - self.seen.0).max(0.0), (out - self.seen.1).max(0.0));

        self.seen = (inp.max(self.seen.0), out.max(self.seen.1));

        if din > 0.0 || dout > 0.0 {
            self.queue.push_back(Ok(Event::Usage(CompletionUsage {
                input_tokens: Some(din),
                output_tokens: Some(dout),
            })));
        }
    }

    fn finish(&mut self, params: &JsonValue) {
        if let (Some(mine), Some(theirs)) = (&self.turn, text_at(params, &["turn", "id"]))
            && mine != theirs
        {
            return;
        }

        match text_at(params, &["turn", "status"]) {
            Some("completed") => self.queue.push_back(Ok(Event::Done)),
            Some("failed") => {
                let msg = text_at(params, &["turn", "error", "message"])
                    .map(str::to_owned)
                    .or_else(|| self.failure.clone())
                    .unwrap_or_else(|| "codex turn failed".to_owned());

                self.queue.push_back(Err(LlmError::message(msg)));
            }
            Some("interrupted") => {
                if self.stopped {
                    self.queue.push_back(Ok(Event::Done));
                } else {
                    self.queue
                        .push_back(Err(LlmError::message("codex turn was interrupted")));
                }
            }
            _ => {}
        }
    }
}

impl<W: Wire> Session for CodexSession<W> {
    fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            if self.thread.is_none() {
                self.open().await?;
            }

            let Some(thread) = self.thread.clone() else {
                return Err(LlmError::message("codex thread is not open"));
            };

            let input = obj(vec![
                ("type", s("text")),
                ("text", s(&prompt)),
                ("text_elements", JsonValue::Array(Vec::new())),
            ]);

            let res = self
                .request(
                    "turn/start",
                    obj(vec![
                        ("threadId", s(&thread)),
                        ("input", JsonValue::Array(vec![input])),
                    ]),
                )
                .await?;

            self.turn = text_at(&res, &["turn", "id"]).map(str::to_owned);

            Ok(())
        })
    }

    fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
        Box::pin(async move {
            loop {
                if let Some(item) = self.queue.pop_front() {
                    return item;
                }

                if self.stopped {
                    return Err(LlmError::message("codex session is closed"));
                }

                let msg = self.read().await?;

                self.absorb(msg).await?;
            }
        })
    }

    fn reply<'a>(
        &'a mut self,
        id: &'a str,
        res: ToolReply,
    ) -> TransportFuture<'a, Result<(), LlmError>> {
        Box::pin(async move {
            let Some(rid) = self.calls.remove(id) else {
                return Err(LlmError::message(format!("unknown codex tool call {id}")));
            };

            let item = obj(vec![("type", s("inputText")), ("text", s(&res.text))]);
            let msg = obj(vec![
                ("id", rid),
                (
                    "result",
                    obj(vec![
                        ("contentItems", JsonValue::Array(vec![item])),
                        ("success", JsonValue::Bool(res.ok)),
                    ]),
                ),
            ]);

            self.wire.send(msg.to_json_string()).await
        })
    }

    fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            if self.stopped {
                return;
            }

            self.stopped = true;

            if let (Some(thread), Some(turn)) = (self.thread.clone(), self.turn.clone()) {
                self.seq += 1;

                let msg = obj(vec![
                    ("id", JsonValue::Number(f64::from(self.seq))),
                    ("method", s("turn/interrupt")),
                    (
                        "params",
                        obj(vec![("threadId", s(&thread)), ("turnId", s(&turn))]),
                    ),
                ]);

                let _ = self.wire.send(msg.to_json_string()).await;
            }

            self.wire.close().await;
        })
    }
}

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn at<'a>(v: &'a JsonValue, path: &[&str]) -> Option<&'a JsonValue> {
    path.iter().try_fold(v, |cur, key| cur.get(key))
}

fn text_at<'a>(v: &'a JsonValue, path: &[&str]) -> Option<&'a str> {
    at(v, path).and_then(JsonValue::as_str)
}

fn num_at(v: &JsonValue, path: &[&str]) -> Option<f64> {
    at(v, path).and_then(JsonValue::as_f64)
}

fn tool_call(params: &JsonValue) -> Option<(String, String, JsonValue)> {
    let call = text_at(params, &["callId"])?.to_owned();
    let name = text_at(params, &["tool"])?.to_owned();
    let args = params.get("arguments").cloned().unwrap_or(JsonValue::Null);

    Some((call, name, args))
}

fn parse(line: &str) -> Option<Msg> {
    let v = JsonValue::from_json_str(line.trim()).ok()?;
    let method = text_at(&v, &["method"]).map(str::to_owned);
    let id = v.get("id").cloned();

    match (method, id) {
        (Some(method), Some(id)) => Some(Msg::Request {
            id,
            method,
            params: v.get("params").cloned().unwrap_or(JsonValue::Null),
        }),
        (Some(method), None) => Some(Msg::Note {
            method,
            params: v.get("params").cloned().unwrap_or(JsonValue::Null),
        }),
        (None, Some(id)) => {
            let res = match v.get("error") {
                Some(e) => Err(text_at(e, &["message"])
                    .unwrap_or("request failed")
                    .to_owned()),
                None => Ok(v.get("result").cloned().unwrap_or(JsonValue::Null)),
            };

            Some(Msg::Response { id, res })
        }
        (None, None) => None,
    }
}

pub fn check_version(out: &str) -> Result<String, String> {
    let ver = out
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .ok_or_else(|| format!("could not read the codex version from {:?}", out.trim()))?;

    let minor = ver.split('.').take(2).collect::<Vec<&str>>().join(".");

    if SUPPORTED.contains(&minor.as_str()) {
        Ok(ver.to_owned())
    } else {
        Err(format!(
            "codex {ver} is not a supported version for tool-driven extraction (supported: {})",
            SUPPORTED.join(", ")
        ))
    }
}

pub async fn probe(spawner: &dyn Spawner, exe: &str, home: &str) -> Result<String, String> {
    let mut env = BTreeMap::new();

    env.insert("CODEX_HOME".to_owned(), home.to_owned());

    let run = |args: Vec<String>| {
        let env = env.clone();

        async move {
            spawner
                .spawn(exe, &args, "", &env, PROBE_TIMEOUT_MS, None)
                .await
                .map_err(|e| e.message)
        }
    };

    let ver = run(vec!["--version".to_owned()]).await?;

    if ver.code != Some(0) {
        return Err(format!(
            "codex --version failed: {}",
            summarize_stderr(&ver.stderr)
        ));
    }

    let ver = check_version(&ver.stdout)?;
    let dir = workspace("codex-schema").await.map_err(|e| e.message)?;
    let out = dir.to_string_lossy().into_owned();

    let gen_res = run(vec![
        "app-server".to_owned(),
        "generate-json-schema".to_owned(),
        "--experimental".to_owned(),
        "--out".to_owned(),
        out,
    ])
    .await;

    let schema = tokio::fs::read_to_string(dir.join("ClientRequest.json")).await;

    let _ = tokio::fs::remove_dir_all(&dir).await;

    let gen_res = gen_res?;

    if gen_res.code != Some(0) {
        return Err(format!(
            "codex app-server could not generate its schema: {}",
            summarize_stderr(&gen_res.stderr)
        ));
    }

    let has_tools = schema.is_ok_and(|text| text.contains("dynamicTools"));

    if !has_tools {
        return Err(format!(
            "codex {ver} app-server does not accept dynamicTools"
        ));
    }

    let mut args = app_server_args();

    args.push("--print-startup-config".to_owned());

    let flags = run(args).await?;

    if flags.code != Some(0) {
        return Err(format!(
            "codex {ver} rejected a containment flag: {}",
            summarize_stderr(&flags.stderr)
        ));
    }

    Ok(format!(
        "codex {ver} app-server accepts dynamicTools and the containment flags"
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::agent::{Failure, Limits, Outcome, Tool, ToolSet, ToolSpec, run};
    use crate::llm::codex::SpawnResult;

    type Sent = Arc<Mutex<Vec<JsonValue>>>;

    struct Fake {
        inbox: VecDeque<String>,
        sent: Sent,
        turn_script: Vec<String>,
        after_reply: VecDeque<Vec<String>>,
        thread_error: Option<String>,
        closed: Arc<Mutex<bool>>,
    }

    impl Wire for Fake {
        fn send<'a>(&'a mut self, line: String) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async move {
                let Ok(v) = JsonValue::from_json_str(&line) else {
                    return Err(LlmError::message("fake got bad json"));
                };

                if let Ok(mut sent) = self.sent.lock() {
                    sent.push(v.clone());
                }

                let id = v.get("id").cloned();
                let method = text_at(&v, &["method"]).map(str::to_owned);

                match (method.as_deref(), id) {
                    (Some("initialize"), Some(id)) => {
                        self.inbox.push_back(reply(&id, "{\"userAgent\":\"fake\"}"));
                    }
                    (Some("thread/start"), Some(id)) => match &self.thread_error {
                        Some(msg) => self.inbox.push_back(failure_reply(&id, msg)),
                        None => self
                            .inbox
                            .push_back(reply(&id, "{\"thread\":{\"id\":\"t1\"}}")),
                    },
                    (Some("turn/start"), Some(id)) => {
                        self.inbox
                            .push_back(reply(&id, "{\"turn\":{\"id\":\"u1\"}}"));
                        self.inbox.extend(self.turn_script.drain(..));
                    }
                    (None, Some(_)) => {
                        if let Some(next) = self.after_reply.pop_front() {
                            self.inbox.extend(next);
                        }
                    }
                    _ => {}
                }

                Ok(())
            })
        }

        fn recv<'a>(&'a mut self) -> TransportFuture<'a, Result<String, LlmError>> {
            Box::pin(async move {
                self.inbox
                    .pop_front()
                    .ok_or_else(|| LlmError::message("codex app-server exited: fake script ended"))
            })
        }

        fn close<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async move {
                if let Ok(mut closed) = self.closed.lock() {
                    *closed = true;
                }
            })
        }
    }

    fn reply(id: &JsonValue, result: &str) -> String {
        format!("{{\"id\":{},\"result\":{result}}}", id.to_json_string())
    }

    fn failure_reply(id: &JsonValue, msg: &str) -> String {
        format!(
            "{{\"id\":{},\"error\":{{\"code\":-32000,\"message\":\"{msg}\"}}}}",
            id.to_json_string()
        )
    }

    fn call(req: u32, call_id: &str, text: &str) -> String {
        format!(
            "{{\"id\":{req},\"method\":\"item/tool/call\",\"params\":{{\"threadId\":\"t1\",\"turnId\":\"u1\",\"callId\":\"{call_id}\",\"namespace\":null,\"tool\":\"add_note\",\"arguments\":{{\"text\":\"{text}\"}}}}}}"
        )
    }

    fn usage(inp: u32, out: u32) -> String {
        format!(
            "{{\"method\":\"thread/tokenUsage/updated\",\"params\":{{\"threadId\":\"t1\",\"turnId\":\"u1\",\"tokenUsage\":{{\"total\":{{\"inputTokens\":{inp},\"outputTokens\":{out},\"cachedInputTokens\":0,\"reasoningOutputTokens\":0,\"totalTokens\":0}},\"last\":{{\"inputTokens\":0,\"outputTokens\":0,\"cachedInputTokens\":0,\"reasoningOutputTokens\":0,\"totalTokens\":0}}}}}}}}"
        )
    }

    fn completed(status: &str) -> String {
        format!(
            "{{\"method\":\"turn/completed\",\"params\":{{\"threadId\":\"t1\",\"turn\":{{\"id\":\"u1\",\"items\":[],\"status\":\"{status}\"}}}}}}"
        )
    }

    fn fake(
        turn_script: Vec<String>,
        after_reply: Vec<Vec<String>>,
    ) -> (Fake, Sent, Arc<Mutex<bool>>) {
        let sent: Sent = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(Mutex::new(false));

        let wire = Fake {
            inbox: VecDeque::new(),
            sent: Arc::clone(&sent),
            turn_script,
            after_reply: after_reply.into(),
            thread_error: None,
            closed: Arc::clone(&closed),
        };

        (wire, sent, closed)
    }

    fn spec() -> SessionSpec {
        SessionSpec {
            system: "guidance".to_owned(),
            tools: vec![ToolSpec {
                name: "add_note".to_owned(),
                desc: "Record one note.".to_owned(),
                schema: JsonValue::from_json_str(
                    "{\"type\":\"object\",\"properties\":{\"text\":{\"type\":\"string\"}},\"required\":[\"text\"],\"additionalProperties\":false}",
                )
                .unwrap_or(JsonValue::Null),
            }],
        }
    }

    fn opts() -> Opts {
        Opts {
            cwd: "/work".to_owned(),
            model: Some("m1".to_owned()),
            effort: Some("low".to_owned()),
        }
    }

    fn tools() -> ToolSet<Vec<String>> {
        ToolSet::new(vec![Tool::new(
            spec().tools.remove(0),
            false,
            |d: &mut Vec<String>, args: &JsonValue| match text_at(args, &["text"]) {
                Some("bad") => Err("bad note".to_owned()),
                Some(t) => {
                    d.push(t.to_owned());
                    Ok("stored".to_owned())
                }
                None => Err("no text".to_owned()),
            },
        )])
    }

    fn limits() -> Limits {
        Limits {
            max_steps: 8,
            deadline_ms: 5_000,
            max_consecutive_errors: 3,
        }
    }

    fn method_of(v: &JsonValue) -> Option<String> {
        text_at(v, &["method"]).map(str::to_owned)
    }

    fn find(sent: &Sent, method: &str) -> JsonValue {
        let all = sent.lock().map(|g| g.clone()).unwrap_or_default();

        all.into_iter()
            .find(|v| method_of(v).as_deref() == Some(method))
            .unwrap_or_else(|| panic!("no {method} was sent"))
    }

    fn responses(sent: &Sent) -> Vec<JsonValue> {
        sent.lock()
            .map(|g| g.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|v| v.get("method").is_none() && v.get("id").is_some())
            .collect()
    }

    #[tokio::test]
    async fn a_tool_call_round_trips_through_the_loop() {
        let (wire, sent, _) = fake(
            vec![call(7, "c1", "hello")],
            vec![vec![usage(100, 10), usage(150, 12), completed("completed")]],
        );
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Finished {
                draft,
                usage,
                steps,
            } => {
                assert_eq!(draft, vec!["hello".to_owned()]);
                assert_eq!(steps.len(), 1);
                assert!(steps[0].ok);
                assert_eq!(usage.input_tokens, Some(150.0));
                assert_eq!(usage.output_tokens, Some(12.0));
            }
            Outcome::Failed { reason, .. } => panic!("failed: {reason:?}"),
        }

        let init = find(&sent, "initialize");
        assert_eq!(
            at(&init, &["params", "capabilities", "experimentalApi"]),
            Some(&JsonValue::Bool(true))
        );
        assert!(
            sent.lock()
                .map(|g| g
                    .iter()
                    .any(|v| method_of(v).as_deref() == Some("initialized")))
                .unwrap_or(false)
        );

        let thread = find(&sent, "thread/start");
        let p = |k: &str| at(&thread, &["params", k]).cloned();
        assert_eq!(p("sandbox"), Some(s("read-only")));
        assert_eq!(p("approvalPolicy"), Some(s("never")));
        assert_eq!(p("ephemeral"), Some(JsonValue::Bool(true)));
        assert_eq!(p("environments"), Some(JsonValue::Array(Vec::new())));
        assert_eq!(p("cwd"), Some(s("/work")));
        assert_eq!(p("model"), Some(s("m1")));
        assert_eq!(p("developerInstructions"), Some(s("guidance")));
        assert_eq!(
            at(&thread, &["params", "config", "model_reasoning_effort"]),
            Some(&s("low"))
        );
        assert_eq!(
            at(&thread, &["params", "dynamicTools"])
                .and_then(JsonValue::as_array)
                .and_then(|a| a.first())
                .and_then(|t| text_at(t, &["name"]).map(str::to_owned)),
            Some("add_note".to_owned())
        );

        let turn = find(&sent, "turn/start");
        assert_eq!(text_at(&turn, &["params", "threadId"]), Some("t1"));
        assert_eq!(
            text_at(&turn, &["params", "input"]).or_else(|| at(&turn, &["params", "input"])
                .and_then(JsonValue::as_array)
                .and_then(|a| a.first())
                .and_then(|i| text_at(i, &["text"]))),
            Some("go")
        );

        let rs = responses(&sent);
        let answer = rs
            .iter()
            .find(|r| r.get("id") == Some(&JsonValue::Number(7.0)))
            .unwrap_or_else(|| panic!("no answer to the tool call"));
        assert_eq!(
            at(answer, &["result", "success"]),
            Some(&JsonValue::Bool(true))
        );
        assert_eq!(
            at(answer, &["result", "contentItems"])
                .and_then(JsonValue::as_array)
                .and_then(|a| a.first())
                .and_then(|i| text_at(i, &["type"]).zip(text_at(i, &["text"]))),
            Some(("inputText", "stored"))
        );
    }

    #[tokio::test]
    async fn a_tool_error_is_answered_with_success_false_and_the_model_can_retry() {
        let (wire, sent, _) = fake(
            vec![call(7, "c1", "bad")],
            vec![vec![call(8, "c2", "good")], vec![completed("completed")]],
        );
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Finished { draft, steps, .. } => {
                assert_eq!(draft, vec!["good".to_owned()]);
                assert_eq!(
                    steps.iter().map(|s| s.ok).collect::<Vec<bool>>(),
                    vec![false, true]
                );
            }
            Outcome::Failed { reason, .. } => panic!("failed: {reason:?}"),
        }

        let rs = responses(&sent);
        let first = rs
            .iter()
            .find(|r| r.get("id") == Some(&JsonValue::Number(7.0)))
            .unwrap_or_else(|| panic!("no answer to the first call"));
        assert_eq!(
            at(first, &["result", "success"]),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            at(first, &["result", "contentItems"])
                .and_then(JsonValue::as_array)
                .and_then(|a| a.first())
                .and_then(|i| text_at(i, &["text"])),
            Some("bad note")
        );
    }

    #[tokio::test]
    async fn each_call_in_a_multi_call_turn_is_answered_by_its_own_id() {
        let (wire, sent, _) = fake(
            vec![call(7, "c1", "one"), call(8, "c2", "two")],
            vec![vec![], vec![completed("completed")]],
        );
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Finished { draft, .. } => {
                assert_eq!(draft, vec!["one".to_owned(), "two".to_owned()]);
            }
            Outcome::Failed { reason, .. } => panic!("failed: {reason:?}"),
        }

        let ids: Vec<f64> = responses(&sent)
            .iter()
            .filter(|r| {
                r.get("result")
                    .is_some_and(|x| x.get("contentItems").is_some())
            })
            .filter_map(|r| r.get("id").and_then(JsonValue::as_f64))
            .collect();
        assert_eq!(ids, vec![7.0, 8.0]);
    }

    #[tokio::test]
    async fn interrupt_sends_turn_interrupt_then_closes_the_wire() {
        let (wire, sent, closed) = fake(vec![call(7, "c1", "one")], vec![]);
        let mut session = CodexSession::new(wire, spec(), opts());

        session
            .send("go".to_owned())
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        match session.next().await {
            Ok(Event::ToolCall { id, .. }) => assert_eq!(id, "c1"),
            other => panic!("expected a tool call, got {other:?}"),
        }

        session.interrupt().await;
        session.interrupt().await;

        let int = find(&sent, "turn/interrupt");
        assert_eq!(text_at(&int, &["params", "threadId"]), Some("t1"));
        assert_eq!(text_at(&int, &["params", "turnId"]), Some("u1"));
        assert!(closed.lock().map(|g| *g).unwrap_or(false));

        let count = sent
            .lock()
            .map(|g| {
                g.iter()
                    .filter(|v| method_of(v).as_deref() == Some("turn/interrupt"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(count, 1);

        assert!(session.next().await.is_err());
    }

    #[tokio::test]
    async fn the_step_limit_interrupts_the_codex_turn() {
        let (wire, sent, closed) = fake(
            vec![call(7, "c1", "one"), call(8, "c2", "two")],
            vec![vec![]],
        );
        let mut session = CodexSession::new(wire, spec(), opts());
        let cfg = Limits {
            max_steps: 1,
            deadline_ms: 5_000,
            max_consecutive_errors: 3,
        };

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &cfg,
            None,
        )
        .await;

        assert!(matches!(
            out,
            Outcome::Failed {
                reason: Failure::StepLimit,
                ..
            }
        ));
        assert!(closed.lock().map(|g| *g).unwrap_or(false));
        assert_eq!(
            find(&sent, "turn/interrupt")
                .get("method")
                .and_then(JsonValue::as_str),
            Some("turn/interrupt")
        );
    }

    #[tokio::test]
    async fn a_failed_turn_surfaces_the_codex_error_message() {
        let failed = "{\"method\":\"turn/completed\",\"params\":{\"threadId\":\"t1\",\"turn\":{\"id\":\"u1\",\"items\":[],\"status\":\"failed\",\"error\":{\"message\":\"model overloaded\"}}}}".to_owned();
        let (wire, _, _) = fake(vec![failed], vec![]);
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Failed {
                reason: Failure::Backend(msg),
                ..
            } => {
                assert_eq!(msg, "model overloaded");
            }
            other => panic!("expected a backend failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_closed_app_server_and_a_rejected_thread_are_backend_failures() {
        let (wire, _, _) = fake(vec![], vec![]);
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Failed {
                reason: Failure::Backend(msg),
                ..
            } => {
                assert!(msg.contains("exited"), "{msg}");
            }
            other => panic!("expected a backend failure, got {other:?}"),
        }

        let (mut wire, _, _) = fake(vec![], vec![]);
        wire.thread_error = Some("experimentalApi is required".to_owned());
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        match out {
            Outcome::Failed {
                reason: Failure::Backend(msg),
                ..
            } => {
                assert!(msg.contains("thread/start"), "{msg}");
                assert!(msg.contains("experimentalApi is required"), "{msg}");
            }
            other => panic!("expected a backend failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn requests_memory_does_not_handle_are_refused_and_the_turn_continues() {
        let approval =
            "{\"id\":9,\"method\":\"item/commandExecution/requestApproval\",\"params\":{}}"
                .to_owned();
        let (wire, sent, _) = fake(vec![approval, completed("completed")], vec![]);
        let mut session = CodexSession::new(wire, spec(), opts());

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "go".to_owned(),
            &limits(),
            None,
        )
        .await;

        assert!(matches!(out, Outcome::Finished { .. }));

        let rs = responses(&sent);
        let refusal = rs
            .iter()
            .find(|r| r.get("id") == Some(&JsonValue::Number(9.0)))
            .unwrap_or_else(|| panic!("no refusal was sent"));
        assert_eq!(
            at(refusal, &["error", "code"]),
            Some(&JsonValue::Number(f64::from(NOT_HANDLED)))
        );
    }

    #[test]
    fn the_version_check_pins_the_minor() {
        assert_eq!(
            check_version("codex-cli 0.165.0\n"),
            Ok("0.165.0".to_owned())
        );
        assert_eq!(check_version("codex-cli 0.165.7"), Ok("0.165.7".to_owned()));
        assert!(
            check_version("codex-cli 0.166.0")
                .is_err_and(|e| e.contains("not a supported version"))
        );
        assert!(check_version("codex-cli 1.0.0").is_err());
        assert!(check_version("not a version").is_err_and(|e| e.contains("could not read")));
    }

    #[tokio::test]
    async fn a_line_over_the_cap_is_an_error_and_normal_lines_read() {
        let mut ok = BufReader::new(&b"{\"a\":1}\r\nnext\n"[..]);

        assert_eq!(
            read_line(&mut ok).await.ok().flatten().as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(
            read_line(&mut ok).await.ok().flatten().as_deref(),
            Some("next")
        );
        assert!(read_line(&mut ok).await.is_ok_and(|l| l.is_none()));

        let big = vec![b'x'; MAX_LINE_BYTES + 10];
        let mut bad = BufReader::new(&big[..]);

        assert!(read_line(&mut bad).await.is_err());
    }

    #[test]
    fn the_app_server_args_carry_every_containment_flag_once() {
        let args = app_server_args();

        assert_eq!(args.first().map(String::as_str), Some("app-server"));

        let off: Vec<&str> = args
            .windows(2)
            .filter(|w| w[0] == "--disable")
            .map(|w| w[1].as_str())
            .collect();

        for f in DISABLED_TOOLS.iter().chain(EXTRA_DISABLED.iter()) {
            assert_eq!(off.iter().filter(|o| *o == f).count(), 1, "{f}");
        }

        assert!(
            args.windows(2)
                .any(|w| w[0] == "-c" && w[1] == "web_search=\"disabled\"")
        );
    }

    struct Scripted {
        version: String,
        schema: Option<String>,
        flags_code: i32,
        flags_err: String,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl Spawner for Scripted {
        fn spawn<'a>(
            &'a self,
            _executable: &'a str,
            args: &'a [String],
            _input: &'a str,
            _env: &'a BTreeMap<String, String>,
            _timeout_ms: u64,
            _signal: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> TransportFuture<'a, Result<SpawnResult, LlmError>> {
            Box::pin(async move {
                if let Ok(mut calls) = self.calls.lock() {
                    calls.push(args.to_vec());
                }

                let ok = |out: &str| SpawnResult {
                    code: Some(0),
                    stdout: out.to_owned(),
                    stderr: String::new(),
                };

                if args.first().map(String::as_str) == Some("--version") {
                    return Ok(ok(&self.version));
                }

                if args.get(1).map(String::as_str) == Some("generate-json-schema") {
                    let out = args.last().cloned().unwrap_or_default();

                    if let Some(text) = &self.schema {
                        let _ = std::fs::write(Path::new(&out).join("ClientRequest.json"), text);
                    }

                    return Ok(ok(""));
                }

                Ok(SpawnResult {
                    code: Some(self.flags_code),
                    stdout: String::new(),
                    stderr: self.flags_err.clone(),
                })
            })
        }
    }

    fn scripted(
        version: &str,
        schema: Option<&str>,
        flags_code: i32,
        flags_err: &str,
    ) -> (Scripted, Arc<Mutex<Vec<Vec<String>>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));

        (
            Scripted {
                version: version.to_owned(),
                schema: schema.map(str::to_owned),
                flags_code,
                flags_err: flags_err.to_owned(),
                calls: Arc::clone(&calls),
            },
            calls,
        )
    }

    #[tokio::test]
    async fn the_probe_reports_a_supported_version_with_dynamic_tools_and_accepted_flags() {
        let (sp, calls) = scripted(
            "codex-cli 0.165.0\n",
            Some("{\"dynamicTools\":true}"),
            0,
            "",
        );

        let res = probe(&sp, "codex", "/h").await;

        assert_eq!(
            res,
            Ok(
                "codex 0.165.0 app-server accepts dynamicTools and the containment flags"
                    .to_owned()
            )
        );

        let all = calls.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(all.len(), 3);
        assert!(all[2].contains(&"--print-startup-config".to_owned()));
        assert!(all[1].contains(&"--experimental".to_owned()));
    }

    #[tokio::test]
    async fn the_probe_fails_on_each_missing_capability() {
        let (sp, calls) = scripted(
            "codex-cli 0.200.0\n",
            Some("{\"dynamicTools\":true}"),
            0,
            "",
        );
        let res = probe(&sp, "codex", "/h").await;
        assert!(res.is_err_and(|e| e.contains("not a supported version")));
        assert_eq!(calls.lock().map(|g| g.len()).unwrap_or(0), 1);

        let (sp, _) = scripted("codex-cli 0.165.0\n", Some("{\"other\":true}"), 0, "");
        let res = probe(&sp, "codex", "/h").await;
        assert!(res.is_err_and(|e| e.contains("does not accept dynamicTools")));

        let (sp, _) = scripted("codex-cli 0.165.0\n", None, 0, "");
        let res = probe(&sp, "codex", "/h").await;
        assert!(res.is_err_and(|e| e.contains("does not accept dynamicTools")));

        let (sp, _) = scripted(
            "codex-cli 0.165.0\n",
            Some("{\"dynamicTools\":true}"),
            1,
            "Error: Unknown feature flag: shell_tool\n",
        );
        let res = probe(&sp, "codex", "/h").await;
        assert!(res.is_err_and(|e| {
            e.contains("rejected a containment flag: Error: Unknown feature flag: shell_tool")
        }));
    }

    #[tokio::test]
    #[ignore = "needs a logged-in codex on PATH"]
    async fn a_real_codex_calls_the_tool_and_finishes() {
        let cfg = CodexCfg {
            exe: std::env::var("CODEX_EXE").unwrap_or_else(|_| "codex".to_owned()),
            home: std::env::var("CODEX_HOME").unwrap_or_else(|_| "~/.codex".to_owned()),
            model: None,
            effort: Some("low".to_owned()),
            env: crate::llm::cli::contained_env(std::env::vars()),
        };

        let mut session = connect(spec(), &cfg)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        let lim = Limits {
            max_steps: 6,
            deadline_ms: 120_000,
            max_consecutive_errors: 3,
        };

        let out = run(
            &mut session,
            &tools(),
            Vec::new(),
            "Call add_note once with text hello, then stop.".to_owned(),
            &lim,
            None,
        )
        .await;

        match out {
            Outcome::Finished { draft, usage, .. } => {
                assert_eq!(draft, vec!["hello".to_owned()]);
                assert!(usage.input_tokens.is_some_and(|n| n > 0.0));
            }
            Outcome::Failed { reason, .. } => panic!("failed: {reason:?}"),
        }
    }
}
