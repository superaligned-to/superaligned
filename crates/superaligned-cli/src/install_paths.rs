use bfm_engine::service::config::Config;
use url::Url;

pub fn hook_binary_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "superaligned".to_owned())
}

pub fn aclp_hook_binary_path() -> String {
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
