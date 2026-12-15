use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const LATENCY_BUCKETS: [f64; 12] = [
    0.002, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

const HITS_BUCKETS: [f64; 8] = [0.0, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0];

#[derive(Clone, Debug)]
struct Histogram {
    bounds: &'static [f64],
    buckets: Vec<u64>,
    sum: f64,
    count: u64,
}

impl Histogram {
    fn new(bounds: &'static [f64]) -> Self {
        Self {
            bounds,
            buckets: vec![0; bounds.len()],
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        for (idx, bound) in self.bounds.iter().enumerate() {
            if value <= *bound {
                self.buckets[idx] = self.buckets[idx].saturating_add(1);
            }
        }
        self.sum += value;
        self.count = self.count.saturating_add(1);
    }

    fn write_series(&self, out: &mut String, name: &str, labels: &[(&str, &str)]) {
        for (idx, bound) in self.bounds.iter().enumerate() {
            let mut full = Vec::with_capacity(labels.len() + 1);
            full.extend_from_slice(labels);
            let le = format_float(*bound);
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

fn format_float(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.1}")
    } else {
        format!("{v}")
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

#[must_use]
pub const fn status_class(status: u16) -> &'static str {
    match status {
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

#[must_use]
pub fn normalize_method(method: &str) -> &'static str {
    match method {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        "PATCH" => "PATCH",
        "HEAD" => "HEAD",
        "OPTIONS" => "OPTIONS",
        _ => "OTHER",
    }
}

pub struct InFlightGuard<'a> {
    counter: &'a AtomicU64,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct Metrics {
    started: Instant,
    http_in_flight: AtomicU64,
    http_requests: Mutex<BTreeMap<(&'static str, String, &'static str), u64>>,
    http_duration: Mutex<BTreeMap<String, Histogram>>,
    mcp_calls: Mutex<BTreeMap<(String, &'static str), u64>>,
    mcp_duration: Mutex<BTreeMap<String, Histogram>>,
    recall_total: Mutex<BTreeMap<&'static str, u64>>,
    recall_duration: Mutex<Histogram>,
    recall_hits: Mutex<Histogram>,
    batch_ops: Mutex<BTreeMap<(&'static str, &'static str), u64>>,
    store_queries: Mutex<BTreeMap<(&'static str, &'static str), u64>>,
    store_duration: Mutex<BTreeMap<&'static str, Histogram>>,
    otel_spans_exported: AtomicU64,
    otel_spans_dropped: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            http_in_flight: AtomicU64::new(0),
            http_requests: Mutex::new(BTreeMap::new()),
            http_duration: Mutex::new(BTreeMap::new()),
            mcp_calls: Mutex::new(BTreeMap::new()),
            mcp_duration: Mutex::new(BTreeMap::new()),
            recall_total: Mutex::new(BTreeMap::new()),
            recall_duration: Mutex::new(Histogram::new(&LATENCY_BUCKETS)),
            recall_hits: Mutex::new(Histogram::new(&HITS_BUCKETS)),
            batch_ops: Mutex::new(BTreeMap::new()),
            store_queries: Mutex::new(BTreeMap::new()),
            store_duration: Mutex::new(BTreeMap::new()),
            otel_spans_exported: AtomicU64::new(0),
            otel_spans_dropped: AtomicU64::new(0),
        }
    }

    #[must_use]
    pub fn track_in_flight(&self) -> InFlightGuard<'_> {
        self.http_in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard {
            counter: &self.http_in_flight,
        }
    }

    pub fn record_http(&self, method: &str, route: &str, status: u16, duration_secs: f64) {
        let method = normalize_method(method);
        let class = status_class(status);
        {
            let mut map = self.http_requests.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map.entry((method, route.to_owned(), class)).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        {
            let mut map = self.http_duration.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(route.to_owned())
                .or_insert_with(|| Histogram::new(&LATENCY_BUCKETS))
                .observe(duration_secs);
        }
    }

    pub fn record_mcp(&self, tool: &str, outcome: &'static str, duration_secs: f64) {
        {
            let mut map = self.mcp_calls.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map.entry((tool.to_owned(), outcome)).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        {
            let mut map = self.mcp_duration.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(tool.to_owned())
                .or_insert_with(|| Histogram::new(&LATENCY_BUCKETS))
                .observe(duration_secs);
        }
    }

    pub fn record_recall(&self, outcome: &'static str, duration_secs: f64, hits: Option<usize>) {
        {
            let mut map = self.recall_total.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map.entry(outcome).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        self.recall_duration
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .observe(duration_secs);
        if let Some(count) = hits {
            self.recall_hits
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .observe(count as f64);
        }
    }

    pub fn record_batch_op(&self, op: &'static str, outcome: &'static str) {
        let mut map = self.batch_ops.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry((op, outcome)).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    pub fn record_store_query(&self, op: &'static str, outcome: &'static str, duration_secs: f64) {
        {
            let mut map = self.store_queries.lock().unwrap_or_else(|p| p.into_inner());
            let entry = map.entry((op, outcome)).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        {
            let mut map = self
                .store_duration
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            map.entry(op)
                .or_insert_with(|| Histogram::new(&LATENCY_BUCKETS))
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
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(4096);

        write_header(
            &mut out,
            "superaligned_build_info",
            "gauge",
            "Build metadata for the Superaligned engine.",
        );
        write_metric_line(
            &mut out,
            "superaligned_build_info",
            &[("version", env!("CARGO_PKG_VERSION"))],
            1,
        );

        write_header(
            &mut out,
            "superaligned_process_uptime_seconds",
            "gauge",
            "Seconds since the Superaligned engine started.",
        );
        write_metric_float(
            &mut out,
            "superaligned_process_uptime_seconds",
            &[],
            self.started.elapsed().as_secs_f64(),
        );

        write_header(
            &mut out,
            "superaligned_http_in_flight_requests",
            "gauge",
            "Current number of in-flight HTTP requests.",
        );
        write_metric_line(
            &mut out,
            "superaligned_http_in_flight_requests",
            &[],
            self.http_in_flight.load(Ordering::Relaxed),
        );

        write_header(
            &mut out,
            "superaligned_http_requests_total",
            "counter",
            "Total HTTP requests handled by the Superaligned engine.",
        );
        {
            let map = self.http_requests.lock().unwrap_or_else(|p| p.into_inner());
            for ((method, route, class), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_http_requests_total",
                    &[
                        ("method", method),
                        ("route", route),
                        ("status_class", class),
                    ],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_http_request_duration_seconds",
            "histogram",
            "HTTP request latency in seconds.",
        );
        {
            let map = self.http_duration.lock().unwrap_or_else(|p| p.into_inner());
            for (route, hist) in map.iter() {
                hist.write_series(
                    &mut out,
                    "superaligned_http_request_duration_seconds",
                    &[("route", route)],
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_mcp_calls_total",
            "counter",
            "Total MCP tool calls handled by the Superaligned engine.",
        );
        {
            let map = self.mcp_calls.lock().unwrap_or_else(|p| p.into_inner());
            for ((tool, outcome), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_mcp_calls_total",
                    &[("tool", tool), ("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_mcp_call_duration_seconds",
            "histogram",
            "MCP tool call latency in seconds.",
        );
        {
            let map = self.mcp_duration.lock().unwrap_or_else(|p| p.into_inner());
            for (tool, hist) in map.iter() {
                hist.write_series(
                    &mut out,
                    "superaligned_mcp_call_duration_seconds",
                    &[("tool", tool)],
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_recall_total",
            "counter",
            "Total memory recall operations.",
        );
        {
            let map = self.recall_total.lock().unwrap_or_else(|p| p.into_inner());
            for (outcome, count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_recall_total",
                    &[("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_recall_duration_seconds",
            "histogram",
            "Memory recall latency in seconds.",
        );
        {
            let hist = self
                .recall_duration
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if hist.count > 0 {
                hist.write_series(&mut out, "superaligned_recall_duration_seconds", &[]);
            }
        }

        write_header(
            &mut out,
            "superaligned_recall_hits",
            "histogram",
            "Number of memories returned per recall operation.",
        );
        {
            let hist = self.recall_hits.lock().unwrap_or_else(|p| p.into_inner());
            if hist.count > 0 {
                hist.write_series(&mut out, "superaligned_recall_hits", &[]);
            }
        }

        write_header(
            &mut out,
            "superaligned_batch_ops_total",
            "counter",
            "Total graph and memory batch operations processed.",
        );
        {
            let map = self.batch_ops.lock().unwrap_or_else(|p| p.into_inner());
            for ((op, outcome), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_batch_ops_total",
                    &[("op", op), ("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_store_queries_total",
            "counter",
            "Total PostgreSQL store operations.",
        );
        {
            let map = self.store_queries.lock().unwrap_or_else(|p| p.into_inner());
            for ((op, outcome), count) in map.iter() {
                write_metric_line(
                    &mut out,
                    "superaligned_store_queries_total",
                    &[("op", op), ("outcome", outcome)],
                    *count,
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_store_query_duration_seconds",
            "histogram",
            "PostgreSQL store operation latency in seconds.",
        );
        {
            let map = self
                .store_duration
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for (op, hist) in map.iter() {
                hist.write_series(
                    &mut out,
                    "superaligned_store_query_duration_seconds",
                    &[("op", op)],
                );
            }
        }

        write_header(
            &mut out,
            "superaligned_otel_spans_exported_total",
            "counter",
            "Total OpenTelemetry spans successfully exported via OTLP.",
        );
        write_metric_line(
            &mut out,
            "superaligned_otel_spans_exported_total",
            &[],
            self.otel_spans_exported.load(Ordering::Relaxed),
        );

        write_header(
            &mut out,
            "superaligned_otel_spans_dropped_total",
            "counter",
            "Total OpenTelemetry spans dropped due to queue backpressure or export failure.",
        );
        write_metric_line(
            &mut out,
            "superaligned_otel_spans_dropped_total",
            &[],
            self.otel_spans_dropped.load(Ordering::Relaxed),
        );

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_prometheus_text_with_cumulative_buckets_and_escaping() {
        let metrics = Metrics::new();
        {
            let _guard = metrics.track_in_flight();
            assert!(
                metrics
                    .render()
                    .contains("superaligned_http_in_flight_requests 1\n")
            );
        }
        assert!(
            metrics
                .render()
                .contains("superaligned_http_in_flight_requests 0\n")
        );

        metrics.record_http("POST", "POST /v1/recalls", 200, 0.015);
        metrics.record_http("POST", "POST /v1/recalls", 200, 0.3);
        metrics.record_http("BREW", "other", 404, 0.001);
        metrics.record_mcp("recall", "ok", 0.02);
        metrics.record_recall("ok", 0.018, Some(3));
        metrics.record_batch_op("write", "ok");
        metrics.record_store_query("list_memories", "ok", 0.004);
        metrics.inc_otel_exported(5);
        metrics.inc_otel_dropped(1);

        let text = metrics.render();
        assert!(text.ends_with('\n'));
        assert!(text.contains("# TYPE superaligned_http_requests_total counter\n"));
        assert!(text.contains(
            "superaligned_http_requests_total{method=\"POST\",route=\"POST /v1/recalls\",status_class=\"2xx\"} 2\n"
        ));
        assert!(text.contains(
            "superaligned_http_requests_total{method=\"OTHER\",route=\"other\",status_class=\"4xx\"} 1\n"
        ));
        assert!(text.contains(
            "superaligned_http_request_duration_seconds_bucket{route=\"POST /v1/recalls\",le=\"0.025\"} 1\n"
        ));
        assert!(text.contains(
            "superaligned_http_request_duration_seconds_bucket{route=\"POST /v1/recalls\",le=\"0.5\"} 2\n"
        ));
        assert!(text.contains(
            "superaligned_http_request_duration_seconds_bucket{route=\"POST /v1/recalls\",le=\"+Inf\"} 2\n"
        ));
        assert!(text.contains(
            "superaligned_http_request_duration_seconds_count{route=\"POST /v1/recalls\"} 2\n"
        ));
        assert!(text.contains("superaligned_mcp_calls_total{tool=\"recall\",outcome=\"ok\"} 1\n"));
        assert!(text.contains("superaligned_recall_total{outcome=\"ok\"} 1\n"));
        assert!(text.contains("superaligned_recall_hits_bucket{le=\"4.0\"} 1\n"));
        assert!(text.contains("superaligned_batch_ops_total{op=\"write\",outcome=\"ok\"} 1\n"));
        assert!(
            text.contains(
                "superaligned_store_queries_total{op=\"list_memories\",outcome=\"ok\"} 1\n"
            )
        );
        assert!(text.contains("superaligned_otel_spans_exported_total 5\n"));
        assert!(text.contains("superaligned_otel_spans_dropped_total 1\n"));
        assert_eq!(escape_label_value("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
