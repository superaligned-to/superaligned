use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::core::log;
use crate::core::telemetry::Telemetry;
use crate::core::telemetry::metrics::PROMETHEUS_CONTENT_TYPE;
use crate::server::reply::{Reply, err_reply, not_found};
use crate::server::routes::HEALTHZ_PRODUCT;
use crate::server::seam::Backend;

type Body = BoxBody<Bytes, Infallible>;
type BoxErr = Box<dyn std::error::Error + Send + Sync>;

const MAX_CONNECTIONS: usize = 16;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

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

async fn handle<P: Send + Sync + 'static>(
    telemetry: Arc<Telemetry>,
    backend: Arc<dyn Backend<P>>,
    req: Request<Incoming>,
) -> Result<Response<Body>, BoxErr> {
    let method = req.method().as_str();
    let head_only = method == "HEAD";
    let path = req.uri().path();
    let reply = match path {
        "/metrics" => {
            if method != "GET" && method != "HEAD" {
                err_reply(405, "method not allowed").with_header("allow", "GET, HEAD")
            } else {
                Reply::text(200, PROMETHEUS_CONTENT_TYPE, telemetry.render_metrics())
            }
        }
        "/healthz" => {
            if method != "GET" && method != "HEAD" {
                err_reply(405, "method not allowed").with_header("allow", "GET, HEAD")
            } else {
                let mut body = serde_json::Map::new();
                body.insert("ok".to_owned(), serde_json::Value::Bool(true));
                body.insert(
                    "product".to_owned(),
                    serde_json::Value::String(HEALTHZ_PRODUCT.to_owned()),
                );
                if let Some(startup) = backend.startup() {
                    body.insert("startup".to_owned(), startup);
                }
                Reply::json(200, &serde_json::Value::Object(body))
            }
        }
        "/readyz" => {
            if method != "GET" && method != "HEAD" {
                err_reply(405, "method not allowed").with_header("allow", "GET, HEAD")
            } else {
                match tokio::time::timeout(REQUEST_TIMEOUT, backend.ready()).await {
                    Ok(why) if why.is_empty() => Reply::json(200, &json!({ "ok": true })),
                    Ok(why) => {
                        let warming = why.contains(&"warming");
                        let reasons = why
                            .into_iter()
                            .map(|r| serde_json::Value::String(r.to_owned()))
                            .collect();
                        log::warn(
                            "metrics",
                            "not ready",
                            &[("reasons", serde_json::Value::Array(reasons))],
                        );
                        if warming {
                            Reply::json(503, &json!({ "ok": false, "reason": "warming" }))
                        } else {
                            Reply::json(503, &json!({ "ok": false }))
                        }
                    }
                    Err(_) => Reply::json(503, &json!({ "ok": false })),
                }
            }
        }
        _ => not_found(),
    };
    Ok(to_response(reply, head_only))
}

async fn conn<P: Send + Sync + 'static>(
    telemetry: Arc<Telemetry>,
    backend: Arc<dyn Backend<P>>,
    stream: TcpStream,
    mut shutdown: watch::Receiver<bool>,
) {
    let svc = service_fn(move |req| handle(Arc::clone(&telemetry), Arc::clone(&backend), req));
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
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

pub async fn serve<P: Send + Sync + 'static>(
    listener: TcpListener,
    telemetry: Arc<Telemetry>,
    backend: Arc<dyn Backend<P>>,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    let (stop, stopped) = watch::channel(false);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let Ok((stream, _)) = accepted else { continue };
                connections.spawn(conn(
                    Arc::clone(&telemetry),
                    Arc::clone(&backend),
                    stream,
                    stopped.clone(),
                ));
            }
        }
    }
    drop(listener);
    let _ = stop.send(true);
    let drained = tokio::time::timeout(SHUTDOWN_GRACE, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}
