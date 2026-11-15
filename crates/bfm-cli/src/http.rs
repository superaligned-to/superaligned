use std::time::Duration;

use serde_json::Map;
use serde_json::Value;

pub struct FormAnswer {
    pub status: u16,
    pub ok: bool,
    pub body: Value,
}

pub fn client() -> Result<reqwest::Client, String> {
    bfm_service::tls::install_crypto_provider();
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

pub async fn read_answer(res: reqwest::Response) -> FormAnswer {
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let text = res.text().await.unwrap_or_default();
    let body = serde_json::from_str::<Value>(&text).unwrap_or(Value::Object(Map::new()));
    FormAnswer { status, ok, body }
}

pub async fn post_form(
    url: &str,
    form: &[(&str, &str)],
    timeout_ms: u64,
) -> Result<FormAnswer, String> {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().copied())
        .finish();
    let res = client()?
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .timeout(Duration::from_millis(timeout_ms))
        .send()
        .await
        .map_err(|e| failure_text(&e))?;
    Ok(read_answer(res).await)
}
