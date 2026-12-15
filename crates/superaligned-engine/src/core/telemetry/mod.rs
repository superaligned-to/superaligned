pub mod metrics;
pub mod otlp;
pub mod trace_context;

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use metrics::Metrics;
use otlp::{
    AttrValue, DEFAULT_EXPORT_TIMEOUT, DEFAULT_FLUSH_INTERVAL, DEFAULT_MAX_BATCH_SIZE, OtlpConfig,
    OtlpExporter, SpanKind, SpanRecord, SpanStatus, now_unix_nanos,
};
use trace_context::TraceContext;

pub const DEFAULT_ENGINE_SERVICE_NAME: &str = "superaligned-server";
pub const DEFAULT_METRICS_PORT: u16 = 9464;
pub const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct TelemetrySettings {
    pub otlp_endpoint: Option<String>,
    pub otlp_headers: Vec<(String, String)>,
    pub service_name: String,
    pub resource_attributes: Vec<(String, String)>,
    pub sample_ratio: f64,
    pub sdk_disabled: bool,
}

impl Default for TelemetrySettings {
    fn default() -> Self {
        Self {
            otlp_endpoint: None,
            otlp_headers: Vec::new(),
            service_name: DEFAULT_ENGINE_SERVICE_NAME.to_owned(),
            resource_attributes: Vec::new(),
            sample_ratio: 1.0,
            sdk_disabled: false,
        }
    }
}

pub struct Telemetry {
    metrics: Arc<Metrics>,
    exporter: Option<OtlpExporter>,
    sample_ratio: f64,
}

