#![forbid(unsafe_code)]

pub mod buffer;
pub mod check;
pub mod config;
pub mod connectors;
pub mod hook;
pub mod install;
pub mod llm;
pub mod ontology;
pub mod processor;

use std::future::Future;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use bfm::Client;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::buffer::Buffer;
use crate::config::{DEFAULT_GRAPH, WorkerConfig};
use crate::connectors::{document, session};
use crate::llm::build_extractor;
use crate::processor::Processor;

pub fn client(cfg: &WorkerConfig) -> Result<Client, String> {
    let mut b = Client::builder(&cfg.server_url);
    if let Some(tok) = &cfg.token {
        b = b.bearer(tok);
    }
    b.build().map_err(|e| format!("build BFM SDK client: {e}"))
}

pub fn processor(cfg: &WorkerConfig) -> Result<Processor, String> {
    Ok(
        Processor::new(client(cfg)?, build_extractor(&cfg.provider)?)
            .with_graph_instructions(cfg.graph_instructions.clone()),
    )
}

pub async fn flush(proc: &Processor, buf: &Buffer, idle: Duration) {
    for (s, turns) in buf.due(idle) {
        let mut res = Ok(());
        for u in session::units(&s, &turns) {
            res = proc.write(DEFAULT_GRAPH, &u).await;
            if res.is_err() {
                break;
            }
        }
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
    let proc = processor(&cfg)?;
    let wake = Arc::new(Notify::new());
    let tick = (cfg.idle_flush / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
    let flusher = {
        let (buf, wake, idle) = (Arc::clone(&buf), Arc::clone(&wake), cfg.idle_flush);
        tokio::spawn(async move {
            loop {
                flush(&proc, &buf, idle).await;
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(tick) => {}
                }
            }
        })
    };
    let res = hook::serve(listener, client(&cfg)?, buf, wake, shutdown).await;
    flusher.abort();
    res
}

pub async fn import(
    cfg: &WorkerConfig,
    graph: &str,
    paths: &[String],
) -> Result<Vec<String>, String> {
    let proc = processor(cfg)?;
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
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
        let units = document::units(name, &text, &at, document::MAX_CHUNK_CHARS);
        for u in &units {
            proc.write(graph, u)
                .await
                .map_err(|e| format!("{name}: {e}"))?;
        }
        out.push(format!(
            "{name}: {} chunk(s) written to {graph}",
            units.len()
        ));
    }
    Ok(out)
}
