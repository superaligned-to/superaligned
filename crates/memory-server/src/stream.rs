use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use http_body_util::BodyExt as _;
use hyper::body::{Body, Bytes, Frame, Incoming};
use memory_core::js_json::JsonValue;
use tokio::sync::mpsc;

use crate::pipeline::{Head, Server};
use crate::reply::{Reply, err_reply, fail_reply};
use crate::seam::{AccessRequest, Admitted, Call, Gate, Grant, Out};
use crate::transport::{BrowserGuardInput, ParsedUrl, browser_guard_refusal};

pub const STREAM_PATH: &str = "/v1/ingest/stream";

const INGEST_KEY: &str = "POST /v1/ingest";
const LINE_MAX: usize = 1_048_576;
const ACK_QUEUE: usize = 64;
const RETRY_AFTER_SECS: f64 = 30.0;

pub struct AckBody(mpsc::Receiver<Bytes>);

impl Body for AckBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx).map(|b| b.map(|b| Ok(Frame::data(b))))
    }
}

pub enum StreamOpen {
    Refused(Reply),
    Open(AckBody),
}

enum Line {
    Text(String),
    TooLong,
}

#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
    skipping: bool,
}

impl Lines {
    fn push(&mut self, data: &[u8]) -> Vec<Line> {
        let mut out = Vec::new();
        let mut rest = data;
        while let Some(i) = rest.iter().position(|b| *b == b'\n') {
            let (piece, tail) = rest.split_at(i);
            rest = &tail[1..];
            if self.skipping {
                self.skipping = false;
                self.buf.clear();
                continue;
            }
            if self.buf.len() + piece.len() > LINE_MAX {
                self.buf.clear();
                out.push(Line::TooLong);
                continue;
            }
            self.buf.extend_from_slice(piece);
            out.push(Line::Text(
                String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned(),
            ));
        }
        if !self.skipping {
            if self.buf.len() + rest.len() > LINE_MAX {
                self.buf.clear();
                self.skipping = true;
                out.push(Line::TooLong);
            } else {
                self.buf.extend_from_slice(rest);
            }
        }
        out
    }

    fn finish(&mut self) -> Option<Line> {
        if self.skipping || self.buf.is_empty() {
            return None;
        }
        Some(Line::Text(
            String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned(),
        ))
    }
}

#[derive(Default)]
struct Tally {
    lines: usize,
    accepted: usize,
    duplicate: usize,
    rejected: usize,
    retry: usize,
}

