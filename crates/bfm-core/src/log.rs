use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::js_json::JsonValue;
use crate::log_scrub::scrub_text;

pub type Sink = fn(&str);

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

static RING: Mutex<Vec<JsonValue>> = Mutex::new(Vec::new());

const RING_MAX: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "error" => Some(Level::Error),
            "warn" => Some(Level::Warn),
            "info" => Some(Level::Info),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
        }
    }
}

pub struct Scope {
    pub id: String,
    pub namespace: Option<String>,
}

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

pub fn scoped<T>(slot: &mut Option<Scope>, f: impl FnOnce() -> T) -> T {
    struct Restore<'a>(&'a mut Option<Scope>);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            SCOPE.with(|c| std::mem::swap(&mut *c.borrow_mut(), self.0));
        }
    }
    SCOPE.with(|c| std::mem::swap(&mut *c.borrow_mut(), slot));
    let _restore = Restore(slot);
    f()
}

pub fn set_namespace(ns: &str) {
    SCOPE.with(|c| {
        if let Some(sc) = c.borrow_mut().as_mut() {
            sc.namespace = Some(ns.to_owned());
        }
    });
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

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

fn emit(level: Level, component: &str, msg: &str, fields: &[(&str, JsonValue)]) {
    let write = (level as u8) <= LEVEL.load(Ordering::Relaxed);
    if !write && level == Level::Info {
        return;
    }
    let mut entries = vec![
        (
            "ts".to_owned(),
            JsonValue::String(crate::iso_instant(now_ms()).unwrap_or_default()),
        ),
        (
            "level".to_owned(),
            JsonValue::String(level.as_str().to_owned()),
        ),
        (
            "component".to_owned(),
            JsonValue::String(component.to_owned()),
        ),
        ("msg".to_owned(), JsonValue::String(scrub_text(msg))),
    ];
    for (k, v) in fields {
        let v = match v {
            JsonValue::String(s) => JsonValue::String(scrub_text(s)),
            other => other.clone(),
        };
        entries.push(((*k).to_owned(), v));
    }
    // Pushed after the scrubbed fields: the scrubber masks 32-hex ids as tokens.
    if let Some(id) = SCOPE.with(|c| c.borrow().as_ref().map(|sc| sc.id.clone())) {
        entries.push(("request_id".to_owned(), JsonValue::String(id)));
    }
    if level != Level::Info {
        let fields_only: Vec<(String, JsonValue)> = entries.iter().skip(4).cloned().collect();
        let item = JsonValue::Object(vec![
            ("at".to_owned(), entries[0].1.clone()),
            ("level".to_owned(), entries[1].1.clone()),
            ("message".to_owned(), entries[3].1.clone()),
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
    if !write {
        return;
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

pub fn info(component: &str, msg: &str, fields: &[(&str, JsonValue)]) {
    emit(Level::Info, component, msg, fields);
}

pub fn warn(component: &str, msg: &str, fields: &[(&str, JsonValue)]) {
    emit(Level::Warn, component, msg, fields);
}

pub fn error(component: &str, msg: &str, fields: &[(&str, JsonValue)]) {
    emit(Level::Error, component, msg, fields);
}

#[cfg(test)]
mod tests {
    use super::*;

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn collect(line: &str) {
        LINES
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(line.to_owned());
    }

    fn take() -> Vec<String> {
        std::mem::take(&mut *LINES.lock().unwrap_or_else(|p| p.into_inner()))
    }

    #[test]
    fn level_filters_lines_and_the_ring_keeps_problems() {
        set_sink(Some(collect));
        reset_problems();

        set_level(Level::Info);
        info("core", "hello", &[]);
        let lines = take();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("\"level\":\"info\""));
        assert!(lines[0].contains("\"component\":\"core\""));
        assert!(lines[0].contains("\"msg\":\"hello\""));
        assert!(lines[0].contains("\"ts\":"));

        set_level(Level::Warn);
        info("core", "quiet", &[]);
        warn("core", "loud", &[]);
        assert_eq!(take().len(), 1);

        set_level(Level::Error);
        warn(
            "core",
            "hidden",
            &[("detail", JsonValue::String("x".to_owned()))],
        );
        error("core", "shown", &[]);
        let lines = take();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("\"level\":\"error\""));
        let JsonValue::Array(items) = recent_problems() else {
            panic!("problems is an array");
        };
        assert!(
            items
                .iter()
                .any(|i| i.to_json_string().contains("\"message\":\"hidden\""))
        );

        set_level(Level::Info);
        info(
            "core",
            "token sk-abcdefghijklmnopqrstuvwx",
            &[(
                "detail",
                JsonValue::String("sk-zyxwvutsrqponmlkjihgfed".to_owned()),
            )],
        );
        let line = take().remove(0);
        assert!(!line.contains("sk-abcdefghijklmnopqrstuvwx"));
        assert!(!line.contains("sk-zyxwvutsrqponmlkjihgfed"));

        set_sink(None);
        reset_problems();
    }

    #[test]
    fn scope_tags_lines_and_restores_on_exit() {
        let mut slot = Some(Scope {
            id: "r1".to_owned(),
            namespace: None,
        });
        scoped(&mut slot, || set_namespace("team"));
        assert_eq!(
            slot.as_ref().and_then(|sc| sc.namespace.as_deref()),
            Some("team")
        );
        let tagged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scoped(&mut slot, || {
                assert!(SCOPE.with(|c| c.borrow().is_some()));
                panic!("boom");
            })
        }));
        assert!(tagged.is_err());
        assert!(slot.is_some());
        assert!(SCOPE.with(|c| c.borrow().is_none()));
    }

    #[test]
    fn level_parses_only_known_names() {
        assert_eq!(Level::parse("warn"), Some(Level::Warn));
        assert_eq!(Level::parse("debug"), None);
    }
}
