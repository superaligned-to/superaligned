use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::core::log;
use crate::core::scrub::scrub_text;

use super::metrics::Metrics;

pub const DEFAULT_QUEUE_CAPACITY: usize = 2048;
pub const DEFAULT_MAX_BATCH_SIZE: usize = 128;
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
pub const DEFAULT_EXPORT_TIMEOUT: Duration = Duration::from_secs(5);
const WARN_THROTTLE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Internal = 1,
    Server = 2,
    Client = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanStatus {
    Unset = 0,
    Ok = 1,
    Error = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl AttrValue {
    fn to_otlp_json(&self) -> Value {
        match self {
            Self::Str(s) => json!({ "stringValue": scrub_text(s) }),
            Self::Int(n) => json!({ "intValue": n.to_string() }),
            Self::Float(v) => {
                if v.is_finite() {
                    json!({ "doubleValue": v })
                } else {
                    json!({ "doubleValue": 0.0 })
                }
            }
            Self::Bool(b) => json!({ "boolValue": b }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpanRecord {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: SpanKind,
    pub start_ns: u64,
    pub end_ns: u64,
    pub attributes: Vec<(String, AttrValue)>,
    pub status: SpanStatus,
    pub status_message: Option<String>,
}

impl SpanRecord {
    fn to_otlp_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("traceId".to_owned(), Value::String(self.trace_id.clone()));
        obj.insert("spanId".to_owned(), Value::String(self.span_id.clone()));
        if let Some(parent) = &self.parent_span_id
            && !parent.is_empty()
        {
            obj.insert("parentSpanId".to_owned(), Value::String(parent.clone()));
        }
        obj.insert("name".to_owned(), Value::String(scrub_text(&self.name)));
        obj.insert("kind".to_owned(), Value::from(self.kind as u8));
        obj.insert(
            "startTimeUnixNano".to_owned(),
            Value::String(self.start_ns.to_string()),
        );
        obj.insert(
            "endTimeUnixNano".to_owned(),
            Value::String(self.end_ns.max(self.start_ns).to_string()),
        );
        if !self.attributes.is_empty() {
            let attrs: Vec<Value> = self
                .attributes
                .iter()
                .map(|(k, v)| json!({ "key": k, "value": v.to_otlp_json() }))
                .collect();
            obj.insert("attributes".to_owned(), Value::Array(attrs));
        }
        let mut status = Map::new();
        status.insert("code".to_owned(), Value::from(self.status as u8));
        if let Some(msg) = &self.status_message
            && !msg.is_empty()
        {
            status.insert("message".to_owned(), Value::String(scrub_text(msg)));
        }
        obj.insert("status".to_owned(), Value::Object(status));
        Value::Object(obj)
    }
}

#[must_use]
pub fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[must_use]
pub fn parse_key_value_pairs(raw: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for part in raw.split(',') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let value = percent_decode(v.trim());
        pairs.push((key.to_owned(), value));
    }
    pairs
}

pub fn validate_otlp_url(raw: &str, label: &str) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| format!("{label} must be a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!("{label} must be an http or https URL with a host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} must not contain embedded credentials"));
    }
    if parsed.fragment().is_some() {
        return Err(format!("{label} must not contain a URL fragment"));
    }
    Ok(parsed)
}

pub fn resolve_otlp_traces_endpoint(
    traces_endpoint: Option<&str>,
    base_endpoint: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(raw) = traces_endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = validate_otlp_url(raw, "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")?;
        return Ok(Some(parsed.to_string()));
    }
    let Some(raw) = base_endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut parsed = validate_otlp_url(raw, "OTEL_EXPORTER_OTLP_ENDPOINT")?;
    let path = parsed.path().trim_end_matches('/');
    if !path.ends_with("/v1/traces") {
        let joined = if path.is_empty() {
            "/v1/traces".to_owned()
        } else {
            format!("{path}/v1/traces")
        };
        parsed.set_path(&joined);
    }
    Ok(Some(parsed.to_string()))
}

