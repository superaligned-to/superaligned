use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Counter,
    Gauge,
    Histogram,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }
}

struct Family {
    name: &'static str,
    kind: Kind,
    help: &'static str,
}

const fn fam(name: &'static str, kind: Kind, help: &'static str) -> Family {
    Family { name, kind, help }
}

const FAMILIES: [Family; 20] = [
    fam("bfm_build_info", Kind::Gauge, "Build version, always 1."),
    fam(
        "bfm_http_requests_total",
        Kind::Counter,
        "HTTP requests by route template and status.",
    ),
    fam(
        "bfm_http_request_duration_seconds",
        Kind::Histogram,
        "HTTP request duration by route template.",
    ),
    fam(
        "bfm_pg_pool_wait_seconds",
        Kind::Histogram,
        "Time spent waiting for a PostgreSQL pool connection.",
    ),
    fam(
        "bfm_pg_pool_connections_in_use",
        Kind::Gauge,
        "PostgreSQL pool connections currently checked out.",
    ),
    fam(
        "bfm_llm_request_duration_seconds",
        Kind::Histogram,
        "LLM completion duration by tier.",
    ),
    fam(
        "bfm_llm_errors_total",
        Kind::Counter,
        "Failed LLM completions by tier.",
    ),
    fam(
        "bfm_llm_tokens_total",
        Kind::Counter,
        "LLM tokens by tier and direction.",
    ),
    fam(
        "bfm_embedding_cache_hits_total",
        Kind::Counter,
        "Embedding cache hits.",
    ),
    fam(
        "bfm_embedding_cache_misses_total",
        Kind::Counter,
        "Embedding cache misses.",
    ),
    fam(
        "bfm_embedding_duration_seconds",
        Kind::Histogram,
        "Embedding provider call duration.",
    ),
    fam(
        "bfm_embedding_errors_total",
        Kind::Counter,
        "Failed embedding provider calls.",
    ),
    fam(
        "bfm_recall_duration_seconds",
        Kind::Histogram,
        "Recall duration.",
    ),
    fam(
        "bfm_recall_abstained_total",
        Kind::Counter,
        "Recalls that abstained.",
    ),
    fam(
        "bfm_recall_packed_tokens_total",
        Kind::Counter,
        "Tokens packed into recall results.",
    ),
    fam(
        "bfm_projection_builds_total",
        Kind::Counter,
        "Projection builds by graph and kind.",
    ),
    fam(
        "bfm_projection_build_duration_seconds",
        Kind::Histogram,
        "Projection build duration by graph and kind.",
    ),
    fam("bfm_memories", Kind::Gauge, "Memories stored by graph."),
    fam(
        "bfm_ingest_retries_total",
        Kind::Counter,
        "Ingest turns scheduled for retry.",
    ),
    fam(
        "bfm_ingest_failures_total",
        Kind::Counter,
        "Ingest turns that failed permanently.",
    ),
];

const EXTRA: [Family; 2] = [
    fam(
        "bfm_ingest_queue_depth",
        Kind::Gauge,
        "Ingest turns waiting in the queue.",
    ),
    fam(
        "bfm_ingest_queue_oldest_queued_age_seconds",
        Kind::Gauge,
        "Age of the oldest queued ingest turn.",
    ),
];

const BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

enum Val {
    Num(f64),
    Hist {
        counts: [u64; BUCKETS.len()],
        sum: f64,
        count: u64,
    },
}

type Key = (&'static str, String);

static REG: LazyLock<Mutex<BTreeMap<Key, Val>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn family(name: &str) -> Option<&'static Family> {
    FAMILIES.iter().chain(EXTRA.iter()).find(|f| f.name == name)
}

fn escape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn labels_of(labels: &[(&str, &str)]) -> String {
    labels
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
        .collect::<Vec<_>>()
        .join(",")
}

