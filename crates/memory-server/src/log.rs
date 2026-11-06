use std::sync::Mutex;

use memory_core::js_json::JsonValue;
use memory_service::log_scrub::scrub_text;

pub type Sink = fn(&str);

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

static RING: Mutex<Vec<JsonValue>> = Mutex::new(Vec::new());

const RING_MAX: usize = 50;

pub fn recent_problems() -> JsonValue {
    let g = match RING.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    JsonValue::Array(g.iter().rev().cloned().collect())
}

pub fn reset_problems() {
    match RING.lock() {
        Ok(mut g) => g.clear(),
        Err(p) => p.into_inner().clear(),
    }
}

pub fn set_sink(sink: Option<Sink>) {
    match SINK.lock() {
        Ok(mut g) => *g = sink,
        Err(p) => *p.into_inner() = sink,
    }
}

fn emit(level: &str, msg: &str, fields: &[(&str, JsonValue)]) {
    let mut entries = vec![
        (
            "ts".to_owned(),
            JsonValue::String(memory_core::iso_instant(now_ms()).unwrap_or_default()),
        ),
        ("level".to_owned(), JsonValue::String(level.to_owned())),
        ("msg".to_owned(), JsonValue::String(scrub_text(msg))),
    ];
    for (k, v) in fields {
        let v = match v {
            JsonValue::String(s) => JsonValue::String(scrub_text(s)),
            other => other.clone(),
        };
        entries.push(((*k).to_owned(), v));
    }
    if level != "info" {
        let fields_only: Vec<(String, JsonValue)> = entries.iter().skip(3).cloned().collect();
        let item = JsonValue::Object(vec![
            ("at".to_owned(), entries[0].1.clone()),
            ("level".to_owned(), entries[1].1.clone()),
            ("message".to_owned(), entries[2].1.clone()),
            ("fields".to_owned(), JsonValue::Object(fields_only)),
        ]);
        let mut g = match RING.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.push(item);
        if g.len() > RING_MAX {
            g.remove(0);
        }
    }
    let line = JsonValue::Object(entries).to_json_string();
    let sink = match SINK.lock() {
        Ok(g) => *g,
        Err(p) => *p.into_inner(),
    };
    match sink {
        Some(f) => f(&line),
        None => eprintln!("{line}"),
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub fn info(msg: &str, fields: &[(&str, JsonValue)]) {
    emit("info", msg, fields);
}

pub fn warn(msg: &str, fields: &[(&str, JsonValue)]) {
    emit("warn", msg, fields);
}

pub fn error(msg: &str, fields: &[(&str, JsonValue)]) {
    emit("error", msg, fields);
}
