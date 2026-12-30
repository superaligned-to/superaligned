use std::convert::Infallible;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use crate::core::json::num;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::HeaderValue;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::core::log;
use crate::core::telemetry::otlp::{AttrValue, SpanKind, SpanRecord, SpanStatus, now_unix_nanos};
use crate::core::telemetry::{self, metrics::normalize_method};
use crate::server::pipeline::{Head, Server, panic_reply};
use crate::server::reply::{Reply, err_reply};
use crate::server::routes::match_route;
use crate::server::seam::Auth;

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
struct Limits {
    grace: Duration,
    header: Duration,
    request: Duration,
}

fn head_of(req: &Request<Incoming>) -> Head {
    let uri = req.uri();
    let target = if uri.authority().is_some() {
        uri.to_string()
    } else {
        uri.path_and_query()
            .map_or_else(|| "/".to_owned(), |p| p.as_str().to_owned())
    };
    let mut headers: Vec<(String, String)> = Vec::new();
    for (k, v) in req.headers() {
        let val = String::from_utf8_lossy(v.as_bytes()).into_owned();
        match headers.iter_mut().find(|(n, _)| n == k.as_str()) {
            Some((_, cur)) => {
                cur.push_str(", ");
                cur.push_str(&val);
            }
            None => headers.push((k.as_str().to_owned(), val)),
        }
    }
    Head {
        method: req.method().as_str().to_owned(),
        target,
        headers,
    }
}

type Body = BoxBody<Bytes, Infallible>;

fn to_response(reply: Reply, head_only: bool) -> Response<Body> {
    let mut res = Response::builder().status(reply.status);
    for (k, v) in &reply.headers {
        res = res.header(k.as_str(), v.as_str());
    }
    let body = if head_only {
        Bytes::new()
    } else {
        Bytes::from(reply.body)
    };
    res.body(Full::new(body).boxed()).unwrap_or_else(|_| {
        let mut r = Response::new(Full::new(Bytes::new()).boxed());
        *r.status_mut() = hyper::StatusCode::INTERNAL_SERVER_ERROR;
        r
    })
}

async fn respond<G: Auth>(
    server: Arc<Server<G>>,
    req: Request<Incoming>,
    route: &str,
    limit: Duration,
) -> Result<Response<Body>, BoxErr> {
    let head = head_of(&req);
    let head_only = head.method == "HEAD";
    let body = req.into_body();
    let handler = tokio::time::timeout(limit, server.handle(head, body));
    tokio::pin!(handler);
    let result = std::future::poll_fn(|cx| {
        match catch_unwind(AssertUnwindSafe(|| handler.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    })
    .await;
    match result {
        Ok(Ok(reply)) => Ok(to_response(reply, head_only)),
        Ok(Err(_)) => {
            log::warn(
                "server",
                "request timed out",
                &[("route", Value::String(route.to_owned()))],
            );
            Ok(to_response(err_reply(504, "request timed out"), head_only))
        }
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "internal error".to_owned());
            Ok(to_response(panic_reply(&msg, route), head_only))
        }
    }
}

fn route_label<G: Auth>(server: &Server<G>, method: &str, path: &str) -> String {
    let method = if method == "HEAD" { "GET" } else { method };
    let key = format!("{method} {path}");
    if let Some((route, _)) = match_route(server.backend.routes(), &key) {
        return route.key.to_owned();
    }
    if let Some((route, _)) = match_route(server.backend.internal_routes(), &key) {
        return route.key.to_owned();
    }
    match key.as_str() {
        "POST /mcp" | "GET /healthz" | "GET /readyz" => key,
        _ => "other".to_owned(),
    }
}

