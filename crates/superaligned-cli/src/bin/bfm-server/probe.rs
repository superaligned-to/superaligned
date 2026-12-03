use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use bfm_engine::core::compat::{Env, env_value};

const TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn port_of(env: &Env) -> u16 {
    env_value(env, "SUPERALIGNED_LISTEN_PORT")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env_value(env, "BFM_LISTEN_PORT").filter(|v| !v.trim().is_empty()))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(8787)
}

pub(crate) fn ready(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut conn) = TcpStream::connect_timeout(&addr, TIMEOUT) else {
        return false;
    };
    if conn.set_read_timeout(Some(TIMEOUT)).is_err()
        || conn.set_write_timeout(Some(TIMEOUT)).is_err()
    {
        return false;
    }
    let req = "GET /readyz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if conn.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 12];
    conn.read_exact(&mut buf).is_ok() && &buf == b"HTTP/1.1 200"
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    fn serve(status: &'static str) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let port = l.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
        thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                let mut buf = [0u8; 512];
                let _ = c.read(&mut buf);
                let res = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                let _ = c.write_all(res.as_bytes());
            }
        });
        port
    }

    #[test]
    fn a_200_listener_is_ready() {
        assert!(ready(serve("200 OK")));
    }

    #[test]
    fn a_503_listener_is_not_ready() {
        assert!(!ready(serve("503 Service Unavailable")));
    }

    #[test]
    fn a_closed_port_is_not_ready() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let port = l.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
        drop(l);
        assert!(!ready(port));
    }

    #[test]
    fn the_port_defaults_to_8787() {
        assert_eq!(port_of(&Env::new()), 8787);
        let legacy = bfm_engine::core::compat::env_of([("BFM_LISTEN_PORT", "18787")]);
        assert_eq!(port_of(&legacy), 18787);
        let primary = bfm_engine::core::compat::env_of([
            ("BFM_LISTEN_PORT", "18787"),
            ("SUPERALIGNED_LISTEN_PORT", "19787"),
        ]);
        assert_eq!(port_of(&primary), 19787);
    }
}
