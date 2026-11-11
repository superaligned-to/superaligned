use std::collections::{HashMap, HashSet};
use std::io::BufRead;

use memory_server::aclp::{is_mutating, summary};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Prompt,
    Reply,
    Tool,
}

#[derive(Clone, Debug)]
pub struct Turn {
    pub session: String,
    pub at: String,
    pub role: &'static str,
    pub kind: Kind,
    pub content: String,
}

#[derive(Default, Debug)]
pub struct Parsed {
    pub turns: Vec<Turn>,
    pub skipped: usize,
}

#[derive(Clone, Copy)]
pub struct Want {
    pub tools: bool,
    pub replies: bool,
}

const NOISE: [&str; 5] = [
    "<command-name>",
    "<local-command",
    "<command-message>",
    "Caveat:",
    "[Request interrupted",
];

fn lines(r: impl BufRead) -> impl Iterator<Item = Value> {
    r.lines()
        .map_while(Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn strip_reminders(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<system-reminder>") {
        out.push_str(&rest[..i]);
        match rest[i..].find("</system-reminder>") {
            Some(j) => rest = &rest[i + j + "</system-reminder>".len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn clean_prompt(s: &str) -> Option<String> {
    let t = strip_reminders(s);
    let t = t.trim();
    if t.is_empty() || NOISE.iter().any(|p| t.starts_with(p)) {
        return None;
    }
    Some(t.to_owned())
}

fn blocks(content: Option<&Value>) -> Vec<&Value> {
    match content {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    }
}

fn btype(b: &Value) -> &str {
    b.get("type").and_then(Value::as_str).unwrap_or("")
}

fn btext(b: &Value) -> Option<&str> {
    b.get("text").and_then(Value::as_str)
}

pub fn claude(r: impl BufRead, want: Want) -> Parsed {
    let entries: Vec<Value> = lines(r).collect();
    let mut with_tool: HashSet<String> = HashSet::new();
    let mut failed: HashMap<String, bool> = HashMap::new();
    for e in &entries {
        let m = e.get("message");
        let id = m.and_then(|m| m.get("id")).and_then(Value::as_str);
        for b in blocks(m.and_then(|m| m.get("content"))) {
            match btype(b) {
                "tool_use" => {
                    if let Some(id) = id {
                        with_tool.insert(id.to_owned());
                    }
                }
                "tool_result" => {
                    if let Some(u) = b.get("tool_use_id").and_then(Value::as_str) {
                        failed.insert(u.to_owned(), flag(b, "is_error"));
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Parsed::default();
    let mut skipped = 0;
    for e in &entries {
        let ty = e.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != "user" && ty != "assistant" {
            continue;
        }
        let skip = [
            "isSidechain",
            "isMeta",
            "isCompactSummary",
            "isVisibleInTranscriptOnly",
        ]
        .iter()
        .any(|k| flag(e, k));
        let human = e
            .get("origin")
            .and_then(|o| o.get("kind"))
            .and_then(Value::as_str)
            .is_none_or(|k| k == "human");
        let (Some(session), Some(at)) = (
            e.get("sessionId").and_then(Value::as_str),
            e.get("timestamp").and_then(Value::as_str),
        ) else {
            continue;
        };
        if skip || (ty == "user" && !human) {
            skipped += 1;
            continue;
        }
        let m = e.get("message");
        let content = m.and_then(|m| m.get("content"));
        let mut push = |role: &'static str, kind: Kind, content: String| {
            out.turns.push(Turn {
                session: session.to_owned(),
                at: at.to_owned(),
                role,
                kind,
                content,
            });
        };
        if ty == "user" {
            let text = match content {
                Some(Value::String(s)) => Some(s.clone()),
                _ => {
                    let t: Vec<&str> = blocks(content)
                        .into_iter()
                        .filter(|b| btype(b) == "text")
                        .filter_map(|b| btext(b))
                        .collect();
                    (!t.is_empty()).then(|| t.join("\n"))
                }
            };
            match text.as_deref().and_then(clean_prompt) {
                Some(t) => push("user", Kind::Prompt, t),
                None => skipped += 1,
            }
            continue;
        }
        let id = m.and_then(|m| m.get("id")).and_then(Value::as_str);
        let step_has_tool = id.is_some_and(|i| with_tool.contains(i));
        for b in blocks(content) {
            match btype(b) {
                "text" if want.replies && !step_has_tool => {
                    if let Some(t) = btext(b).map(str::trim).filter(|t| !t.is_empty()) {
                        push("assistant", Kind::Reply, t.to_owned());
                    }
                }
                "tool_use" if want.tools => {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                    if !is_mutating(name) {
                        continue;
                    }
                    let status = b
                        .get("id")
                        .and_then(Value::as_str)
                        .and_then(|u| failed.get(u))
                        .map(|f| if *f { "failure" } else { "success" });
                    push(
                        "assistant",
                        Kind::Tool,
                        summary(name, b.get("input"), status),
                    );
                }
                _ => {}
            }
        }
    }
    out.skipped = skipped;
    out
}

pub fn codex(r: impl BufRead, fallback_session: &str, want: Want) -> Parsed {
    let mut session = fallback_session.to_owned();
    let mut out = Parsed::default();
    let mut skipped = 0;
    for e in lines(r) {
        let ty = e.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(p) = e.get("payload") else {
            continue;
        };
        if ty == "session_meta" {
            if let Some(id) = p.get("id").and_then(Value::as_str) {
                id.clone_into(&mut session);
            }
            continue;
        }
        let Some(at) = e.get("timestamp").and_then(Value::as_str) else {
            continue;
        };
        if ty != "response_item" {
            continue;
        }
        let mut push = |role: &'static str, kind: Kind, content: String| {
            out.turns.push(Turn {
                session: session.clone(),
                at: at.to_owned(),
                role,
                kind,
                content,
            });
        };
        match p.get("type").and_then(Value::as_str).unwrap_or("") {
            "message" => {
                let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                for b in blocks(p.get("content")) {
                    let Some(t) = btext(b).map(str::trim).filter(|t| !t.is_empty()) else {
                        continue;
                    };
                    match (role, btype(b)) {
                        ("user", "input_text") if !t.starts_with('<') => {
                            push("user", Kind::Prompt, t.to_owned());
                        }
                        ("assistant", "output_text") if want.replies => {
                            push("assistant", Kind::Reply, t.to_owned());
                        }
                        _ => skipped += 1,
                    }
                }
            }
            "function_call" | "custom_tool_call" if want.tools => {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                if !is_mutating(name) {
                    continue;
                }
                let args: Option<Value> = p
                    .get("arguments")
                    .and_then(Value::as_str)
                    .and_then(|a| serde_json::from_str(a).ok());
                push("assistant", Kind::Tool, summary(name, args.as_ref(), None));
            }
            _ => {}
        }
    }
    out.skipped = skipped;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const BOTH: Want = Want {
        tools: true,
        replies: true,
    };

    #[test]
    fn claude_keeps_human_prompts_only() {
        let src = [
            r#"{"type":"user","sessionId":"s","timestamp":"2026-11-10T10:00:00Z","message":{"content":"hello there"}}"#,
            r#"{"type":"user","sessionId":"s","timestamp":"2026-11-10T10:00:01Z","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","sessionId":"s","timestamp":"2026-11-10T10:00:02Z","origin":{"kind":"peer"},"message":{"content":"from peer"}}"#,
            r#"{"type":"user","sessionId":"s","timestamp":"2026-11-10T10:00:03Z","message":{"content":"<command-name>/x</command-name>"}}"#,
            r#"{"type":"user","sessionId":"s","timestamp":"2026-11-10T10:00:04Z","message":{"content":[{"type":"text","text":"<system-reminder>r</system-reminder>real ask"},{"type":"tool_result","tool_use_id":"t","content":"x"}]}}"#,
            r#"{"type":"assistant","sessionId":"s","timestamp":"2026-11-10T10:00:05Z","message":{"id":"a1","content":[{"type":"text","text":"working"},{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"/x"}}]}}"#,
            r#"{"type":"assistant","sessionId":"s","timestamp":"2026-11-10T10:00:06Z","message":{"id":"a2","content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"assistant","sessionId":"s","timestamp":"2026-11-10T10:00:07Z","message":{"id":"a3","content":[{"type":"tool_use","id":"u","name":"Read","input":{"file_path":"/x"}}]}}"#,
        ]
        .join("\n");
        let none = claude(
            Cursor::new(src.clone()),
            Want {
                tools: false,
                replies: false,
            },
        );
        let got: Vec<_> = none.turns.iter().map(|t| t.content.as_str()).collect();
        assert_eq!(got, ["hello there", "real ask"]);
        assert_eq!(none.skipped, 3);
        let all = claude(Cursor::new(src), BOTH);
        let kinds: Vec<_> = all.turns.iter().map(|t| t.kind).collect();
        assert_eq!(kinds, [Kind::Prompt, Kind::Prompt, Kind::Tool, Kind::Reply]);
        assert!(all.turns[2].content.contains("tool: Edit"));
    }

    #[test]
    fn codex_skips_injected_context_and_unlisted_tools() {
        let src = [
            r#"{"timestamp":"2026-11-10T10:00:00Z","type":"session_meta","payload":{"id":"cx1"}}"#,
            r#"{"timestamp":"2026-11-10T10:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x"},{"type":"input_text","text":"fix it"}]}}"#,
            r#"{"timestamp":"2026-11-10T10:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}}"#,
            r#"{"timestamp":"2026-11-10T10:00:03Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"ls"}}"#,
            r#"{"timestamp":"2026-11-10T10:00:04Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":\"ls\"}"}}"#,
        ]
        .join("\n");
        let p = codex(Cursor::new(src), "fallback", BOTH);
        assert!(p.turns.iter().all(|t| t.session == "cx1"));
        let kinds: Vec<_> = p.turns.iter().map(|t| t.kind).collect();
        assert_eq!(kinds, [Kind::Prompt, Kind::Reply, Kind::Tool]);
        assert!(p.turns[2].content.contains("command: ls"));
        assert_eq!(p.skipped, 1);
    }
}
