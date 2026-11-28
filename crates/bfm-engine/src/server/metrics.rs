use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::core::access::{CatalogScope, token_hash};
use crate::store::postgres::Accounts;
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;

const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthVerdict {
    Allow,
    Unauthorized,
    Forbidden,
    Unavailable,
}

pub trait MetricsAuthorizer: Send + Sync {
    fn authorize<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = AuthVerdict> + Send + 'a>>;
}

/// Authorizes non-loopback `/metrics` scrapes using stored bearer tokens that
/// hold [`CatalogScope::Admin`].
pub struct AccountsMetricsAuth {
    accounts: Accounts,
}

impl AccountsMetricsAuth {
    #[must_use]
    pub fn new(accounts: Accounts) -> Self {
        Self { accounts }
    }
}

impl MetricsAuthorizer for AccountsMetricsAuth {
    fn authorize<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = AuthVerdict> + Send + 'a>> {
        Box::pin(async move {
            match self.accounts.find(&token_hash(token)).await {
                Ok(Some(caller)) => {
                    if caller.access().catalog.has(CatalogScope::Admin) {
                        AuthVerdict::Allow
                    } else {
                        AuthVerdict::Forbidden
                    }
                }
                Ok(None) => AuthVerdict::Unauthorized,
                Err(_) => AuthVerdict::Unavailable,
            }
        })
    }
}

fn bearer_token(req: &Request<Incoming>) -> Option<&str> {
    let raw = req
        .headers()
        .get(hyper::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    let shaped = scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_graphic());
    shaped.then_some(token)
}

fn empty_status(status: StatusCode) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(Bytes::new()));
    *res.status_mut() = status;
    res
}

fn unauthorized() -> Response<Full<Bytes>> {
    let mut res = empty_status(StatusCode::UNAUTHORIZED);
    res.headers_mut().insert(
        hyper::header::WWW_AUTHENTICATE,
        hyper::header::HeaderValue::from_static("Bearer"),
    );
    res
}

async fn answer<F, Fut>(
    require_auth: bool,
    auth: Option<Arc<dyn MetricsAuthorizer>>,
    scrape: Arc<F>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible>
where
    F: Fn() -> Fut,
    Fut: Future<Output = String>,
{
    if require_auth {
        let Some(token) = bearer_token(&req) else {
            return Ok(unauthorized());
        };
        let Some(auth) = auth else {
            return Ok(unauthorized());
        };
        match auth.authorize(token).await {
            AuthVerdict::Allow => {}
            AuthVerdict::Unauthorized => return Ok(unauthorized()),
            AuthVerdict::Forbidden => return Ok(empty_status(StatusCode::FORBIDDEN)),
            AuthVerdict::Unavailable => return Ok(empty_status(StatusCode::SERVICE_UNAVAILABLE)),
        }
    }
    if req.method() != Method::GET || req.uri().path() != "/metrics" {
        return Ok(empty_status(StatusCode::NOT_FOUND));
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
    auth: Option<Arc<dyn MetricsAuthorizer>>,
    scrape: F,
    shutdown: impl Future<Output = ()>,
) where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let require_auth = !listener
        .local_addr()
        .is_ok_and(|addr| addr.ip().is_loopback());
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
                let auth = auth.clone();
                let scrape = Arc::clone(&scrape);
                let mut stopped = stopped.clone();
                conns.spawn(async move {
                    let svc = service_fn(move |req| {
                        answer(require_auth, auth.clone(), Arc::clone(&scrape), req)
                    });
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

    struct StubAuth;

    impl MetricsAuthorizer for StubAuth {
        fn authorize<'a>(
            &'a self,
            token: &'a str,
        ) -> Pin<Box<dyn Future<Output = AuthVerdict> + Send + 'a>> {
            Box::pin(async move {
                match token {
                    "admin-secret" => AuthVerdict::Allow,
                    "reader-secret" => AuthVerdict::Forbidden,
                    _ => AuthVerdict::Unauthorized,
                }
            })
        }
    }

    async fn get_with_header(
        addr: std::net::SocketAddr,
        path: &str,
        header: Option<(&str, &str)>,
    ) -> Result<String, Err> {
        let mut s = TcpStream::connect(addr).await?;
        let extra = header.map_or_else(String::new, |(k, v)| format!("{k}: {v}\r\n"));
        s.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: x\r\n{extra}Connection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut out = String::new();
        s.read_to_string(&mut out).await?;
        Ok(out)
    }

    async fn get(addr: std::net::SocketAddr, path: &str) -> Result<String, Err> {
        get_with_header(addr, path, None).await
    }

    #[tokio::test]
    async fn serves_metrics_and_404s_the_rest() -> Result<(), Err> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_metrics(
            listener,
            None,
            || async { crate::core::metrics::render() },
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

    #[tokio::test]
    async fn non_loopback_bind_rejects_unauthenticated_requests() -> Result<(), Err> {
        let listener = TcpListener::bind("0.0.0.0:0").await?;
        let port = listener.local_addr()?.port();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_metrics(
            listener,
            Some(Arc::new(StubAuth)),
            || async { crate::core::metrics::render() },
            async move {
                let _ = rx.await;
            },
        ));
        let unauth = get(addr, "/metrics").await?;
        assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");
        assert!(
            unauth.to_lowercase().contains("www-authenticate: bearer"),
            "{unauth}"
        );
        let bad =
            get_with_header(addr, "/metrics", Some(("Authorization", "Bearer bogus"))).await?;
        assert!(bad.starts_with("HTTP/1.1 401"), "{bad}");
        let non_admin = get_with_header(
            addr,
            "/metrics",
            Some(("Authorization", "Bearer reader-secret")),
        )
        .await?;
        assert!(non_admin.starts_with("HTTP/1.1 403"), "{non_admin}");
        let admin = get_with_header(
            addr,
            "/metrics",
            Some(("Authorization", "Bearer admin-secret")),
        )
        .await?;
        assert!(admin.starts_with("HTTP/1.1 200"), "{admin}");
        assert!(admin.contains("# TYPE bfm_build_info gauge"), "{admin}");
        assert!(stop.send(()).is_ok());
        task.await?;

        let listener = TcpListener::bind("0.0.0.0:0").await?;
        let port = listener.local_addr()?.port();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_metrics(
            listener,
            None,
            || async { crate::core::metrics::render() },
            async move {
                let _ = rx.await;
            },
        ));
        let fail_closed = get_with_header(
            addr,
            "/metrics",
            Some(("Authorization", "Bearer admin-secret")),
        )
        .await?;
        assert!(fail_closed.starts_with("HTTP/1.1 401"), "{fail_closed}");
        assert!(stop.send(()).is_ok());
        task.await?;
        Ok(())
    }
}