fn row(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn text(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn num(v: usize) -> JsonValue {
    JsonValue::Number(v as f64)
}

async fn emit(tx: &mpsc::Sender<Bytes>, val: &JsonValue) -> bool {
    let mut line = val.to_json_string();
    line.push('\n');
    tx.send(Bytes::from(line)).await.is_ok()
}

fn is_stream_type(value: Option<&str>) -> bool {
    value
        .and_then(|v| v.split(';').next())
        .map(str::trim)
        .is_some_and(|t| {
            t.eq_ignore_ascii_case("application/x-ndjson")
                || t.eq_ignore_ascii_case("application/json")
        })
}

impl<G: Gate> Server<G> {
    pub async fn open_stream(self: Arc<Self>, head: Head, body: Incoming) -> StreamOpen {
        match self.admit_stream(&head).await {
            Err(reply) => StreamOpen::Refused(reply),
            Ok((admitted, grant, url)) => {
                let (tx, rx) = mpsc::channel(ACK_QUEUE);
                tokio::spawn(self.pump(admitted, grant, url, body, tx));
                StreamOpen::Open(AckBody(rx))
            }
        }
    }

    async fn admit_stream(
        &self,
        head: &Head,
    ) -> Result<(Admitted<G::Principal>, Grant, ParsedUrl), Reply> {
        let url = self.check_head(head)?;
        self.backend.refresh().await.map_err(|f| fail_reply(&f))?;
        let admitted = self.gate.authenticate(head, &url).await?;
        if !admitted.bearer {
            let input = BrowserGuardInput {
                method: head.method.clone(),
                origin: head.header("origin").map(str::to_owned),
                sec_fetch_site: head.header("sec-fetch-site").map(str::to_owned),
            };
            if let Some(msg) = browser_guard_refusal(&input, &self.policy) {
                return Err(err_reply(403, &msg));
            }
            if !is_stream_type(head.header("content-type")) {
                return Err(err_reply(
                    400,
                    "streams require Content-Type: application/x-ndjson",
                ));
            }
        }
        let empty = JsonValue::Object(Vec::new());
        let req = AccessRequest {
            key: INGEST_KEY,
            head,
            url: &url,
            body: &empty,
            rpc: false,
        };
        let grant = self
            .gate
            .access(&admitted.principal, &req)
            .await
            .map_err(|f| fail_reply(&f))?;
        Ok((admitted, grant, url))
    }

    async fn pump(
        self: Arc<Self>,
        admitted: Admitted<G::Principal>,
        grant: Grant,
        url: ParsedUrl,
        mut body: Incoming,
        tx: mpsc::Sender<Bytes>,
    ) {
        let limits = self.ingest;
        let mut lines = Lines::default();
        let mut tally = Tally::default();
        let mut batch: Vec<(usize, JsonValue)> = Vec::new();
        let mut items = 0usize;
        let mut ended = None;
        'read: loop {
            let frame = match tokio::time::timeout(limits.stream_idle, body.frame()).await {
                Err(_) => {
                    ended = Some("idle_timeout");
                    break;
                }
                Ok(None) | Ok(Some(Err(_))) => break,
                Ok(Some(Ok(frame))) => frame,
            };
            let Ok(data) = frame.into_data() else {
                continue;
            };
            for line in lines.push(&data) {
                if !self
                    .take(&line, &mut tally, &mut batch, &mut items, &tx)
                    .await
                {
                    ended = Some("stream_item_limit");
                    break 'read;
                }
                if batch.len() >= limits.max_batch
                    && !self
                        .flush(&admitted, &grant, &url, &mut batch, &mut tally, &tx)
                        .await
                {
                    return;
                }
            }
            if !self
                .flush(&admitted, &grant, &url, &mut batch, &mut tally, &tx)
                .await
            {
                return;
            }
        }
        if ended.is_none()
            && let Some(line) = lines.finish()
            && !self
                .take(&line, &mut tally, &mut batch, &mut items, &tx)
                .await
        {
            ended = Some("stream_item_limit");
        }
        if !self
            .flush(&admitted, &grant, &url, &mut batch, &mut tally, &tx)
            .await
        {
            return;
        }
        let mut done = vec![
            ("done", JsonValue::Bool(ended.is_none())),
            ("lines", num(tally.lines)),
            ("accepted", num(tally.accepted)),
            ("duplicate", num(tally.duplicate)),
            ("rejected", num(tally.rejected)),
            ("retry", num(tally.retry)),
        ];
        if let Some(why) = ended {
            done.push(("error", text(why)));
        }
        emit(&tx, &row(done)).await;
    }

    async fn take(
        &self,
        line: &Line,
        tally: &mut Tally,
        batch: &mut Vec<(usize, JsonValue)>,
        items: &mut usize,
        tx: &mpsc::Sender<Bytes>,
    ) -> bool {
        tally.lines += 1;
        let at = tally.lines;
        let reject = |reason: &str| {
            row(vec![
                ("line", num(at)),
                ("status", text("rejected")),
                ("reason", text(reason)),
            ])
        };
        let raw = match line {
            Line::TooLong => {
                tally.rejected += 1;
                return emit(tx, &reject("line_too_long")).await;
            }
            Line::Text(raw) => raw.trim(),
        };
        if raw.is_empty() {
            return true;
        }
        if *items >= self.ingest.stream_max_items {
            return false;
        }
        *items += 1;
        match JsonValue::from_json_str(raw) {
            Ok(val @ JsonValue::Object(_)) => batch.push((at, val)),
            Ok(_) => {
                tally.rejected += 1;
                emit(tx, &reject("item_invalid")).await;
            }
            Err(_) => {
                tally.rejected += 1;
                emit(tx, &reject("json_invalid")).await;
            }
        }
        true
    }

    async fn flush(
        &self,
        admitted: &Admitted<G::Principal>,
        grant: &Grant,
        url: &ParsedUrl,
        batch: &mut Vec<(usize, JsonValue)>,
        tally: &mut Tally,
        tx: &mpsc::Sender<Bytes>,
    ) -> bool {
        if batch.is_empty() {
            return true;
        }
        let pending = std::mem::take(batch);
        let body = row(vec![(
            "items",
            JsonValue::Array(pending.iter().map(|(_, v)| v.clone()).collect()),
        )]);
        let access = grant.context();
        let call = Call {
            key: INGEST_KEY,
            id: None,
            principal: &admitted.principal,
            access: &access,
            agent: grant.agent.as_ref(),
            body: &body,
            url,
        };
        let out = self.backend.call(&call).await;
        self.swr.clear();
        let mut credit = 0.0;
        let mut retry_after = None;
        match out {
            Ok(Out::Json(v) | Out::Accepted(v) | Out::Coded(_, v)) => {
                credit = v.get("credit").and_then(JsonValue::as_f64).unwrap_or(0.0);
                let results = v.get("results").and_then(JsonValue::as_array);
                for r in results.into_iter().flatten() {
                    let idx = r.get("index").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
                    let Some((at, _)) = pending.get(idx) else {
                        continue;
                    };
                    let status = r
                        .get("status")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("rejected");
                    match status {
                        "accepted" => tally.accepted += 1,
                        "duplicate" => tally.duplicate += 1,
                        _ => tally.rejected += 1,
                    }
                    let mut fields = vec![("line", num(*at)), ("status", text(status))];
                    if let Some(id) = r.get("id") {
                        fields.push(("id", id.clone()));
                    }
                    if let Some(reason) = r.get("reason") {
                        fields.push(("reason", reason.clone()));
                    }
                    if !emit(tx, &row(fields)).await {
                        return false;
                    }
                }
            }
            Err(fail) => {
                let full = fail.status == 429;
                if full {
                    retry_after = Some(RETRY_AFTER_SECS);
                }
                for (at, _) in &pending {
                    let (status, reason) = if full {
                        tally.retry += 1;
                        ("retry", "queue_full")
                    } else {
                        tally.rejected += 1;
                        ("rejected", fail.code)
                    };
                    let fields = vec![
                        ("line", num(*at)),
                        ("status", text(status)),
                        ("reason", text(reason)),
                    ];
                    if !emit(tx, &row(fields)).await {
                        return false;
                    }
                }
            }
        }
        let mut fields = vec![("credit", JsonValue::Number(credit))];
        if let Some(secs) = retry_after {
            fields.push(("retryAfter", JsonValue::Number(secs)));
        }
        emit(tx, &row(fields)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(lines: Vec<Line>) -> Vec<String> {
        lines
            .into_iter()
            .map(|l| match l {
                Line::Text(t) => t,
                Line::TooLong => "<long>".to_owned(),
            })
            .collect()
    }

    #[test]
    fn a_line_split_across_frames_is_joined() {
        let mut lines = Lines::default();
        assert!(lines.push(b"{\"a\"").is_empty());
        assert_eq!(
            texts(lines.push(b":1}\n{\"b\":2}\n")),
            ["{\"a\":1}", "{\"b\":2}"]
        );
        assert!(lines.finish().is_none());
        lines.push(b"tail");
        assert!(matches!(lines.finish(), Some(Line::Text(t)) if t == "tail"));
    }

    #[test]
    fn an_overlong_line_is_reported_once_and_skipped_to_its_newline() {
        let mut lines = Lines::default();
        let big = vec![b'x'; LINE_MAX + 10];
        assert_eq!(texts(lines.push(&big)), ["<long>"]);
        assert!(lines.push(&big).is_empty());
        assert_eq!(texts(lines.push(b"\nok\n")), ["ok"]);
        let mut whole = big.clone();
        whole.push(b'\n');
        assert_eq!(texts(Lines::default().push(&whole)), ["<long>"]);
    }
}