impl Telemetry {
    #[must_use]
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self {
            metrics: Arc::new(Metrics::new()),
            exporter: None,
            sample_ratio: 0.0,
        })
    }

    pub fn start(settings: TelemetrySettings) -> Result<Arc<Self>, String> {
        let metrics = Arc::new(Metrics::new());
        let exporter = if settings.sdk_disabled {
            None
        } else if let Some(endpoint) = settings.otlp_endpoint {
            let cfg = OtlpConfig {
                endpoint,
                headers: settings.otlp_headers,
                service_name: settings.service_name,
                service_version: env!("CARGO_PKG_VERSION").to_owned(),
                resource_attributes: settings.resource_attributes,
                flush_interval: DEFAULT_FLUSH_INTERVAL,
                max_batch_size: DEFAULT_MAX_BATCH_SIZE,
                export_timeout: DEFAULT_EXPORT_TIMEOUT,
            };
            Some(OtlpExporter::start(cfg, Arc::clone(&metrics))?)
        } else {
            None
        };
        let ratio = if exporter.is_some() {
            settings.sample_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Ok(Arc::new(Self {
            metrics,
            exporter,
            sample_ratio: ratio,
        }))
    }

    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    #[must_use]
    pub fn has_exporter(&self) -> bool {
        self.exporter.is_some()
    }

    #[must_use]
    pub fn render_metrics(&self) -> String {
        self.metrics.render()
    }

    #[must_use]
    pub fn extract_trace(
        &self,
        traceparent: Option<&str>,
        tracestate: Option<&str>,
    ) -> TraceContext {
        TraceContext::from_incoming(traceparent, tracestate, self.sample_ratio)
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
struct ActiveContext {
    telemetry: Arc<Telemetry>,
    trace: TraceContext,
}

tokio::task_local! {
    static ACTIVE: ActiveContext;
}

pub async fn scope<F, T>(telemetry: Arc<Telemetry>, trace: TraceContext, fut: F) -> T
where
    F: Future<Output = T>,
{
    ACTIVE.scope(ActiveContext { telemetry, trace }, fut).await
}

#[must_use]
pub fn current_trace() -> Option<TraceContext> {
    ACTIVE.try_with(|ctx| ctx.trace.clone()).ok()
}

#[must_use]
pub fn current_telemetry() -> Option<Arc<Telemetry>> {
    ACTIVE.try_with(|ctx| Arc::clone(&ctx.telemetry)).ok()
}

pub fn record_mcp_call(tool: &str, outcome: &'static str, duration_secs: f64) {
    let _ = ACTIVE.try_with(|ctx| {
        ctx.telemetry
            .metrics()
            .record_mcp(tool, outcome, duration_secs);
    });
}

pub fn record_recall(outcome: &'static str, duration_secs: f64, hits: Option<usize>) {
    let _ = ACTIVE.try_with(|ctx| {
        ctx.telemetry
            .metrics()
            .record_recall(outcome, duration_secs, hits);
    });
}

pub fn record_batch_op(op: &'static str, outcome: &'static str) {
    let _ = ACTIVE.try_with(|ctx| {
        ctx.telemetry.metrics().record_batch_op(op, outcome);
    });
}

pub fn record_store_query(op: &'static str, outcome: &'static str, duration_secs: f64) {
    let _ = ACTIVE.try_with(|ctx| {
        ctx.telemetry
            .metrics()
            .record_store_query(op, outcome, duration_secs);
    });
}

pub async fn in_span<F, T>(
    name: &'static str,
    kind: SpanKind,
    attrs: Vec<(String, AttrValue)>,
    fut: F,
) -> T
where
    F: Future<Output = T>,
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
    let next = ActiveContext {
        telemetry: Arc::clone(&parent.telemetry),
        trace: child.clone(),
    };
    let out = ACTIVE.scope(next, fut).await;
    let end_ns = now_unix_nanos();
    parent.telemetry.emit_span(SpanRecord {
        trace_id: child.trace_id,
        span_id: child.span_id,
        parent_span_id: child.parent_span_id,
        name: name.to_owned(),
        kind,
        start_ns,
        end_ns,
        attributes: attrs,
        status: SpanStatus::Ok,
        status_message: None,
    });
    out
}

pub async fn in_span_with_outcome<F, T, E, A>(
    name: &'static str,
    kind: SpanKind,
    initial_attrs: Vec<(String, AttrValue)>,
    extra_attrs: A,
    fut: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
    A: FnOnce(&T) -> Vec<(String, AttrValue)>,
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
    let next = ActiveContext {
        telemetry: Arc::clone(&parent.telemetry),
        trace: child.clone(),
    };
    let result = ACTIVE.scope(next, fut).await;
    let end_ns = now_unix_nanos();
    let mut attrs = initial_attrs;
    let (status, status_message) = match &result {
        Ok(val) => {
            attrs.extend(extra_attrs(val));
            (SpanStatus::Ok, None)
        }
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
    result
}

pub async fn timed_store<F, T, E>(op: &'static str, fut: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let active = ACTIVE.try_with(Clone::clone).ok();
    let Some(parent) = active else {
        return fut.await;
    };
    let started = Instant::now();
    let record_span = parent.trace.sampled && parent.telemetry.has_exporter();
    let start_ns = if record_span { now_unix_nanos() } else { 0 };
    let child = if record_span {
        Some(parent.trace.child())
    } else {
        None
    };
    let result = if let Some(ref c) = child {
        let next = ActiveContext {
            telemetry: Arc::clone(&parent.telemetry),
            trace: c.clone(),
        };
        ACTIVE.scope(next, fut).await
    } else {
        fut.await
    };
    let elapsed = started.elapsed().as_secs_f64();
    let outcome = if result.is_ok() { "ok" } else { "error" };
    parent
        .telemetry
        .metrics()
        .record_store_query(op, outcome, elapsed);
    if let Some(c) = child {
        let end_ns = now_unix_nanos();
        let (status, status_message) = match &result {
            Ok(_) => (SpanStatus::Ok, None),
            Err(err) => (SpanStatus::Error, Some(err.to_string())),
        };
        parent.telemetry.emit_span(SpanRecord {
            trace_id: c.trace_id,
            span_id: c.span_id,
            parent_span_id: c.parent_span_id,
            name: format!("postgres.{op}"),
            kind: SpanKind::Client,
            start_ns,
            end_ns,
            attributes: vec![
                (
                    "db.system".to_owned(),
                    AttrValue::Str("postgresql".to_owned()),
                ),
                ("db.operation".to_owned(), AttrValue::Str(op.to_owned())),
            ],
            status,
            status_message,
        });
    }
    result
}
