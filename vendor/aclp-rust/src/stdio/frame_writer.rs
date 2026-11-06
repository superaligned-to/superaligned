use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use super::serve_streams::TransportClosure;
use crate::protocol::{
    DEFAULT_MAX_FRAME_BYTES, DecodeOptions, Method, ProtocolError, RpcEnvelope, encode_frame,
};

const CONTROL_RESERVE_MAX: usize = 65_536;
const CLOSE_DRAIN: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropReason {
    Closed,
    QueueFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SendResult {
    Queued,
    Dropped(DropReason),
}

#[derive(Debug)]
pub(crate) struct FrameWriter {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<AtomicUsize>,
    limit: AtomicUsize,
    max_queued_bytes: usize,
}

impl FrameWriter {
    pub(crate) fn new(
        max_queued_bytes: usize,
        tx: mpsc::UnboundedSender<Vec<u8>>,
        pending: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            tx,
            pending,
            limit: AtomicUsize::new(DEFAULT_MAX_FRAME_BYTES),
            max_queued_bytes,
        }
    }

    pub(crate) fn set_limit(&self, val: usize) {
        self.limit.store(val, Ordering::Release);
    }

    pub(crate) fn send(&self, msg: &RpcEnvelope) -> Result<SendResult, ProtocolError> {
        let opts = DecodeOptions {
            max_frame_bytes: self.limit.load(Ordering::Acquire),
            ..DecodeOptions::default()
        };
        let bytes = encode_frame(msg, opts)?;
        let len = bytes.len();
        let best_effort = matches!(
            msg.method().and_then(Method::parse),
            Some(Method::EventsNotify | Method::Receipt)
        );
        let admission = if best_effort {
            self.max_queued_bytes - CONTROL_RESERVE_MAX.min(self.max_queued_bytes / 4)
        } else {
            self.max_queued_bytes
        };
        let admitted = self
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur + len <= admission).then_some(cur + len)
            });

        if admitted.is_err() {
            return Ok(SendResult::Dropped(DropReason::QueueFull));
        }

        if self.tx.send(bytes).is_err() {
            self.pending.fetch_sub(len, Ordering::AcqRel);
            return Ok(SendResult::Dropped(DropReason::Closed));
        }

        Ok(SendResult::Queued)
    }
}

pub(crate) async fn write_frames<W: AsyncWrite + Unpin>(
    mut output: W,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pending: Arc<AtomicUsize>,
    closed: watch::Receiver<Option<TransportClosure>>,
) -> io::Result<()> {
    let mut watcher = closed.clone();
    let deadline = async move {
        let _ = watcher.wait_for(Option::is_some).await;
        tokio::time::sleep(CLOSE_DRAIN).await;
    };

    tokio::select! {
        r = drain(&mut output, &mut rx, &pending, closed) => r,
        () = deadline => Ok(()),
    }
}

async fn drain<W: AsyncWrite + Unpin>(
    output: &mut W,
    rx: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    pending: &AtomicUsize,
    mut closed: watch::Receiver<Option<TransportClosure>>,
) -> io::Result<()> {
    loop {
        let bytes = if closed.borrow().is_some() {
            match rx.try_recv() {
                Ok(bytes) => bytes,
                Err(_) => return Ok(()),
            }
        } else {
            tokio::select! {
                biased;
                b = rx.recv() => match b {
                    Some(bytes) => bytes,
                    None => return Ok(()),
                },
                changed = closed.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    continue;
                }
            }
        };
        let res = write_all(output, &bytes).await;
        pending.fetch_sub(bytes.len(), Ordering::AcqRel);
        res?;
    }
}

async fn write_all<W: AsyncWrite + Unpin>(output: &mut W, bytes: &[u8]) -> io::Result<()> {
    output.write_all(bytes).await?;
    output.flush().await
}