#[derive(Clone)]
pub struct OtlpConfig {
    pub endpoint: String,
    pub headers: Vec<(String, String)>,
    pub service_name: String,
    pub service_version: String,
    pub resource_attributes: Vec<(String, String)>,
    pub flush_interval: Duration,
    pub max_batch_size: usize,
    pub export_timeout: Duration,
}

impl fmt::Debug for OtlpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtlpConfig")
            .field("endpoint", &self.endpoint)
            .field("headers_count", &self.headers.len())
            .field("service_name", &self.service_name)
            .field("service_version", &self.service_version)
            .field("resource_attributes", &self.resource_attributes)
            .field("flush_interval", &self.flush_interval)
            .field("max_batch_size", &self.max_batch_size)
            .field("export_timeout", &self.export_timeout)
            .finish()
    }
}

fn otlp_tls_config() -> Result<rustls::ClientConfig, String> {
    static CONFIG: OnceLock<Result<rustls::ClientConfig, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let mut roots = rustls::RootCertStore::empty();
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = roots.add(cert);
            }
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("otlp tls config error: {e}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(cfg)
        })
        .clone()
}

fn build_resource_attributes(cfg: &OtlpConfig) -> Vec<Value> {
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut has_service_name = false;
    let mut has_service_version = false;
    for (k, v) in &cfg.resource_attributes {
        if k == "service.name" {
            has_service_name = true;
        }
        if k == "service.version" {
            has_service_version = true;
        }
        attrs.push((k.clone(), v.clone()));
    }
    if !has_service_name {
        attrs.push(("service.name".to_owned(), cfg.service_name.clone()));
    }
    if !has_service_version {
        attrs.push(("service.version".to_owned(), cfg.service_version.clone()));
    }
    attrs
        .into_iter()
        .map(|(k, v)| json!({ "key": k, "value": { "stringValue": scrub_text(&v) } }))
        .collect()
}

fn build_payload(resource_attrs: &[Value], scope_version: &str, batch: &[SpanRecord]) -> Value {
    let spans: Vec<Value> = batch.iter().map(SpanRecord::to_otlp_json).collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": resource_attrs,
            },
            "scopeSpans": [{
                "scope": {
                    "name": "superaligned",
                    "version": scope_version,
                },
                "spans": spans,
            }],
        }],
    })
}

enum Command {
    Span(SpanRecord),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct OtlpExporter {
    tx: mpsc::Sender<Command>,
    metrics: Arc<Metrics>,
}

impl OtlpExporter {
    pub fn start(cfg: OtlpConfig, metrics: Arc<Metrics>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .tls_backend_preconfigured(otlp_tls_config()?)
            .timeout(cfg.export_timeout)
            .build()
            .map_err(|e| format!("failed to build otlp http client: {e}"))?;
        let (tx, rx) = mpsc::channel(DEFAULT_QUEUE_CAPACITY);
        let worker_metrics = Arc::clone(&metrics);
        tokio::spawn(run_exporter(cfg, http, rx, worker_metrics));
        Ok(Self { tx, metrics })
    }

    pub fn record(&self, span: SpanRecord) {
        if self.tx.try_send(Command::Span(span)).is_err() {
            self.metrics.inc_otel_dropped(1);
        }
    }

    pub async fn flush(&self, timeout: Duration) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.tx.send(Command::Flush(done_tx)).await.is_ok() {
            let _ = tokio::time::timeout(timeout, done_rx).await;
        }
    }

    pub async fn shutdown(&self, timeout: Duration) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.tx.send(Command::Shutdown(done_tx)).await.is_ok() {
            let _ = tokio::time::timeout(timeout, done_rx).await;
        }
    }
}

