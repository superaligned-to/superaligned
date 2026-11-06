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
