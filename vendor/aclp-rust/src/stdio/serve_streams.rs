use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::frame_reader::FrameReader;
use super::frame_writer::{DropReason, FrameWriter, SendResult, write_frames};
use super::stream_options::{StdioError, StreamOptions};
use crate::protocol::{DecodedFrame, ProtocolError, RpcEnvelope};

const READ_CHUNK_BYTES: usize = 8192;
const FRAME_QUEUE_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClosureReason {
    Closed,
    Eof,
    ProcessExit,
    IoError,
    ProtocolError,
    QueueFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransportClosure {
    pub reason: ClosureReason,
    pub code: Option<ProtocolError>,
}

impl TransportClosure {
    pub fn new(reason: ClosureReason) -> Self {
        Self { reason, code: None }
    }

    pub fn protocol(code: ProtocolError) -> Self {
        Self {
            reason: ClosureReason::ProtocolError,
            code: Some(code),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportState {
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransportLimits {
    pub max_frame_bytes: usize,
}

#[derive(Debug)]
pub(crate) struct Shared {
    closure: watch::Sender<Option<TransportClosure>>,
    reader: Mutex<FrameReader>,
}

impl Shared {
    pub(crate) fn finish(&self, val: TransportClosure) {
        self.closure.send_if_modified(|cur| {
            if cur.is_some() {
                return false;
            }
            *cur = Some(val);
            true
        });
    }

    pub(crate) fn closure(&self) -> Option<TransportClosure> {
        *self.closure.borrow()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<TransportClosure>> {
        self.closure.subscribe()
    }

    fn reader(&self) -> MutexGuard<'_, FrameReader> {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct MessageTransport {
    shared: Arc<Shared>,
    writer: FrameWriter,
    frames: mpsc::Receiver<DecodedFrame>,
    tasks: Vec<JoinHandle<()>>,
}

impl MessageTransport {
    pub fn state(&self) -> TransportState {
        match self.shared.closure() {
            Some(_) => TransportState::Closed,
            None => TransportState::Open,
        }
    }

    pub fn closure(&self) -> Option<TransportClosure> {
        self.shared.closure()
    }

    pub async fn recv(&mut self) -> Option<DecodedFrame> {
        self.frames.recv().await
    }

    pub async fn closed(&self) -> TransportClosure {
        let mut rx = self.shared.subscribe();
        let closure = rx.wait_for(Option::is_some).await.ok().and_then(|c| *c);
        closure.unwrap_or(TransportClosure::new(ClosureReason::Closed))
    }

    pub fn send(&self, msg: &RpcEnvelope) -> Result<SendResult, ProtocolError> {
        if self.shared.closure().is_some() {
            return Ok(SendResult::Dropped(DropReason::Closed));
        }
        self.writer.send(msg)
    }

    pub fn set_limits(&self, limits: TransportLimits) -> Result<(), ProtocolError> {
        if self.shared.closure().is_some() {
            return Err(ProtocolError::TransportClosed);
        }
        let res = self.shared.reader().set_limit(limits.max_frame_bytes);
        if let Err(err) = res {
            self.shared
                .finish(TransportClosure::protocol(ProtocolError::InvalidLimits));
            return Err(err);
        }
        self.writer.set_limit(limits.max_frame_bytes);
        Ok(())
    }

    pub async fn close(&mut self) {
        self.close_with(ClosureReason::Closed).await;
    }

    pub async fn close_with(&mut self, reason: ClosureReason) {
        self.shared.finish(TransportClosure::new(reason));
        self.frames.close();
        while self.frames.try_recv().is_ok() {}
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }

    pub(crate) fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    pub(crate) fn attach(&mut self, task: JoinHandle<()>) {
        self.tasks.push(task);
    }
}

impl Drop for MessageTransport {
    fn drop(&mut self) {
        self.shared
            .finish(TransportClosure::new(ClosureReason::Closed));
    }
}

pub fn serve_streams<R, W>(
    input: R,
    output: W,
    opts: StreamOptions,
) -> Result<MessageTransport, StdioError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    opts.validate()?;
    let (closure, _) = watch::channel(None);
    let shared = Arc::new(Shared {
        closure,
        reader: Mutex::new(FrameReader::default()),
    });
    let (frame_tx, frames) = mpsc::channel(FRAME_QUEUE_LEN);
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let pending = Arc::new(AtomicUsize::new(0));

    let reader = tokio::spawn(read_frames(input, Arc::clone(&shared), frame_tx));
    let writer = {
        let shared = Arc::clone(&shared);
        let pending = Arc::clone(&pending);
        let closed = shared.subscribe();
        tokio::spawn(async move {
            if write_frames(output, out_rx, pending, closed).await.is_err() {
                shared.finish(TransportClosure::new(ClosureReason::IoError));
            }
        })
    };

    Ok(MessageTransport {
        shared,
        writer: FrameWriter::new(opts.max_queued_bytes, out_tx, pending),
        frames,
        tasks: vec![reader, writer],
    })
}

pub fn serve_stdio(opts: StreamOptions) -> Result<MessageTransport, StdioError> {
    serve_streams(tokio::io::stdin(), tokio::io::stdout(), opts)
}

async fn read_frames<R: AsyncRead + Unpin>(
    mut input: R,
    shared: Arc<Shared>,
    tx: mpsc::Sender<DecodedFrame>,
) {
    let mut closed = shared.subscribe();
    let mut buf = vec![0u8; READ_CHUNK_BYTES];

    loop {
        let read = tokio::select! {
            r = input.read(&mut buf) => Some(r),
            _ = closed.wait_for(Option::is_some) => None,
        };
        let n = match read {
            None => return,
            Some(Err(_)) => {
                shared.finish(TransportClosure::new(ClosureReason::IoError));
                return;
            }
            Some(Ok(n)) => n,
        };

        if n == 0 {
            let closure = match shared.reader().end() {
                Ok(()) => TransportClosure::new(ClosureReason::Eof),
                Err(_) => TransportClosure::protocol(ProtocolError::UnterminatedFrame),
            };
            shared.finish(closure);
            return;
        }

        let mut frames = Vec::new();
        let res = shared.reader().push(&buf[..n], |f| frames.push(f));

        for frame in frames {
            let delivered = tokio::select! {
                r = tx.send(frame) => r.is_ok(),
                _ = closed.wait_for(Option::is_some) => false,
            };
            if !delivered {
                return;
            }
        }

        if let Err(err) = res {
            shared.finish(TransportClosure::protocol(err));
            return;
        }
    }
}
