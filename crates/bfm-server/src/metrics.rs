use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;

const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

async fn answer<F, Fut>(
    scrape: Arc<F>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    if req.method() != Method::GET || req.uri().path() != "/metrics" {
        let mut res = Response::new(Full::new(Bytes::new()));
        *res.status_mut() = StatusCode::NOT_FOUND;
        return Ok(res);
    }
    let mut res = Response::new(Full::new(Bytes::from(scrape().await)));
    res.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static(CONTENT_TYPE),
    );
    Ok(res)
}

pub async fn serve_metrics<F, Fut>(
    listener: TcpListener,
    scrape: F,
    shutdown: impl Future<Output = ()>,
) where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    tokio::pin!(shutdown);
    let scrape = Arc::new(scrape);
    let (stop, stopped) = watch::channel(false);
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            _ = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let scrape = Arc::clone(&scrape);
                let mut stopped = stopped.clone();
                conns.spawn(async move {
                    let svc = service_fn(move |req| answer(Arc::clone(&scrape), req));
                    let conn = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc);
                    tokio::pin!(conn);
                    tokio::select! {
                        _ = &mut conn => {}
                        _ = stopped.changed() => {
                            conn.as_mut().graceful_shutdown();
                            let _ = conn.await;
                        }
                    }
                });
            }
        }
    }
    drop(listener);
    let _ = stop.send(true);
    while conns.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    type Err = Box<dyn std::error::Error>;

    async fn get(addr: std::net::SocketAddr, path: &str) -> Result<String, Err> {
        let mut s = TcpStream::connect(addr).await?;
        s.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await?;
        let mut out = String::new();
        s.read_to_string(&mut out).await?;
        Ok(out)
    }

    #[tokio::test]
    async fn serves_metrics_and_404s_the_rest() -> Result<(), Err> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_metrics(
            listener,
            || async { bfm_core::metrics::render() },
            async move {
                let _ = rx.await;
            },
        ));
        let ok = get(addr, "/metrics").await?;
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(
            ok.to_lowercase()
                .contains("content-type: text/plain; version=0.0.4"),
            "{ok}"
        );
        assert!(ok.contains("# TYPE bfm_build_info gauge"), "{ok}");
        assert!(ok.contains("bfm_build_info{version="), "{ok}");
        let other = get(addr, "/other").await?;
        assert!(other.starts_with("HTTP/1.1 404"), "{other}");
        assert!(stop.send(()).is_ok());
        task.await?;
        Ok(())
    }
}