async fn send_batch(
    cfg: &OtlpConfig,
    http: &reqwest::Client,
    resource_attrs: &[Value],
    batch: &mut Vec<SpanRecord>,
    metrics: &Metrics,
    last_warn: &mut Option<Instant>,
) {
    if batch.is_empty() {
        return;
    }
    let count = batch.len() as u64;
    let payload = build_payload(resource_attrs, &cfg.service_version, batch);
    batch.clear();

    let mut req = http
        .post(&cfg.endpoint)
        .header("content-type", "application/json");
    for (k, v) in &cfg.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    match req.json(&payload).send().await {
        Ok(resp) if resp.status().is_success() => {
            metrics.inc_otel_exported(count);
        }
        Ok(resp) => {
            metrics.inc_otel_dropped(count);
            warn_throttled(
                last_warn,
                &format!("otlp trace export returned HTTP {}", resp.status().as_u16()),
            );
        }
        Err(err) => {
            metrics.inc_otel_dropped(count);
            warn_throttled(
                last_warn,
                &format!("otlp trace export failed: {}", scrub_text(&err.to_string())),
            );
        }
    }
}

fn warn_throttled(last_warn: &mut Option<Instant>, detail: &str) {
    let now = Instant::now();
    if last_warn.is_some_and(|prev| now.duration_since(prev) < WARN_THROTTLE) {
        return;
    }
    *last_warn = Some(now);
    log::warn(
        "telemetry",
        "otlp export failed",
        &[("detail", Value::String(detail.to_owned()))],
    );
}

