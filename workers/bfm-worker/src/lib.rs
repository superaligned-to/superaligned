#![forbid(unsafe_code)]

pub mod agent;
pub mod buffer;
pub mod check;
pub mod config;
pub mod document;
pub mod hook;
pub mod install;
pub mod mcp;

use std::future::Future;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use bfm::Client;
use bfm::graphs::{ApplyBatch, BatchOp, BatchWrite, BatchWriteCondition};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::agent::{Agent, MAX_CHARS, transcript};
use crate::buffer::{Buffer, Turn};
use crate::config::{GraphRouter, InferenceProvider, WorkerConfig};
use crate::mcp::Mcp;

pub fn client(cfg: &WorkerConfig) -> Result<Client, String> {
    let mut b = Client::builder(&cfg.server_url);
    if let Some(tok) = &cfg.token {
        b = b.bearer(tok);
    }
    b.build().map_err(|e| format!("build BFM SDK client: {e}"))
}

pub struct Worker {
    pub client: Client,
    pub agent: Agent,
    pub routes: GraphRouter,
}

impl Worker {
    pub fn new(cfg: &WorkerConfig) -> Result<Self, String> {
        let mcp = Mcp::new(&cfg.server_url, cfg.token.clone())?;
        Ok(Self {
            client: client(cfg)?,
            agent: Agent::new(cfg.provider.clone(), mcp, cfg.graph_instructions.clone())?,
            routes: cfg.graph_router(),
        })
    }

    fn passthrough(&self) -> bool {
        self.agent.provider == InferenceProvider::Passthrough
    }

    pub async fn session(&self, graph: &str, key: &str, turns: &[Turn]) -> Result<(), String> {
        if self.passthrough() {
            let ops = turns.iter().map(|t| {
                let mut w = BatchWrite::new(&t.content, "fact")
                    .session_key(key)
                    .observed_at(&t.at)
                    .condition(BatchWriteCondition::IfAbsentByHash);
                if let Some(ws) = &t.workspace {
                    w = w.workspace(ws);
                }
                BatchOp::write(w)
            });
            let ids = turns
                .first()
                .zip(turns.last())
                .map(|(a, b)| format!("{}:{}", a.id, b.id));
            return self
                .store(graph, key, ops.collect(), &ids.unwrap_or_default())
                .await;
        }
        let parts = transcript(turns, MAX_CHARS);
        let n = parts.len();
        for (i, part) in parts.iter().enumerate() {
            let src = format!(
                "Session {key}, transcript part {} of {n}. Pass session_key \"{key}\" to graph_apply.",
                i + 1
            );
            self.agent.run(graph, &src, part).await?;
        }
        Ok(())
    }

    pub async fn document(&self, graph: &str, name: &str, text: &str) -> Result<usize, String> {
        let chunks = document::chunk_text(text, document::MAX_CHUNK_CHARS);
        let n = chunks.len();
        let key = format!("doc:{name}");
        if self.passthrough() {
            let ops = chunks.iter().map(|c| {
                BatchOp::write(
                    BatchWrite::new(c, "fact")
                        .session_key(&key)
                        .document_ref(name)
                        .condition(BatchWriteCondition::IfAbsentByHash),
                )
            });
            self.store(graph, &key, ops.collect(), name).await?;
            return Ok(n);
        }
        for (i, c) in chunks.iter().enumerate() {
            let src = format!(
                "Document {name}, part {} of {n}. Pass session_key \"{key}\" to graph_apply.",
                i + 1
            );
            self.agent.run(graph, &src, c).await?;
        }
        Ok(n)
    }

    async fn store(
        &self,
        graph: &str,
        key: &str,
        ops: Vec<BatchOp>,
        id: &str,
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        let batch = ApplyBatch::new(ops)
            .idempotency_key(format!("worker:{graph}:{key}:{id}"))
            .session_key(key);
        self.client
            .graphs()
            .apply(graph, &batch)
            .await
            .map(|_| ())
            .map_err(|e| format!("apply: {e}"))
    }
}

fn session_workspace(turns: &[Turn]) -> (Option<&str>, Option<&str>) {
    for turn in turns.iter().rev() {
        let path = turn
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let name = turn
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if path.is_some() || name.is_some() {
            return (path, name);
        }
    }
    (None, None)
}

pub async fn flush(w: &Worker, buf: &Buffer, idle: Duration) {
    for (s, turns) in buf.due(idle) {
        let (ws_path, ws_name) = session_workspace(&turns);
        let graph = w.routes.graph_for_session(ws_path, ws_name);
        let res = w.session(graph, &s, &turns).await;
        let Err(e) = res.and_then(|()| buf.done(&s, turns.len())) else {
            continue;
        };
        eprintln!("bfm-worker: session {s}: {e}");
        match buf.failed(&s, turns.len()) {
            Ok(true) => eprintln!(
                "bfm-worker: session {s}: gave up after {} attempts; turns kept in {}",
                buffer::MAX_TRIES,
                buffer::FAILED
            ),
            Ok(false) => {}
            Err(e) => eprintln!("bfm-worker: session {s}: {e}"),
        }
    }
}

pub async fn run(cfg: WorkerConfig, shutdown: impl Future<Output = ()>) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", cfg.aclp_port))
        .await
        .map_err(|e| format!("bind ACLP 127.0.0.1:{}: {e}", cfg.aclp_port))?;
    serve(cfg, listener, shutdown).await
}

pub async fn serve(
    cfg: WorkerConfig,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let buf = Arc::new(Buffer::open(&cfg.state_dir)?);
    let w = Worker::new(&cfg)?;
    let wake = Arc::new(Notify::new());
    let tick = (cfg.idle_flush / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
    let flusher = {
        let (buf, wake, idle) = (Arc::clone(&buf), Arc::clone(&wake), cfg.idle_flush);
        tokio::spawn(async move {
            loop {
                flush(&w, &buf, idle).await;
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(tick) => {}
                }
            }
        })
    };
    let res = hook::serve(
        listener,
        client(&cfg)?,
        cfg.graph_router(),
        buf,
        wake,
        shutdown,
    )
    .await;
    flusher.abort();
    res
}

pub async fn import(
    cfg: &WorkerConfig,
    graph: &str,
    paths: &[String],
) -> Result<Vec<String>, String> {
    let w = Worker::new(cfg)?;
    let mut out = Vec::new();
    for p in paths {
        let text = if p == "-" {
            let mut s = String::new();
            std::io::stdin()
                .read_to_string(&mut s)
                .map_err(|e| format!("stdin: {e}"))?;
            s
        } else {
            std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?
        };
        let name = if p == "-" { "stdin" } else { p.as_str() };
        let n = w
            .document(graph, name, &text)
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        out.push(format!("{name}: {n} chunk(s) written to {graph}"));
    }
    Ok(out)
}