fn request_id(hv: Option<&HeaderValue>) -> String {
    let ok = hv
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            (1..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
        .map(str::to_owned);
    ok.unwrap_or_else(|| Uuid::new_v4().simple().to_string())
}

async fn observed<G: Auth>(
    server: Arc<Server<G>>,
    req: Request<Incoming>,
    limit: Duration,
) -> Result<Response<Body>, BoxErr> {
    let route = route_label(&server, req.method().as_str(), req.uri().path());
    let id = request_id(req.headers().get("x-request-id"));
    let method = req.method().as_str().to_owned();
    let traceparent = req
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok());
    let tracestate = req
        .headers()
        .get("tracestate")
        .and_then(|v| v.to_str().ok());
    let tel = Arc::clone(&server.telemetry);
    let trace = tel.extract_trace(traceparent, tracestate);
    let mut scope = Some(log::Scope::with_trace(
        id.clone(),
        trace.trace_id.clone(),
        trace.span_id.clone(),
    ));
    let _in_flight = tel.metrics().track_in_flight();
    let started = Instant::now();
    let start_ns = if trace.sampled && tel.has_exporter() {
        now_unix_nanos()
    } else {
        0
    };
    let mut res = {
        let fut = telemetry::scope(
            Arc::clone(&tel),
            trace.clone(),
            respond(server, req, &route, limit),
        );
        tokio::pin!(fut);
        std::future::poll_fn(|cx| log::scoped(&mut scope, || fut.as_mut().poll(cx))).await
    };
    if let Ok(r) = res.as_mut() {
        if let Ok(v) = HeaderValue::from_str(&id) {
            r.headers_mut().insert("x-request-id", v);
        }
        if let Ok(v) = HeaderValue::from_str(&trace.to_traceparent()) {
            r.headers_mut().insert("traceparent", v);
        }
        if let Some(ts) = &trace.tracestate
            && let Ok(v) = HeaderValue::from_str(ts)
        {
            r.headers_mut().insert("tracestate", v);
        }
    }
    let elapsed_secs = started.elapsed().as_secs_f64();
    let status = res.as_ref().map_or(500, |r| r.status().as_u16());
    tel.metrics()
        .record_http(&method, &route, status, elapsed_secs);
    let is_probe = matches!(
        route.as_str(),
        "GET /healthz" | "GET /readyz" | "GET /v1/metrics"
    );
    if trace.sampled && tel.has_exporter() && (!is_probe || trace.parent_span_id.is_some()) {
        let end_ns = now_unix_nanos();
        let span_status = if status >= 500 {
            SpanStatus::Error
        } else {
            SpanStatus::Ok
        };
        tel.emit_span(SpanRecord {
            trace_id: trace.trace_id,
            span_id: trace.span_id,
            parent_span_id: trace.parent_span_id,
            name: route.clone(),
            kind: SpanKind::Server,
            start_ns,
            end_ns,
            attributes: vec![
                (
                    "http.request.method".to_owned(),
                    AttrValue::Str(normalize_method(&method).to_owned()),
                ),
                ("http.route".to_owned(), AttrValue::Str(route.clone())),
                (
                    "http.response.status_code".to_owned(),
                    AttrValue::Int(i64::from(status)),
                ),
                ("request.id".to_owned(), AttrValue::Str(id)),
            ],
            status: span_status,
            status_message: None,
        });
    }
    if status < 400 && matches!(method.as_str(), "GET" | "HEAD") {
        return res;
    }
    log::scoped(&mut scope, || {
        log::info(
            "server",
            "request",
            &[
                ("method", Value::String(method)),
                ("route", Value::String(route)),
                ("status", num(f64::from(status))),
                ("latency_ms", num(elapsed_secs * 1000.0)),
            ],
        );
    });
    res
}

pub async fn listen(addr: &str, port: u16) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind((addr, port)).await?;
    log::info(
        "server",
        "listening",
        &[
            ("address", Value::String(addr.to_owned())),
            ("port", num(f64::from(port))),
        ],
    );
    Ok(listener)
}

