use std::path::{Path, PathBuf};

use memory_service::config::Config;
use url::Url;

pub fn hook_binary_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "memory".to_owned())
}

pub fn default_url(cfg: &Config) -> String {
    let host = if cfg.listen_address == "0.0.0.0" {
        "127.0.0.1"
    } else {
        cfg.listen_address.as_str()
    };
    let bracketed = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{}:{}", bracketed, cfg.listen_port)
}

/// The loopback ACLP endpoint that pairs with `server`, when `server` is this machine.
pub fn aclp_url(server: &str, cfg: Option<&Config>) -> Option<String> {
    let url = Url::parse(server).ok()?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !local {
        return None;
    }
    let port = match cfg.and_then(Config::aclp_port) {
        Some(port) => port,
        None => url.port_or_known_default()?.checked_add(1)?,
    };
    Some(format!("http://127.0.0.1:{port}/aclp"))
}

pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw)
        .map_err(|_| format!("not a URL: {raw} (a scheme such as http:// is required)"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!("must be http or https: {raw}"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "must be an origin and path only, with no credentials, query or fragment: {raw}"
        ));
    }
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    Ok(format!("{origin}{path}"))
}

pub fn v1_resource_for(server: &str) -> String {
    format!("{server}/v1")
}

pub fn default_settings_file(home: &str) -> PathBuf {
    Path::new(home).join(".memory").join("harness.json")
}

#[cfg(test)]
mod tests {
    use memory_core::js_json::JsonValue;
    use memory_service::config::parse_config;
    use memory_service::env_compat::Env;

    use super::*;

    fn cfg(raw: &str) -> Config {
        let raw = JsonValue::from_json_str(raw).unwrap_or_else(|e| panic!("{e}"));
        parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"))
    }

    #[test]
    fn the_aclp_endpoint_follows_the_local_server_port_or_its_override() {
        assert_eq!(
            aclp_url("http://127.0.0.1:8787", None).as_deref(),
            Some("http://127.0.0.1:8788/aclp")
        );
        assert_eq!(
            aclp_url(
                "http://localhost:9000",
                Some(&cfg(r#"{"listenPort":9000}"#))
            )
            .as_deref(),
            Some("http://127.0.0.1:9001/aclp")
        );
        assert_eq!(
            aclp_url(
                "http://127.0.0.1:8787",
                Some(&cfg(r#"{"aclpListenPort":7000}"#))
            )
            .as_deref(),
            Some("http://127.0.0.1:7000/aclp")
        );
        assert_eq!(aclp_url("https://memory.example.com", None), None);
        assert_eq!(aclp_url("not a url", None), None);
    }
}