fn has_label(labels: &str, target: &str) -> bool {
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in labels.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                if &labels[start..idx] == target {
                    return true;
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    &labels[start..] == target
}

/// Removes all metric series whose labels include `graph="<graph>"`.
pub fn remove_graph(graph: &str) {
    let Ok(mut reg) = REG.lock() else { return };
    let target = format!("graph=\"{}\"", escape(graph));
    reg.retain(|(_, labels), _| !has_label(labels, &target));
}

fn with_reg(name: &str, labels: &[(&str, &str)], f: impl FnOnce(Option<&mut Val>) -> Option<Val>) {
    let Some(fm) = family(name) else { return };
    let Ok(mut reg) = REG.lock() else { return };
    let key = (fm.name, labels_of(labels));
    let cur = reg.get_mut(&key);
    if let Some(v) = f(cur) {
        reg.insert(key, v);
    }
}

pub fn add(name: &str, labels: &[(&str, &str)], n: f64) {
    with_reg(name, labels, |cur| match cur {
        Some(Val::Num(x)) => {
            *x += n;
            None
        }
        _ => Some(Val::Num(n)),
    });
}

pub fn set(name: &str, labels: &[(&str, &str)], n: f64) {
    with_reg(name, labels, |_| Some(Val::Num(n)));
}

pub fn observe(name: &str, labels: &[(&str, &str)], secs: f64) {
    with_reg(name, labels, |cur| {
        let mut counts = [0; BUCKETS.len()];
        for (i, le) in BUCKETS.iter().enumerate() {
            counts[i] = u64::from(secs <= *le);
        }
        match cur {
            Some(Val::Hist {
                counts: c,
                sum,
                count,
            }) => {
                for (a, b) in c.iter_mut().zip(counts) {
                    *a += b;
                }
                *sum += secs;
                *count += 1;
                None
            }
            _ => Some(Val::Hist {
                counts,
                sum: secs,
                count: 1,
            }),
        }
    });
}

fn series(name: &str, labels: &str, extra: Option<&str>) -> String {
    let all = match (labels.is_empty(), extra) {
        (true, None) => return name.to_owned(),
        (true, Some(e)) => e.to_owned(),
        (false, None) => labels.to_owned(),
        (false, Some(e)) => format!("{labels},{e}"),
    };
    format!("{name}{{{all}}}")
}

#[must_use]
pub fn render() -> String {
    set(
        "bfm_build_info",
        &[("version", env!("CARGO_PKG_VERSION"))],
        1.0,
    );
    let Ok(reg) = REG.lock() else {
        return String::new();
    };
    let mut out = String::new();
    for fm in FAMILIES.iter().chain(EXTRA.iter()) {
        let mut head = false;
        for ((name, labels), val) in reg.iter().filter(|((n, _), _)| *n == fm.name) {
            if !head {
                head = true;
                let _ = writeln!(out, "# HELP {} {}", fm.name, fm.help);
                let _ = writeln!(out, "# TYPE {} {}", fm.name, fm.kind.as_str());
            }
            match val {
                Val::Num(x) => {
                    let _ = writeln!(out, "{} {x}", series(name, labels, None));
                }
                Val::Hist { counts, sum, count } => {
                    let bucket = format!("{name}_bucket");
                    for (le, c) in BUCKETS.iter().zip(counts) {
                        let le = format!("le=\"{le}\"");
                        let _ = writeln!(out, "{} {c}", series(&bucket, labels, Some(&le)));
                    }
                    let _ = writeln!(
                        out,
                        "{} {count}",
                        series(&bucket, labels, Some("le=\"+Inf\""))
                    );
                    let _ = writeln!(
                        out,
                        "{} {sum}",
                        series(&format!("{name}_sum"), labels, None)
                    );
                    let _ = writeln!(
                        out,
                        "{} {count}",
                        series(&format!("{name}_count"), labels, None)
                    );
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    type Err = Box<dyn std::error::Error>;

    fn valid_name(s: &str) -> bool {
        let mut c = s.chars();
        c.next()
            .is_some_and(|x| x.is_ascii_alphabetic() || x == '_' || x == ':')
            && c.all(|x| x.is_ascii_alphanumeric() || x == '_' || x == ':')
    }

    fn parse_labels(s: &str) -> Result<Vec<(String, String)>, Err> {
        let mut out = Vec::new();
        let mut rest = s;
        while !rest.is_empty() {
            let (k, r) = rest.split_once("=\"").ok_or("label without value")?;
            if !valid_name(k) || k.contains(':') {
                return Err(format!("bad label name {k}").into());
            }
            let mut val = String::new();
            let mut it = r.char_indices();
            let end = loop {
                let (i, c) = it.next().ok_or("unterminated label value")?;
                match c {
                    '\\' => match it.next().ok_or("dangling escape")?.1 {
                        '\\' => val.push('\\'),
                        '"' => val.push('"'),
                        'n' => val.push('\n'),
                        o => return Err(format!("bad escape {o}").into()),
                    },
                    '"' => break i,
                    '\n' => return Err("raw newline in label".into()),
                    c => val.push(c),
                }
            };
            out.push((k.to_owned(), val));
            rest = &r[end + 1..];
            rest = rest.strip_prefix(',').unwrap_or(rest);
        }
        Ok(out)
    }

    type Sample = (String, Vec<(String, String)>, f64);

    fn parse(text: &str) -> Result<(HashMap<String, String>, Vec<Sample>), Err> {
        let mut types: HashMap<String, String> = HashMap::new();
        let mut samples = Vec::new();
        for line in text.lines() {
            if let Some(r) = line.strip_prefix("# TYPE ") {
                let (n, k) = r.split_once(' ').ok_or("bad TYPE")?;
                assert!(valid_name(n), "{n}");
                assert!(["counter", "gauge", "histogram"].contains(&k), "{k}");
                types.insert(n.to_owned(), k.to_owned());
                continue;
            }
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let (head, val) = line.rsplit_once(' ').ok_or("no value")?;
            let val: f64 = val.parse()?;
            let (name, labels) = match head.split_once('{') {
                Some((n, l)) => (n, parse_labels(l.strip_suffix('}').ok_or("no }")?)?),
                None => (head, Vec::new()),
            };
            assert!(valid_name(name), "{name}");
            let base = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|s| {
                    name.strip_suffix(s)
                        .filter(|b| types.get(*b).is_some_and(|k| k == "histogram"))
                })
                .unwrap_or(name);
            assert!(types.contains_key(base), "sample {name} before TYPE");
            samples.push((name.to_owned(), labels, val));
        }
        Ok((types, samples))
    }

    #[test]
    fn render_parses_and_histograms_are_cumulative() -> Result<(), Err> {
        add(
            "bfm_http_requests_total",
            &[("route", "GET /t"), ("status", "200")],
            2.0,
        );
        add("bfm_llm_errors_total", &[("tier", "a\"b\\c\nd")], 1.0);
        set("bfm_memories", &[("graph", "default")], 3.0);
        set("bfm_ingest_queue_depth", &[], 4.0);
        for s in [0.001, 0.2, 0.2, 7.0, 100.0] {
            observe(
                "bfm_http_request_duration_seconds",
                &[("route", "GET /t")],
                s,
            );
        }
        observe("bfm_pg_pool_wait_seconds", &[], 0.01);
        let text = render();
        let (types, samples) = parse(&text)?;
        assert!(samples.iter().any(|(n, _, _)| n == "bfm_build_info"));
        assert_eq!(types["bfm_http_request_duration_seconds"], "histogram");
        assert!(text.contains("tier=\"a\\\"b\\\\c\\nd\""), "{text}");
        let b: Vec<&Sample> = samples
            .iter()
            .filter(|(n, l, _)| {
                n == "bfm_http_request_duration_seconds_bucket"
                    && l.iter().any(|(k, v)| k == "route" && v == "GET /t")
            })
            .collect();
        assert!(b.len() > 2);
        assert!(b.windows(2).all(|w| w[0].2 <= w[1].2));
        let last = b.last().ok_or("no buckets")?;
        assert_eq!(last.1.last().map(|(_, v)| v.as_str()), Some("+Inf"));
        let count = samples
            .iter()
            .find(|(n, l, _)| {
                n == "bfm_http_request_duration_seconds_count"
                    && l.iter().any(|(_, v)| v == "GET /t")
            })
            .ok_or("no count")?;
        assert!((last.2 - count.2).abs() < f64::EPSILON);
        assert!(count.2 >= 5.0);
        Ok(())
    }

    #[test]
    fn remove_graph_drops_only_target_graph_series() {
        set("bfm_memories", &[("graph", "tenant-a")], 2.0);
        add(
            "bfm_projection_builds_total",
            &[("graph", "tenant-a"), ("kind", "full")],
            1.0,
        );
        observe(
            "bfm_projection_build_duration_seconds",
            &[("graph", "tenant-a"), ("kind", "full")],
            0.05,
        );
        set("bfm_memories", &[("graph", "tenant-a-keep")], 5.0);

        remove_graph("tenant-a");

        let text = render();
        assert!(!text.contains("graph=\"tenant-a\""), "{text}");
        assert!(text.contains("graph=\"tenant-a-keep\""), "{text}");
        remove_graph("tenant-a-keep");
    }
}
