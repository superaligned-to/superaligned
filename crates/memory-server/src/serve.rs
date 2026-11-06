use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use memory_core::js_json::JsonValue;
use tokio::net::{TcpListener, TcpStream};

use crate::log;
use crate::pipeline::{Handled, Head, Server, panic_reply};
use crate::reply::Reply;

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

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

fn to_response(reply: Reply, head_only: bool) -> Response<Full<Bytes>> {
    let mut res = Response::builder().status(reply.status);
    for (k, v) in &reply.headers {
        res = res.header(k.as_str(), v.as_str());
    }
    let body = if head_only {
        Bytes::new()
    } else {
        Bytes::from(reply.body)
    };
    res.body(Full::new(body)).unwrap_or_else(|_| {
        let mut r = Response::new(Full::new(Bytes::new()));
        *r.status_mut() = hyper::StatusCode::INTERNAL_SERVER_ERROR;
        r
    })
}

async fn respond(
    server: Arc<Server>,
    req: Request<Incoming>,
    peer: SocketAddr,
) -> Result<Response<Full<Bytes>>, BoxErr> {
    let head = head_of(&req, peer);
    let head_only = head.method == "HEAD";
    let key = format!("{} {}", head.method, head.target);
    let body = req.into_body();
    let task = tokio::spawn(async move { server.handle(head, body).await });
    match task.await {
        Ok(Handled::Reply(reply)) => Ok(to_response(reply, head_only)),
        Ok(Handled::Abort) => Err("response aborted".into()),
        Err(err) if err.is_panic() => {
            let payload = err.into_panic();
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "internal error".to_owned());
            Ok(to_response(panic_reply(&msg, &key), head_only))
        }
        Err(err) => Err(Box::new(err)),
    }
}

pub async fn listen(addr: &str, port: u16) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind((addr, port)).await?;
    log::info(
        "listening",
        &[
            ("address", JsonValue::String(addr.to_owned())),
            ("port", JsonValue::Number(f64::from(port))),
        ],
    );
    Ok(listener)
}

async fn conn(server: Arc<Server>, stream: TcpStream, peer: SocketAddr) {
    let svc = service_fn(move |req| respond(Arc::clone(&server), req, peer));
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), svc)
        .await;
}

pub async fn serve(listener: TcpListener, server: Arc<Server>, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return,
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                tokio::spawn(conn(Arc::clone(&server), stream, peer));
            }
        }
    }
}
