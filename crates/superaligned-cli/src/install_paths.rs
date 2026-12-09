use bfm_engine::service::config::Config;
use url::Url;

pub fn hook_binary_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "superaligned".to_owned())
}

pub fn mcp_binary_path() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "superaligned".to_owned();
    };
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if matches!(
        name.as_str(),
        "superaligned"
            | "superaligned.exe"
            | "bfm"
            | "bfm.exe"
            | "aclp"
            | "aclp.exe"
            | "aclp-hooks"
            | "aclp-hooks.exe"
    ) {
        exe.to_string_lossy().into_owned()
    } else {
        "superaligned".to_owned()
    }
}

pub fn default_url(cfg: &Config) -> String {
    let host = match cfg.listen_address.as_str() {
        "0.0.0.0" | "" => "127.0.0.1",
        "::" | "::0" => "::1",
        other => other,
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

#[cfg(test)]
mod tests {
    use bfm_engine::core::compat::Env;
    use bfm_engine::service::config::parse_config;

    use super::*;

    #[test]
    fn default_url_normalizes_wildcard_and_empty_bind_hosts() {
        let mut cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        cfg.listen_port = 8787;

        cfg.listen_address = "0.0.0.0".to_owned();
        assert_eq!(default_url(&cfg), "http://127.0.0.1:8787");

        cfg.listen_address = String::new();
        assert_eq!(default_url(&cfg), "http://127.0.0.1:8787");

        cfg.listen_address = "::".to_owned();
        assert_eq!(default_url(&cfg), "http://[::1]:8787");

        cfg.listen_address = "::0".to_owned();
        assert_eq!(default_url(&cfg), "http://[::1]:8787");

        cfg.listen_address = "127.0.0.2".to_owned();
        assert_eq!(default_url(&cfg), "http://127.0.0.2:8787");
    }
}
