use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use bfm_core::json::num;
use bfm_core::metrics;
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

use crate::pipeline::{Head, Server, panic_reply};
use crate::reply::{Reply, err_reply};
use crate::routes::match_route;
use crate::seam::Auth;
use crate::stream::{STREAM_PATH, StreamOpen};
use bfm_core::log;

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

// Leave bounded time for in-flight requests before boot closes database/cache resources.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
struct Limits {
    grace: Duration,
    header: Duration,
    request: Duration,
}

fn head_of(req: &Request<Incoming>, peer: SocketAddr) -> Head {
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
        peer_ip: peer.ip().to_string(),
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
    peer: SocketAddr,
    route: &str,
    limit: Duration,
) -> Result<Response<Body>, BoxErr> {
    let head = head_of(&req, peer);
    let head_only = head.method == "HEAD";
    let body = req.into_body();
    if head.method == "POST" && head.target.split('?').next() == Some(STREAM_PATH) {
        return Ok(match Arc::clone(&server).open_stream(head, body).await {
            StreamOpen::Refused(reply) => to_response(reply, false),
            StreamOpen::Open(acks) => {
                let mut res = Response::new(acks.boxed());
                res.headers_mut().insert(
                    hyper::header::CONTENT_TYPE,
                    hyper::header::HeaderValue::from_static("application/x-ndjson"),
                );
                res
            }
        });
    }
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
    if let Some((tpl, _)) = match_route(server.backend.routes(), &key) {
        return tpl.to_owned();
    }
    match key.as_str() {
        "POST /mcp" | "POST /v1/ingest/stream" | "GET /healthz" => key,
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
    peer: SocketAddr,
    limit: Duration,
) -> Result<Response<Body>, BoxErr> {
    let route = route_label(&server, req.method().as_str(), req.uri().path());
    let id = request_id(req.headers().get("x-request-id"));
    let method = req.method().as_str().to_owned();
    let mut scope = Some(log::Scope {
        id: id.clone(),
        namespace: None,
    });
    let started = Instant::now();
    let mut res = {
        let fut = respond(server, req, peer, &route, limit);
        tokio::pin!(fut);
        std::future::poll_fn(|cx| log::scoped(&mut scope, || fut.as_mut().poll(cx))).await
    };
    if let (Ok(r), Ok(v)) = (res.as_mut(), HeaderValue::from_str(&id)) {
        r.headers_mut().insert("x-request-id", v);
    }
    let status = res.as_ref().map_or(500, |r| r.status().as_u16());
    metrics::add(
        "bfm_http_requests_total",
        &[("route", &route), ("status", &status.to_string())],
        1.0,
    );
    metrics::observe(
        "bfm_http_request_duration_seconds",
        &[("route", &route)],
        started.elapsed().as_secs_f64(),
    );
    let ns = scope
        .as_ref()
        .and_then(|sc| sc.namespace.clone())
        .map_or(Value::Null, Value::String);
    log::scoped(&mut scope, || {
        log::info(
            "server",
            "request",
            &[
                ("method", Value::String(method)),
                ("route", Value::String(route)),
                ("status", num(f64::from(status))),
                ("latency_ms", num(started.elapsed().as_secs_f64() * 1000.0)),
                ("namespace", ns),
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
    peer: SocketAddr,
    mut shutdown: watch::Receiver<bool>,
    limits: Limits,
) {
    let svc = service_fn(move |req| observed(Arc::clone(&server), req, peer, limits.request));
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
                let Ok((stream, peer)) = accepted else { continue };
                connections.spawn(conn(Arc::clone(&server), stream, peer, stopped.clone(), limits));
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
    use crate::seam::{Backend, Call, Fail, Fut, McpCall, Out};
    use serde_json::Map;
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
        fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
            Box::pin(async { Ok(()) })
        }

        fn routes(&self) -> &[&str] {
            &crate::routes::ROUTES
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

        fn mcp<'a>(&'a self, _call: &'a McpCall<'a>) -> Fut<'a, Result<Value, Fail>> {
            Box::pin(async { Err(Fail::other("unused MCP endpoint")) })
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
        let cfg = bfm_service::config::parse_config(
            &Value::Object(Map::new()),
            &bfm_core::compat::Env::new(),
            "/home/test",
        )?;
        let server = Arc::new(Server::new(
            crate::LocalAuth::new(vec!["main".to_owned()], "main".to_owned()),
            backend.clone(),
            crate::ServerCfg {
                policy: crate::transport::guard_policy_for(&cfg),
                ui_origins: Vec::new(),
                ingest: crate::IngestLimits::of(&cfg),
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
    async fn health_is_counted_by_template_and_metrics_is_not_public() -> Result<(), BoxErr> {
        let (address, backend, stop, task) = start(2, Duration::from_secs(1)).await?;
        let mut stream = request(address).await?;
        backend.entered.acquire().await?.forget();
        backend.release.notify_one();
        let mut buf = [0; 1024];
        let n = stream.read(&mut buf).await?;
        assert!(buf[..n].starts_with(b"HTTP/1.1 200"));
        let mut other = TcpStream::connect(address).await?;
        other
            .write_all(
                format!("GET /metrics HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await?;
        let mut res = String::new();
        other.read_to_string(&mut res).await?;
        assert!(res.starts_with("HTTP/1.1 404"), "{res}");
        let text = metrics::render();
        assert!(
            text.contains("bfm_http_requests_total{route=\"GET /v1/health\",status=\"200\"}"),
            "{text}"
        );
        assert!(!text.contains("route=\"GET /metrics\""));
        assert!(stop.send(()).is_ok());
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        Ok(())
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
        assert_eq!(backend.active.load(Ordering::SeqCst), 0);
        assert!(stop.send(()).is_ok());
        tokio::time::timeout(Duration::from_secs(1), task).await??;
        Ok(())
    }
}
