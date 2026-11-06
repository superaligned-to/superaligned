use std::io::{self, Cursor};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use agent_context_lifecycle_protocol::protocol::{
    Event, Id, Item, Limits, PositiveCounter, Profile, ServerIdentity,
};
use agent_context_lifecycle_protocol::server::{
    EventContext, Handler, HandlerError, ResolveContext, Server, ServerOptions,
};
use agent_context_lifecycle_protocol::stdio::{ClosureReason, StreamOptions, serve_streams};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, ReadBuf, Stdin};

// Keep the real initialization exchange live, then buffer the remaining OS stdin
// until its writer closes. Returning those bytes and EOF synchronously makes the
// SDK queue the final decoded frames and record closure before dispatch resumes.
// This exercises the reader/server scheduling race without timing assumptions.
struct BufferedTail {
    reading: Pin<Box<dyn Future<Output = io::Result<Vec<u8>>> + Send>>,
    buffered: Option<Cursor<Vec<u8>>>,
}

impl BufferedTail {
    fn new(mut input: BufReader<Stdin>) -> Self {
        Self {
            reading: Box::pin(async move {
                let mut bytes = Vec::new();
                input.read_to_end(&mut bytes).await?;
                Ok(bytes)
            }),
            buffered: None,
        }
    }
}

impl AsyncRead for BufferedTail {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.buffered.is_none() {
            let bytes = ready!(self.reading.as_mut().poll(cx))?;
            self.buffered = Some(Cursor::new(bytes));
        }
        let buffered = self
            .buffered
            .as_mut()
            .ok_or_else(|| io::Error::other("stdin buffering completed without buffered bytes"))?;
        Pin::new(buffered).poll_read(cx, buf)
    }
}

struct Fixture {
    events: Arc<Mutex<Vec<Value>>>,
}

impl Handler for Fixture {
    async fn resolve(&self, _ctx: ResolveContext) -> Result<Vec<Item>, HandlerError> {
        Ok(Vec::new())
    }

    async fn on_event(&self, event: Event, _ctx: EventContext) -> Result<(), HandlerError> {
        self.events
            .lock()
            .map_err(|_| HandlerError::Failed)?
            .push(serde_json::to_value(event).map_err(|_| HandlerError::Failed)?);
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args_os()
        .nth(1)
        .ok_or("usage: aclp_clean_eof_fixture <capture.json>")?;
    let mut input = BufReader::new(tokio::io::stdin());
    let mut initialize = Vec::new();
    input.read_until(b'\n', &mut initialize).await?;
    let input = Cursor::new(initialize).chain(BufferedTail::new(input));
    let transport = serve_streams(input, tokio::io::stdout(), StreamOptions::default())?;
    let mut opts = ServerOptions::new(
        ServerIdentity {
            id: Id::new("clean-eof")?,
            name: "Clean EOF fixture".to_owned(),
        },
        Limits {
            max_frame_bytes: PositiveCounter::new(65_536)?,
            max_inflight_resolves: PositiveCounter::new(2)?,
        },
    );
    opts.profiles = vec![Profile::EventsV1];
    opts.drain_grace = Duration::from_secs(4);
    let events = Arc::new(Mutex::new(Vec::new()));
    let closure = Server::new(
        opts,
        Fixture {
            events: Arc::clone(&events),
        },
    )?
    .serve(transport)
    .await;
    let capture = json!({
        "pid": std::process::id(),
        "reason": format!("{:?}", closure.reason),
        "code": closure.code.map(|code| format!("{code:?}")),
        "events": *events.lock().map_err(|_| "capture poisoned")?
    });
    serde_json::to_writer(std::fs::File::create(out)?, &capture)?;
    if closure.reason != ClosureReason::Eof {
        return Err(format!("fatal SDK transport closure: {closure:?}").into());
    }
    Ok(())
}
