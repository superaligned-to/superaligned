use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub const DEFAULT_WORKER_SERVICE_NAME: &str = "superaligned-worker";
pub const DEFAULT_WORKER_METRICS_PORT: u16 = 9465;
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
pub const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

const QUEUE_CAPACITY: usize = 2048;
const MAX_BATCH_SIZE: usize = 128;
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(5);
const WARN_THROTTLE: Duration = Duration::from_secs(60);

const LATENCY_BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 15.0, 60.0,
];

#[derive(Clone, PartialEq)]
pub struct WorkerTelemetryConfig {
    pub metrics_address: Option<String>,
    pub otlp_endpoint: Option<String>,
    pub otlp_traces_endpoint: Option<String>,
    pub otlp_headers: Vec<(String, String)>,
    pub service_name: String,
    pub resource_attributes: Vec<(String, String)>,
    pub sample_ratio: f64,
    pub sdk_disabled: bool,
}

impl Default for WorkerTelemetryConfig {
    fn default() -> Self {
        Self {
            metrics_address: None,
            otlp_endpoint: None,
            otlp_traces_endpoint: None,
            otlp_headers: Vec::new(),
            service_name: DEFAULT_WORKER_SERVICE_NAME.to_owned(),
            resource_attributes: Vec::new(),
            sample_ratio: 1.0,
            sdk_disabled: false,
        }
    }
}

impl fmt::Debug for WorkerTelemetryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerTelemetryConfig")
            .field("metrics_address", &self.metrics_address)
            .field("otlp_endpoint", &self.otlp_endpoint)
            .field("otlp_traces_endpoint", &self.otlp_traces_endpoint)
            .field("otlp_headers_count", &self.otlp_headers.len())
            .field("service_name", &self.service_name)
            .field("resource_attributes", &self.resource_attributes)
            .field("sample_ratio", &self.sample_ratio)
            .field("sdk_disabled", &self.sdk_disabled)
            .finish()
    }
}

pub fn parse_metrics_address(raw: &str, default_port: u16) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Ok(sock);
    }
    let bare = trimmed.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, default_port));
    }
    Err(format!(
        "must be an IP address or IP:port, such as 127.0.0.1:{default_port} or 0.0.0.0:{default_port}"
    ))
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
        pairs.push((key.to_owned(), percent_decode(v.trim())));
    }
    pairs
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub sampled: bool,
    pub tracestate: Option<String>,
}

fn is_lower_hex(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_all_zero(s: &str) -> bool {
    s.bytes().all(|b| b == b'0')
}

#[must_use]
pub fn parse_traceparent(raw: &str) -> Option<(String, String, bool)> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() < 4 {
        return None;
    }
    let version = parts[0];
    if version.len() != 2 || !is_lower_hex(version) || version == "ff" {
        return None;
    }
    if version == "00" && parts.len() != 4 {
        return None;
    }
    let trace_id = parts[1];
    let parent_id = parts[2];
    let flags = parts[3];
    if trace_id.len() != 32 || !is_lower_hex(trace_id) || is_all_zero(trace_id) {
        return None;
    }
    if parent_id.len() != 16 || !is_lower_hex(parent_id) || is_all_zero(parent_id) {
        return None;
    }
    if flags.len() != 2 || !is_lower_hex(flags) {
        return None;
    }
    let flag_byte = u8::from_str_radix(flags, 16).ok()?;
    Some((
        trace_id.to_owned(),
        parent_id.to_owned(),
        (flag_byte & 0x01) != 0,
    ))
}

