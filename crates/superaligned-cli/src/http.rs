pub fn client() -> Result<reqwest::Client, String> {
    bfm_engine::service::tls::install_crypto_provider();
    reqwest::Client::builder()
        .build()
        .map_err(|e| e.to_string())
}

pub fn failure_text(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "timed out".to_owned();
    }
    let mut msg = err.to_string();
    let mut src = std::error::Error::source(err);
    while let Some(s) = src {
        msg = s.to_string();
        src = s.source();
    }
    msg
}
