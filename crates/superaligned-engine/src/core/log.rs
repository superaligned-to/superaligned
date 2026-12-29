use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::core::scrub::scrub_text;
use serde_json::{Map, Value};

pub type Sink = fn(&str);

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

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
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
    pub tool: Option<String>,
}

impl Scope {
    #[must_use]
    pub fn new(id: String) -> Self {
        Self {
            id,
            trace_id: None,
            span_id: None,
            tool: None,
        }
    }

    #[must_use]
    pub fn with_trace(id: String, trace_id: String, span_id: String) -> Self {
        Self {
            id,
            trace_id: Some(trace_id),
            span_id: Some(span_id),
            tool: None,
        }
    }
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

#[must_use]
pub fn request_id() -> Option<String> {
    SCOPE.with(|c| c.borrow().as_ref().map(|sc| sc.id.clone()))
}

pub fn set_tool(name: &str) {
    SCOPE.with(|c| {
        if let Some(scope) = c.borrow_mut().as_mut() {
            scope.tool = Some(name.to_owned());
        }
    });
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn set_sink(sink: Option<Sink>) {
    match SINK.lock() {
        Ok(mut g) => *g = sink,
        Err(p) => *p.into_inner() = sink,
    }
}

fn emit(level: Level, component: &str, msg: &str, fields: &[(&str, Value)]) {
    if (level as u8) > LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let mut entries = Map::new();
    entries.insert(
        "ts".to_owned(),
        Value::String(crate::core::iso_instant(now_ms()).unwrap_or_default()),
    );
    entries.insert("level".to_owned(), Value::String(level.as_str().to_owned()));
    entries.insert("component".to_owned(), Value::String(component.to_owned()));
    entries.insert("msg".to_owned(), Value::String(scrub_text(msg)));
    for (k, v) in fields {
        let v = match v {
            Value::String(s) => Value::String(scrub_text(s)),
            other => other.clone(),
        };
        entries.insert((*k).to_owned(), v);
    }
    SCOPE.with(|c| {
        let scope = c.borrow();
        let Some(sc) = scope.as_ref() else { return };
        let mut put = |key: &str, val: Option<&String>| {
            if let Some(val) = val {
                entries.insert(key.to_owned(), Value::String(val.clone()));
            }
        };
        put("request_id", Some(&sc.id));
        put("trace_id", sc.trace_id.as_ref());
        put("span_id", sc.span_id.as_ref());
        put("tool", sc.tool.as_ref());
    });
    let line = Value::Object(entries).to_string();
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

pub fn info(component: &str, msg: &str, fields: &[(&str, Value)]) {
    emit(Level::Info, component, msg, fields);
}

pub fn warn(component: &str, msg: &str, fields: &[(&str, Value)]) {
    emit(Level::Warn, component, msg, fields);
}

pub fn error(component: &str, msg: &str, fields: &[(&str, Value)]) {
    emit(Level::Error, component, msg, fields);
}

#[cfg(test)]
mod tests {
    use super::*;

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LOCK: Mutex<()> = Mutex::new(());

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
    fn level_filters_and_scrubs_lines() {
        let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_sink(Some(collect));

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
            &[("detail", Value::String("x".to_owned()))],
        );
        error("core", "shown", &[]);
        let lines = take();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("\"level\":\"error\""));

        set_level(Level::Info);
        info(
            "core",
            "token sk-abcdefghijklmnopqrstuvwx",
            &[(
                "detail",
                Value::String("sk-zyxwvutsrqponmlkjihgfed".to_owned()),
            )],
        );
        let line = take().remove(0);
        assert!(!line.contains("sk-abcdefghijklmnopqrstuvwx"));
        assert!(!line.contains("sk-zyxwvutsrqponmlkjihgfed"));

        set_sink(None);
    }

    #[test]
    fn scope_tags_lines_and_restores_on_exit() {
        let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut slot = Some(Scope::with_trace(
            "r1".to_owned(),
            "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
            "00f067aa0ba902b7".to_owned(),
        ));
        set_sink(Some(collect));
        set_level(Level::Info);
        scoped(&mut slot, || {
            info("core", "traced", &[]);
            set_tool("search");
        });
        scoped(&mut slot, || info("core", "later", &[]));
        let lines = take();
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].contains("\"tool\""), "{}", lines[0]);
        assert!(lines[1].contains("\"tool\":\"search\""), "{}", lines[1]);
        assert!(lines[0].contains("\"request_id\":\"r1\""), "{}", lines[0]);
        assert!(
            lines[0].contains("\"trace_id\":\"4bf92f3577b34da6a3ce929d0e0e4736\""),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("\"span_id\":\"00f067aa0ba902b7\""),
            "{}",
            lines[0]
        );
        set_sink(None);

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