fn sanitize_tracestate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if trimmed.bytes().any(|b| !(0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn new_trace_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn new_span_id() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let mut out = String::with_capacity(16);
    for b in &bytes[..8] {
        let _ = write!(&mut out, "{b:02x}");
    }
    if is_all_zero(&out) {
        return "0000000000000001".to_owned();
    }
    out
}

fn should_sample(trace_id: &str, ratio: f64) -> bool {
    if !ratio.is_finite() || ratio <= 0.0 {
        return false;
    }
    if ratio >= 1.0 {
        return true;
    }
    let tail = trace_id.get(16..32).unwrap_or(trace_id);
    let Ok(val) = u64::from_str_radix(tail, 16) else {
        return false;
    };
    let threshold = (ratio * (u64::MAX as f64)).round() as u64;
    val <= threshold
}

impl TraceContext {
    #[must_use]
    pub fn from_incoming(
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        sample_ratio: f64,
    ) -> Self {
        if let Some((trace_id, parent_id, sampled)) = traceparent.and_then(parse_traceparent) {
            return Self {
                trace_id,
                span_id: new_span_id(),
                parent_span_id: Some(parent_id),
                sampled,
                tracestate: tracestate.and_then(sanitize_tracestate),
            };
        }
        let trace_id = new_trace_id();
        let sampled = should_sample(&trace_id, sample_ratio);
        Self {
            trace_id,
            span_id: new_span_id(),
            parent_span_id: None,
            sampled,
            tracestate: None,
        }
    }

    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            span_id: new_span_id(),
            parent_span_id: Some(self.span_id.clone()),
            sampled: self.sampled,
            tracestate: self.tracestate.clone(),
        }
    }

    #[must_use]
    pub fn to_traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", self.trace_id, self.span_id)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SpanKind {
    Internal = 1,
    Server = 2,
    Client = 3,
}

#[derive(Clone, Copy, Debug)]
pub enum SpanStatus {
    Ok = 1,
    Error = 2,
}

#[derive(Clone, Debug)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Bool(bool),
}

