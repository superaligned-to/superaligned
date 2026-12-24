pub use aclp_hooks::cloud::normalize_server_url;
use superaligned_engine::service::config::Config;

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
        "superaligned" | "superaligned.exe" | "aclp" | "aclp.exe" | "aclp-hooks" | "aclp-hooks.exe"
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

#[cfg(test)]
mod tests {
    use superaligned_engine::core::compat::Env;
    use superaligned_engine::service::config::parse_config;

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