async fn run_exporter(
    cfg: OtlpConfig,
    http: reqwest::Client,
    mut rx: mpsc::Receiver<Command>,
    metrics: Arc<Metrics>,
) {
    let resource_attrs = build_resource_attributes(&cfg);
    let max_batch = cfg.max_batch_size.max(1);
    let interval = cfg.flush_interval.max(Duration::from_millis(50));
    let mut batch: Vec<SpanRecord> = Vec::with_capacity(max_batch);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_warn: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(Command::Span(span)) => {
                        batch.push(span);
                        if batch.len() >= max_batch {
                            send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
                        }
                    }
                    Some(Command::Flush(done)) => {
                        send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
                        let _ = done.send(());
                    }
                    Some(Command::Shutdown(done)) => {
                        while let Ok(Command::Span(span)) = rx.try_recv() {
                            batch.push(span);
                            if batch.len() >= max_batch {
                                send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
                            }
                        }
                        send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
                        let _ = done.send(());
                        break;
                    }
                    None => {
                        send_batch(&cfg, &http, &resource_attrs, &mut batch, &metrics, &mut last_warn).await;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    #[test]
    fn resolves_and_validates_otlp_endpoints() {
        assert_eq!(
            resolve_otlp_traces_endpoint(None, Some("http://127.0.0.1:4318")),
            Ok(Some("http://127.0.0.1:4318/v1/traces".to_owned()))
        );
        assert_eq!(
            resolve_otlp_traces_endpoint(None, Some("http://collector:4318/otlp/")),
            Ok(Some("http://collector:4318/otlp/v1/traces".to_owned()))
        );
        assert_eq!(
            resolve_otlp_traces_endpoint(
                Some("https://otlp.example.com/custom/traces"),
                Some("http://127.0.0.1:4318")
            ),
            Ok(Some("https://otlp.example.com/custom/traces".to_owned()))
        );
        assert!(resolve_otlp_traces_endpoint(None, Some("ftp://collector:4318")).is_err());
        assert!(
            resolve_otlp_traces_endpoint(
                None,
                Some(concat!("https://user", ":", "pass@collector:4318"))
            )
            .is_err()
        );
    }

    #[test]
    fn parses_percent_encoded_otlp_headers() {
        let parsed =
            parse_key_value_pairs("authorization=Bearer%20tok_123, x-tenant = acme%2Fprod");
        assert_eq!(
            parsed,
            vec![
                ("authorization".to_owned(), "Bearer tok_123".to_owned()),
                ("x-tenant".to_owned(), "acme/prod".to_owned()),
            ]
        );
    }

    #[test]
    fn span_json_scrubs_secrets_and_encodes_otlp_types() {
        let span = SpanRecord {
            trace_id: "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
            span_id: "00f067aa0ba902b7".to_owned(),
            parent_span_id: None,
            name: "POST /v1/recalls".to_owned(),
            kind: SpanKind::Server,
            start_ns: 1_000,
            end_ns: 2_500,
            attributes: vec![
                (
                    "detail".to_owned(),
                    AttrValue::Str("secret sk-abcdefghijklmnopqrstuvwx".to_owned()),
                ),
                ("http.response.status_code".to_owned(), AttrValue::Int(200)),
                ("ok".to_owned(), AttrValue::Bool(true)),
            ],
            status: SpanStatus::Ok,
            status_message: None,
        };
        let doc = span.to_otlp_json();
        let text = doc.to_string();
        assert!(!text.contains("sk-abcdefghijklmnopqrstuvwx"), "{text}");
        assert_eq!(doc["startTimeUnixNano"], "1000");
        assert_eq!(doc["endTimeUnixNano"], "2500");
        assert_eq!(doc["kind"], 2);
        assert_eq!(doc["attributes"][1]["value"]["intValue"], "200");
        assert!(doc.get("parentSpanId").is_none());
    }

    #[tokio::test]
    async fn exporter_batches_sends_custom_headers_and_flushes_on_shutdown() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        let captured: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let store = Arc::clone(&captured);

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let store = Arc::clone(&store);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0_u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0_usize;
                    while let Ok(n) = stream.read(&mut chunk).await {
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none()
                            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                            header_end = Some(pos + 4);
                        }
                        if let Some(end) = header_end
                            && buf.len() >= end + content_len
                        {
                            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                            let body = &buf[end..end + content_len];
                            if let Ok(json_body) = serde_json::from_slice::<Value>(body) {
                                store
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .push((head, json_body));
                            }
                            let _ = stream
                                .write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                                )
                                .await;
                            break;
                        }
                    }
                });
            }
        });

        let metrics = Arc::new(Metrics::new());
        let exporter = OtlpExporter::start(
            OtlpConfig {
                endpoint: format!("http://{addr}/v1/traces"),
                headers: vec![("x-otlp-token".to_owned(), "tok-secret-header".to_owned())],
                service_name: "superaligned-test".to_owned(),
                service_version: "0.0.0-test".to_owned(),
                resource_attributes: vec![("deployment.environment".to_owned(), "ci".to_owned())],
                flush_interval: Duration::from_secs(60),
                max_batch_size: 16,
                export_timeout: Duration::from_secs(2),
            },
            Arc::clone(&metrics),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        exporter.record(SpanRecord {
            trace_id: "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
            span_id: "00f067aa0ba902b7".to_owned(),
            parent_span_id: None,
            name: "GET /v1/health".to_owned(),
            kind: SpanKind::Server,
            start_ns: 10,
            end_ns: 20,
            attributes: vec![(
                "http.request.method".to_owned(),
                AttrValue::Str("GET".to_owned()),
            )],
            status: SpanStatus::Ok,
            status_message: None,
        });
        exporter.shutdown(Duration::from_secs(3)).await;

        let got = captured.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(got.len(), 1);
        assert!(
            got[0]
                .0
                .to_ascii_lowercase()
                .contains("x-otlp-token: tok-secret-header"),
            "{}",
            got[0].0
        );
        let spans = &got[0].1["resourceSpans"][0]["scopeSpans"][0]["spans"];
        assert_eq!(spans.as_array().map(Vec::len), Some(1));
        assert_eq!(spans[0]["name"], "GET /v1/health");
        assert!(
            metrics
                .render()
                .contains("superaligned_otel_spans_exported_total 1\n")
        );
    }
}