impl AttrValue {
    fn to_otlp_json(&self) -> Value {
        match self {
            Self::Str(s) => json!({ "stringValue": crate::scrub::scrub_text(s) }),
            Self::Int(n) => json!({ "intValue": n.to_string() }),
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
        obj.insert(
            "name".to_owned(),
            Value::String(crate::scrub::scrub_text(&self.name)),
        );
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
            status.insert(
                "message".to_owned(),
                Value::String(crate::scrub::scrub_text(msg)),
            );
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

#[derive(Clone, Debug)]
struct Histogram {
    buckets: Vec<u64>,
    sum: f64,
    count: u64,
}

impl Histogram {
    fn new() -> Self {
        Self {
            buckets: vec![0; LATENCY_BUCKETS.len()],
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        for (idx, bound) in LATENCY_BUCKETS.iter().enumerate() {
            if value <= *bound {
                self.buckets[idx] = self.buckets[idx].saturating_add(1);
            }
        }
        self.sum += value;
        self.count = self.count.saturating_add(1);
    }

    fn write_series(&self, out: &mut String, name: &str, labels: &[(&str, &str)]) {
        for (idx, bound) in LATENCY_BUCKETS.iter().enumerate() {
            let mut full = Vec::with_capacity(labels.len() + 1);
            full.extend_from_slice(labels);
            let le = if bound.fract() == 0.0 {
                format!("{bound:.1}")
            } else {
                format!("{bound}")
            };
            full.push(("le", le.as_str()));
            write_metric_line(out, &format!("{name}_bucket"), &full, self.buckets[idx]);
        }
        let mut inf_labels = Vec::with_capacity(labels.len() + 1);
        inf_labels.extend_from_slice(labels);
        inf_labels.push(("le", "+Inf"));
        write_metric_line(out, &format!("{name}_bucket"), &inf_labels, self.count);
        write_metric_float(out, &format!("{name}_sum"), labels, self.sum);
        write_metric_line(out, &format!("{name}_count"), labels, self.count);
    }
}

fn escape_label_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

fn write_labels(out: &mut String, labels: &[(&str, &str)]) {
    if labels.is_empty() {
        return;
    }
    out.push('{');
    for (idx, (k, v)) in labels.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_label_value(v));
        out.push('"');
    }
    out.push('}');
}

fn write_metric_line(out: &mut String, name: &str, labels: &[(&str, &str)], value: u64) {
    out.push_str(name);
    write_labels(out, labels);
    let _ = writeln!(out, " {value}");
}

fn write_metric_float(out: &mut String, name: &str, labels: &[(&str, &str)], value: f64) {
    out.push_str(name);
    write_labels(out, labels);
    let _ = writeln!(out, " {value:.6}");
}

fn write_header(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

pub struct LiveWorkerSnapshot {
    pub provider: String,
    pub spool_sessions: usize,
    pub spool_turns: usize,
    pub failed_turns: usize,
    pub curator_runs: u64,
    pub curator_delivered: u64,
    pub curator_errors: u64,
    pub curator_timeouts: u64,
}

pub struct WorkerMetrics {
    started: Instant,
    hooks_total: Mutex<BTreeMap<(String, String, &'static str), u64>>,
    hook_duration: Mutex<BTreeMap<String, Histogram>>,
    extractions_total: Mutex<BTreeMap<(String, &'static str), u64>>,
    extraction_duration: Mutex<BTreeMap<String, Histogram>>,
    otel_spans_exported: AtomicU64,
    otel_spans_dropped: AtomicU64,
}

impl Default for WorkerMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerMetrics {
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            hooks_total: Mutex::new(BTreeMap::new()),
            hook_duration: Mutex::new(BTreeMap::new()),
            extractions_total: Mutex::new(BTreeMap::new()),
            extraction_duration: Mutex::new(BTreeMap::new()),
            otel_spans_exported: AtomicU64::new(0),
            otel_spans_dropped: AtomicU64::new(0),
        }
    }

    pub fn record_hook(
        &self,
        harness: &str,
        event: &str,
        outcome: &'static str,
        duration_secs: f64,
    ) {
        {
            let mut map = self.hooks_total.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map
                .entry((harness.to_owned(), event.to_owned(), outcome))
                .or_insert(0);
            *entry = entry.saturating_add(1);
        }
        {
            let mut map = self.hook_duration.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(harness.to_owned())
                .or_insert_with(Histogram::new)
                .observe(duration_secs);
        }
    }

    pub fn record_extraction(&self, provider: &str, outcome: &'static str, duration_secs: f64) {
        {
            let mut map = self
                .extractions_total
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let entry = map.entry((provider.to_owned(), outcome)).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        {
            let mut map = self
                .extraction_duration
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            map.entry(provider.to_owned())
                .or_insert_with(Histogram::new)
                .observe(duration_secs);
        }
    }

    pub fn inc_otel_exported(&self, count: u64) {
        self.otel_spans_exported.fetch_add(count, Ordering::Relaxed);
    }

    pub fn inc_otel_dropped(&self, count: u64) {
        self.otel_spans_dropped.fetch_add(count, Ordering::Relaxed);
    }

    #[must_use]
    pub fn render(&self, live: &LiveWorkerSnapshot) -> String {
        let mut out = String::with_capacity(4096);

        write_header(
            &mut out,
            "superaligned_worker_build_info",
            "gauge",
            "Build metadata for the Superaligned worker.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_build_info",
            &[
                ("version", env!("CARGO_PKG_VERSION")),
                ("provider", live.provider.as_str()),
            ],
            1,
        );

        write_header(
            &mut out,
            "superaligned_worker_process_uptime_seconds",
            "gauge",
            "Seconds since the Superaligned worker started.",
        );
        write_metric_float(
            &mut out,
            "superaligned_worker_process_uptime_seconds",
            &[],
            self.started.elapsed().as_secs_f64(),
        );

        write_header(
            &mut out,
            "superaligned_worker_spool_sessions",
            "gauge",
            "Number of sessions currently queued in the local worker spool.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_spool_sessions",
            &[],
            live.spool_sessions as u64,
        );

        write_header(
            &mut out,
            "superaligned_worker_spool_turns",
            "gauge",
            "Number of turns currently queued in the local worker spool.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_spool_turns",
            &[],
            live.spool_turns as u64,
        );

        write_header(
            &mut out,
            "superaligned_worker_failed_turns",
            "gauge",
            "Number of turns held in the worker dead-letter failed queue.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_failed_turns",
            &[],
            live.failed_turns as u64,
        );

        write_header(
            &mut out,
            "superaligned_worker_hooks_total",
            "counter",
            "Total ACLP and native harness hook calls processed by the worker.",
        );
        {
            let map = self.hooks_total.lock().unwrap_or_else(|p| p.into_inner());
            for ((harness, event, outcome), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_worker_hooks_total",
                    &[("harness", harness), ("event", event), ("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_worker_hook_duration_seconds",
            "histogram",
            "Worker hook handling latency in seconds.",
        );
        {
            let map = self.hook_duration.lock().unwrap_or_else(|p| p.into_inner());
            for (harness, hist) in map.iter() {
                hist.write_series(
                    &mut out,
                    "superaligned_worker_hook_duration_seconds",
                    &[("harness", harness)],
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_worker_extractions_total",
            "counter",
            "Total background session extractions executed by the worker.",
        );
        {
            let map = self
                .extractions_total
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for ((provider, outcome), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_worker_extractions_total",
                    &[("provider", provider), ("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_worker_extraction_duration_seconds",
            "histogram",
            "Background session extraction latency in seconds.",
        );
        {
            let map = self
                .extraction_duration
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for (provider, hist) in map.iter() {
                hist.write_series(
                    &mut out,
                    "superaligned_worker_extraction_duration_seconds",
                    &[("provider", provider)],
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_worker_curator_runs_total",
            "counter",
            "Total async context curator runs.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_curator_runs_total",
            &[],
            live.curator_runs,
        );

        write_header(
            &mut out,
            "superaligned_worker_curator_delivered_total",
            "counter",
            "Total async context curator items delivered.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_curator_delivered_total",
            &[],
            live.curator_delivered,
        );

        write_header(
            &mut out,
            "superaligned_worker_curator_errors_total",
            "counter",
            "Total async context curator errors.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_curator_errors_total",
            &[],
            live.curator_errors,
        );

        write_header(
            &mut out,
            "superaligned_worker_curator_timeouts_total",
            "counter",
            "Total async context curator timeouts.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_curator_timeouts_total",
            &[],
            live.curator_timeouts,
        );

        write_header(
            &mut out,
            "superaligned_worker_otel_spans_exported_total",
            "counter",
            "Total OpenTelemetry spans exported by the worker.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_otel_spans_exported_total",
            &[],
            self.otel_spans_exported.load(Ordering::Relaxed),
        );

        write_header(
            &mut out,
            "superaligned_worker_otel_spans_dropped_total",
            "counter",
            "Total OpenTelemetry spans dropped by the worker.",
        );
        write_metric_line(
            &mut out,
            "superaligned_worker_otel_spans_dropped_total",
            &[],
            self.otel_spans_dropped.load(Ordering::Relaxed),
        );

        out
    }
}

enum Command {
    Span(SpanRecord),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
struct OtlpExporter {
    tx: mpsc::Sender<Command>,
    metrics: Arc<WorkerMetrics>,
}

impl OtlpExporter {
    fn start(
        endpoint: String,
        headers: Vec<(String, String)>,
        service_name: String,
        resource_attributes: Vec<(String, String)>,
        metrics: Arc<WorkerMetrics>,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .tls_backend_preconfigured(crate::tls_config())
            .timeout(EXPORT_TIMEOUT)
            .build()
            .map_err(|e| format!("build worker otlp client: {e}"))?;
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let worker_metrics = Arc::clone(&metrics);
        tokio::spawn(run_exporter(
            endpoint,
            headers,
            service_name,
            resource_attributes,
            http,
            rx,
            worker_metrics,
        ));
        Ok(Self { tx, metrics })
    }

    fn record(&self, span: SpanRecord) {
        if self.tx.try_send(Command::Span(span)).is_err() {
            self.metrics.inc_otel_dropped(1);
        }
    }

    async fn shutdown(&self, timeout: Duration) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.tx.send(Command::Shutdown(done_tx)).await.is_ok() {
            let _ = tokio::time::timeout(timeout, done_rx).await;
        }
    }
}

fn build_resource_attrs(service_name: &str, extra: &[(String, String)]) -> Vec<Value> {
    let mut attrs: Vec<(String, String)> = extra.to_vec();
    if !attrs.iter().any(|(k, _)| k == "service.name") {
        attrs.push(("service.name".to_owned(), service_name.to_owned()));
    }
    if !attrs.iter().any(|(k, _)| k == "service.version") {
        attrs.push((
            "service.version".to_owned(),
            env!("CARGO_PKG_VERSION").to_owned(),
        ));
    }
    attrs
        .into_iter()
        .map(|(k, v)| {
            json!({
                "key": k,
                "value": { "stringValue": crate::scrub::scrub_text(&v) }
            })
        })
        .collect()
}

async fn send_batch(
    endpoint: &str,
    headers: &[(String, String)],
    resource_attrs: &[Value],
    http: &reqwest::Client,
    batch: &mut Vec<SpanRecord>,
    metrics: &WorkerMetrics,
    last_warn: &mut Option<Instant>,
) {
    if batch.is_empty() {
        return;
    }
    let count = batch.len() as u64;
    let spans: Vec<Value> = batch.iter().map(SpanRecord::to_otlp_json).collect();
    batch.clear();
    let payload = json!({
        "resourceSpans": [{
            "resource": { "attributes": resource_attrs },
            "scopeSpans": [{
                "scope": {
                    "name": "superaligned-worker",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "spans": spans,
            }],
        }],
    });

    let mut req = http
        .post(endpoint)
        .header("content-type", "application/json");
    for (k, v) in headers {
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
                &format!("otlp export returned HTTP {}", resp.status().as_u16()),
            );
        }
        Err(err) => {
            metrics.inc_otel_dropped(count);
            warn_throttled(
                last_warn,
                &format!(
                    "otlp export failed: {}",
                    crate::scrub::scrub_text(&err.to_string())
                ),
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
    eprintln!("superaligned-worker: telemetry: {detail}");
}

async fn run_exporter(
    endpoint: String,
    headers: Vec<(String, String)>,
    service_name: String,
    resource_attributes: Vec<(String, String)>,
    http: reqwest::Client,
    mut rx: mpsc::Receiver<Command>,
    metrics: Arc<WorkerMetrics>,
) {
    let resource_attrs = build_resource_attrs(&service_name, &resource_attributes);
    let mut batch: Vec<SpanRecord> = Vec::with_capacity(MAX_BATCH_SIZE);
    let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_warn: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                send_batch(&endpoint, &headers, &resource_attrs, &http, &mut batch, &metrics, &mut last_warn).await;
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(Command::Span(span)) => {
                        batch.push(span);
                        if batch.len() >= MAX_BATCH_SIZE {
                            send_batch(&endpoint, &headers, &resource_attrs, &http, &mut batch, &metrics, &mut last_warn).await;
                        }
                    }
                    Some(Command::Shutdown(done)) => {
                        while let Ok(Command::Span(span)) = rx.try_recv() {
                            batch.push(span);
                            if batch.len() >= MAX_BATCH_SIZE {
                                send_batch(&endpoint, &headers, &resource_attrs, &http, &mut batch, &metrics, &mut last_warn).await;
                            }
                        }
                        send_batch(&endpoint, &headers, &resource_attrs, &http, &mut batch, &metrics, &mut last_warn).await;
                        let _ = done.send(());
                        break;
                    }
                    None => {
                        send_batch(&endpoint, &headers, &resource_attrs, &http, &mut batch, &metrics, &mut last_warn).await;
                        break;
                    }
                }
            }
        }
    }
}

pub struct WorkerTelemetry {
    metrics: Arc<WorkerMetrics>,
    exporter: Option<OtlpExporter>,
    sample_ratio: f64,
}

impl fmt::Debug for WorkerTelemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerTelemetry")
            .field("exporter_enabled", &self.exporter.is_some())
            .field("sample_ratio", &self.sample_ratio)
            .finish()
    }
}

impl WorkerTelemetry {
    #[must_use]
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self {
            metrics: Arc::new(WorkerMetrics::new()),
            exporter: None,
            sample_ratio: 0.0,
        })
    }

    pub fn start(cfg: &WorkerTelemetryConfig) -> Result<Arc<Self>, String> {
        let metrics = Arc::new(WorkerMetrics::new());
        let exporter = if cfg.sdk_disabled {
            None
        } else if let Some(endpoint) = resolve_otlp_traces_endpoint(
            cfg.otlp_traces_endpoint.as_deref(),
            cfg.otlp_endpoint.as_deref(),
        )? {
            let service_name = if cfg.service_name.trim().is_empty() {
                DEFAULT_WORKER_SERVICE_NAME.to_owned()
            } else {
                cfg.service_name.trim().to_owned()
            };
            Some(OtlpExporter::start(
                endpoint,
                cfg.otlp_headers.clone(),
                service_name,
                cfg.resource_attributes.clone(),
                Arc::clone(&metrics),
            )?)
        } else {
            None
        };
        let sample_ratio = if exporter.is_some() {
            cfg.sample_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Ok(Arc::new(Self {
            metrics,
            exporter,
            sample_ratio,
        }))
    }

    #[must_use]
    pub fn metrics(&self) -> &WorkerMetrics {
        &self.metrics
    }

    #[must_use]
    pub fn has_exporter(&self) -> bool {
        self.exporter.is_some()
    }

    #[must_use]
    pub fn extract_trace(
        &self,
        traceparent: Option<&str>,
        tracestate: Option<&str>,
    ) -> TraceContext {
        TraceContext::from_incoming(traceparent, tracestate, self.sample_ratio)
    }

    #[must_use]
    pub fn start_root_trace(&self) -> TraceContext {
        TraceContext::from_incoming(None, None, self.sample_ratio)
    }

    pub fn emit_span(&self, span: SpanRecord) {
        if let Some(exporter) = &self.exporter {
            exporter.record(span);
        }
    }

    pub async fn shutdown(&self, timeout: Duration) {
        if let Some(exporter) = &self.exporter {
            exporter.shutdown(timeout).await;
        }
    }
}

#[derive(Clone)]
struct ActiveTrace {
    telemetry: Arc<WorkerTelemetry>,
    trace: TraceContext,
}

tokio::task_local! {
    static ACTIVE: ActiveTrace;
}

pub async fn scope<F, T>(telemetry: Arc<WorkerTelemetry>, trace: TraceContext, fut: F) -> T
where
    F: Future<Output = T>,
{
    ACTIVE.scope(ActiveTrace { telemetry, trace }, fut).await
}

#[must_use]
pub fn current_traceparent() -> Option<String> {
    ACTIVE.try_with(|ctx| ctx.trace.to_traceparent()).ok()
}

pub fn attach_traceparent(client: &superaligned::Client) -> superaligned::Client {
    let Some(tp) = current_traceparent() else {
        return client.clone();
    };
    client
        .with_traceparent(tp)
        .unwrap_or_else(|_| client.clone())
}

pub async fn in_span_result<F, T, E>(
    name: &'static str,
    kind: SpanKind,
    attrs: Vec<(String, AttrValue)>,
    fut: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: fmt::Display,
{
    let active = ACTIVE.try_with(Clone::clone).ok();
    let Some(parent) = active else {
        return fut.await;
    };
    if !parent.trace.sampled || !parent.telemetry.has_exporter() {
        return fut.await;
    }
    let child = parent.trace.child();
    let start_ns = now_unix_nanos();
    let next = ActiveTrace {
        telemetry: Arc::clone(&parent.telemetry),
        trace: child.clone(),
    };
    let res = ACTIVE.scope(next, fut).await;
    let end_ns = now_unix_nanos();
    let (status, status_message) = match &res {
        Ok(_) => (SpanStatus::Ok, None),
        Err(err) => (SpanStatus::Error, Some(err.to_string())),
    };
    parent.telemetry.emit_span(SpanRecord {
        trace_id: child.trace_id,
        span_id: child.span_id,
        parent_span_id: child.parent_span_id,
        name: name.to_owned(),
        kind,
        start_ns,
        end_ns,
        attributes: attrs,
        status,
        status_message,
    });
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_metrics_address_and_renders_worker_prometheus() {
        assert_eq!(
            parse_metrics_address("127.0.0.1", DEFAULT_WORKER_METRICS_PORT).map(|s| s.to_string()),
            Ok("127.0.0.1:9465".to_owned())
        );
        assert_eq!(
            parse_metrics_address("0.0.0.0:19465", DEFAULT_WORKER_METRICS_PORT)
                .map(|s| s.to_string()),
            Ok("0.0.0.0:19465".to_owned())
        );
        assert!(parse_metrics_address("localhost", DEFAULT_WORKER_METRICS_PORT).is_err());

        let metrics = WorkerMetrics::new();
        metrics.record_hook("claude-code", "UserPromptSubmit", "ok", 0.042);
        metrics.record_extraction("passthrough", "ok", 0.015);
        let text = metrics.render(&LiveWorkerSnapshot {
            provider: "passthrough".to_owned(),
            spool_sessions: 2,
            spool_turns: 7,
            failed_turns: 1,
            curator_runs: 3,
            curator_delivered: 2,
            curator_errors: 0,
            curator_timeouts: 1,
        });
        assert!(text.contains("superaligned_worker_spool_sessions 2\n"));
        assert!(text.contains("superaligned_worker_spool_turns 7\n"));
        assert!(text.contains("superaligned_worker_failed_turns 1\n"));
        assert!(text.contains(
            "superaligned_worker_hooks_total{harness=\"claude-code\",event=\"UserPromptSubmit\",outcome=\"ok\"} 1\n"
        ));
        assert!(text.contains(
            "superaligned_worker_extractions_total{provider=\"passthrough\",outcome=\"ok\"} 1\n"
        ));
        assert!(text.contains("superaligned_worker_curator_runs_total 3\n"));
    }
}