async fn conn<G: Auth>(
    server: Arc<Server<G>>,
    stream: TcpStream,
    mut shutdown: watch::Receiver<bool>,
    limits: Limits,
) {
    let svc = service_fn(move |req| observed(Arc::clone(&server), req, limits.request));
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header)
        .serve_connection(TokioIo::new(stream), svc);
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {}
        _ = shutdown.changed() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

pub async fn serve<G: Auth>(
    listener: TcpListener,
    server: Arc<Server<G>>,
    shutdown: impl Future<Output = ()>,
    max_connections: usize,
) {
    let limits = Limits {
        grace: SHUTDOWN_GRACE,
        header: HEADER_TIMEOUT,
        request: REQUEST_TIMEOUT,
    };
    serve_bounded(listener, server, shutdown, max_connections, limits).await;
}

async fn serve_bounded<G: Auth>(
    listener: TcpListener,
    server: Arc<Server<G>>,
    shutdown: impl Future<Output = ()>,
    capacity: usize,
    limits: Limits,
) {
    tokio::pin!(shutdown);
    let (stop, stopped) = watch::channel(false);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < capacity => {
                let Ok((stream, _)) = accepted else { continue };
                connections.spawn(conn(Arc::clone(&server), stream, stopped.clone(), limits));
            }
        }
    }
    drop(listener);
    let _ = stop.send(true);
    let drained = tokio::time::timeout(limits.grace, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::seam::{Backend, Call, Fail, Fut, McpCall, Out};
    use serde_json::Map;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::{Notify, Semaphore, oneshot};

    #[test]
    fn request_id_keeps_valid_values_and_generates_otherwise() {
        let hv = |s: &str| HeaderValue::from_str(s).ok();
        assert_eq!(request_id(hv("abc-1._Z").as_ref()), "abc-1._Z");
        let long = "a".repeat(128);
        assert_eq!(request_id(hv(&long).as_ref()), long);
        for bad in [
            Some("a".repeat(129)),
            Some("a b".to_owned()),
            Some(String::new()),
            None,
        ] {
            let got = request_id(bad.as_deref().and_then(hv).as_ref());
            assert_eq!(got.len(), 32);
            assert!(got.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    struct Blocking {
        entered: Semaphore,
        release: Notify,
        active: AtomicUsize,
    }

    struct Active<'a>(&'a AtomicUsize);

    impl Drop for Active<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Backend for Blocking {
        fn routes(&self) -> &[crate::server::routes::Route] {
            &crate::server::routes::ROUTES
        }

        fn call<'a>(&'a self, _call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>> {
            Box::pin(async move {
                self.active.fetch_add(1, Ordering::SeqCst);
                let _active = Active(&self.active);
                self.entered.add_permits(1);
                self.release.notified().await;
                Ok(Out::Json(Value::Null))
            })
        }

        fn mcp<'a>(&'a self, call: &'a McpCall<'a>) -> Fut<'a, Result<Value, Fail>> {
            Box::pin(async move {
                struct NoopMcp;
                impl crate::server::mcp::McpBackend for NoopMcp {
                    async fn route(
                        &self,
                        _ctx: &crate::server::mcp::Ctx<'_>,
                        _call: &crate::server::mcp::RouteCall<'_>,
                    ) -> crate::server::mcp::McpResult {
                        Ok(Value::Null)
                    }
                }
                let id = call.rpc.get("id").cloned().unwrap_or(Value::Null);
                let method = call
                    .rpc
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ctx = crate::server::mcp::Ctx {
                    access: call.access,
                    graph: call.graph,
                    core: call.core,
                };
                Ok(crate::server::mcp::dispatch_mcp(
                    &NoopMcp,
                    &ctx,
                    &id,
                    method,
                    call.rpc.get("params"),
                )
                .await)
            })
        }
    }

    type Fixture = (
        SocketAddr,
        Arc<Blocking>,
        oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    );

    async fn start(capacity: usize, grace: Duration) -> Result<Fixture, BoxErr> {
        let limits = Limits {
            grace,
            header: HEADER_TIMEOUT,
            request: REQUEST_TIMEOUT,
        };
        start_with(capacity, limits).await
    }

    async fn start_with(capacity: usize, limits: Limits) -> Result<Fixture, BoxErr> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let backend = Arc::new(Blocking {
            entered: Semaphore::new(0),
            release: Notify::new(),
            active: AtomicUsize::new(0),
        });
        let cfg = crate::service::config::parse_config(
            &Value::Object(Map::new()),
            &crate::core::compat::Env::new(),
        )?;
        let server = Arc::new(Server::new(
            crate::server::LocalAuth::new(),
            backend.clone(),
            crate::server::ServerCfg {
                policy: crate::server::transport::guard_policy_for(&cfg),
            },
        ));
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve_bounded(
            listener,
            server,
            async move {
                let _ = stopped.await;
            },
            capacity,
            limits,
        ));
        Ok((address, backend, stop, task))
    }

    async fn request(address: SocketAddr) -> Result<TcpStream, BoxErr> {
        let mut stream = TcpStream::connect(address).await?;
        stream
            .write_all(format!("GET /v1/health HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
            .await?;
        Ok(stream)
    }

    #[tokio::test]
    async fn shutdown_finishes_inflight_response_and_closes_keepalive() -> Result<(), BoxErr> {
        let (address, backend, stop, mut task) = start(2, Duration::from_secs(2)).await?;
        let mut stream = request(address).await?;
        backend.entered.acquire().await?.forget();
        assert!(stop.send(()).is_ok(), "shutdown receiver must remain alive");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut task)
                .await
                .is_err(),
            "shutdown must wait for the active handler"
        );
        backend.release.notify_one();
        let mut response = String::new();
        let read =
            tokio::time::timeout(Duration::from_secs(1), stream.read_to_string(&mut response))
                .await;
        assert!(read.is_ok(), "graceful shutdown must close keepalive");
        read??;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        assert_eq!(backend.active.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_deadline_cancels_and_joins_active_handlers() -> Result<(), BoxErr> {
        let (address, backend, stop, task) = start(2, Duration::from_millis(50)).await?;
        let _stream = request(address).await?;
        backend.entered.acquire().await?.forget();
        assert!(stop.send(()).is_ok(), "shutdown receiver must remain alive");
        let joined = tokio::time::timeout(Duration::from_secs(1), task).await;
        assert!(joined.is_ok(), "shutdown must have a finite deadline");
        joined??;
        assert_eq!(
            backend.active.load(Ordering::SeqCst),
            0,
            "serve must not return with detached request work"
        );
        Ok(())
    }

    #[tokio::test]
    async fn capacity_applies_backpressure_until_connections_finish() -> Result<(), BoxErr> {
        let (address, backend, stop, task) = start(2, Duration::from_secs(1)).await?;
        let first = request(address).await?;
        let second = request(address).await?;
        backend.entered.acquire_many(2).await?.forget();
        let mut waiting = request(address).await?;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), backend.entered.acquire())
                .await
                .is_err(),
            "full capacity must not start another handler"
        );
        backend.release.notify_waiters();
        drop((first, second));
        let admitted =
            tokio::time::timeout(Duration::from_secs(1), backend.entered.acquire()).await;
        assert!(
            admitted.is_ok(),
            "a released slot must admit a waiting connection"
        );
        admitted??.forget();
        assert!(stop.send(()).is_ok(), "shutdown receiver must remain alive");
        backend.release.notify_one();
        let mut response = String::new();
        tokio::time::timeout(
            Duration::from_secs(1),
            waiting.read_to_string(&mut response),
        )
        .await??;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        assert_eq!(backend.active.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_closes_idle_keepalive_without_waiting_for_the_deadline() -> Result<(), BoxErr>
    {
        let (address, _backend, stop, task) = start(2, Duration::from_secs(2)).await?;
        let mut stream = TcpStream::connect(address).await?;
        stream
            .write_all(format!("GET /healthz HTTP/1.1\r\nHost: {address}\r\n\r\n").as_bytes())
            .await?;
        let mut response = [0; 1024];
        let count = stream.read(&mut response).await?;
        assert!(response[..count].starts_with(b"HTTP/1.1 200"));
        assert!(stop.send(()).is_ok(), "shutdown receiver must remain alive");
        let joined = tokio::time::timeout(Duration::from_secs(1), task).await;
        assert!(
            joined.is_ok(),
            "idle keepalive must close before the drain deadline"
        );
        joined??;
        let mut remaining = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut remaining)).await;
        assert!(read.is_ok(), "idle socket must reach EOF");
        read??;
        Ok(())
    }

    #[tokio::test]
    async fn a_connection_that_never_finishes_its_header_is_closed() -> Result<(), BoxErr> {
        let limits = Limits {
            grace: Duration::from_secs(1),
            header: Duration::from_millis(100),
            request: REQUEST_TIMEOUT,
        };
        let (address, _backend, stop, task) = start_with(2, limits).await?;
        let mut stream = TcpStream::connect(address).await?;
        stream
            .write_all(b"GET /v1/health HTTP/1.1\r\nHost: ")
            .await?;
        let mut rest = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut rest)).await;
        assert!(read.is_ok(), "a stalled header must close the connection");
        read??;
        assert!(stop.send(()).is_ok());
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        Ok(())
    }

    #[tokio::test]
    async fn a_request_that_outlives_the_limit_answers_504() -> Result<(), BoxErr> {
        let limits = Limits {
            grace: Duration::from_secs(1),
            header: HEADER_TIMEOUT,
            request: Duration::from_millis(100),
        };
        let (address, backend, stop, task) = start_with(2, limits).await?;
        let mut stream = request(address).await?;
        let mut buf = [0; 1024];
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await??;
        assert!(buf[..n].starts_with(b"HTTP/1.1 504"));
        assert!(String::from_utf8_lossy(&buf[..n]).contains("\"code\":\"unavailable\""));
        assert_eq!(backend.active.load(Ordering::SeqCst), 0);
        assert!(stop.send(()).is_ok());
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        Ok(())
    }

    async fn exchange_once(address: SocketAddr, wire: &str) -> Result<String, BoxErr> {
        let mut stream = TcpStream::connect(address).await?;
        stream.write_all(wire.as_bytes()).await?;
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
            .await??;
        Ok(response)
    }

    #[tokio::test]
    async fn mcp_streamable_http_handles_notifications_ping_and_disallowed_methods()
    -> Result<(), BoxErr> {
        let (address, _backend, stop, task) = start(4, Duration::from_secs(1)).await?;

        let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let notif_wire = format!(
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{notif}",
            notif.len()
        );
        let notif_res = exchange_once(address, &notif_wire).await?;
        assert!(notif_res.starts_with("HTTP/1.1 202"), "{notif_res}");
        let (_, notif_body) = notif_res
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("missing header boundary: {notif_res}"));
        assert!(notif_body.is_empty(), "{notif_body:?}");

        let ping = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        let ping_wire = format!(
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping}",
            ping.len()
        );
        let ping_res = exchange_once(address, &ping_wire).await?;
        assert!(ping_res.starts_with("HTTP/1.1 200"), "{ping_res}");
        let (_, ping_body) = ping_res
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("missing header boundary: {ping_res}"));
        let parsed: Value = serde_json::from_str(ping_body)?;
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["result"], serde_json::json!({}));

        for method in ["GET", "DELETE"] {
            let wire =
                format!("{method} /mcp HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
            let res = exchange_once(address, &wire).await?;
            assert!(res.starts_with("HTTP/1.1 405"), "{method}: {res}");
            assert!(
                res.to_ascii_lowercase().contains("\r\nallow: post\r\n"),
                "{method}: {res}"
            );
        }

        assert!(stop.send(()).is_ok());
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        Ok(())
    }
}
