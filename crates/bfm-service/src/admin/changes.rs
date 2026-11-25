//! Admin change feed: kinds, paging and cursors for the changes listing.

use std::collections::BTreeSet;

use bfm_core::json::{num, to_num};
use bfm_core::pagination::scope_fingerprint;
use bfm_core::temporal::{LifecycleKind, lifecycle_of, parse_instant};
use bfm_core::types::MemoryFile;
use bfm_core::vocab::{EdgeRole, Vocabulary};
use serde_json::{Map, Value};

use super::eff::{arr_s, n, obj, s};
use super::error::AdminError;
use crate::correction::ledger::CorrectionRecord;

pub const CHANGE_KINDS: [&str; 7] = [
    "new",
    "superseded",
    "retracted",
    "revision_removed",
    "removed",
    "contradicted",
    "correction",
];

pub const CHANGES_PAGE_MAX: u64 = 200;
pub const CHANGES_DEFAULT_WINDOW_MS: f64 = 7.0 * 86_400_000.0;

fn label(kind: &str) -> &'static str {
    match kind {
        "new" => "new",
        "superseded" => "superseded",
        "retracted" => "retracted",
        "revision_removed" => "removed by a later document revision",
        "removed" => "removed",
        "contradicted" => "contradicted",
        _ => "correction",
    }
}

#[derive(Clone, Debug, Default)]
pub struct ChangesRequest {
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<Value>,
    pub cursor: Option<Value>,
}

pub struct ChangesInput<'a> {
    pub memories: &'a [MemoryFile],
    pub corrections: &'a [CorrectionRecord],
    pub namespaces: &'a [String],
    pub namespace: Option<&'a str>,
    pub token_id: &'a str,
    pub admin: bool,
    pub now: &'a str,
    pub vocab: &'a Vocabulary,
}

struct Cursor {
    key: String,
    scope: String,
    from: f64,
    to: f64,
}

fn range(msg: &str) -> AdminError {
    AdminError::Range(msg.to_owned())
}

fn instant_of(name: &str, val: &str) -> Result<f64, AdminError> {
    parse_instant(val)
        .filter(|ms| ms.is_finite())
        .ok_or_else(|| AdminError::Range(format!("{name} takes an ISO instant")))
}

fn decode_cursor(raw: Option<&Value>) -> Result<Option<Cursor>, AdminError> {
    let Some(raw) = raw else { return Ok(None) };
    match raw {
        Value::Null => return Ok(None),
        Value::String(t) if t.is_empty() => return Ok(None),
        _ => {}
    }
    let Value::String(text) = raw else {
        return Err(range("Invalid page cursor"));
    };
    if text.chars().count() > 4096 {
        return Err(range("Invalid page cursor"));
    }
    let bad = || range("Invalid page cursor for these filters");
    let decoded = bfm_core::base64_url_decode(text).map_err(|_| bad())?;
    let parsed = serde_json::from_str::<Value>(&decoded).map_err(|_| bad())?;
    let key = parsed.get("key").and_then(Value::as_str).ok_or_else(bad)?;
    let scope = parsed
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(bad)?;
    let from = parsed
        .get("from")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(bad)?;
    let to = parsed
        .get("to")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(bad)?;
    if from > to {
        return Err(bad());
    }
    Ok(Some(Cursor {
        key: key.to_owned(),
        scope: scope.to_owned(),
        from,
        to,
    }))
}

fn iso(ms: f64) -> String {
    bfm_core::iso_instant(ms).unwrap_or_default()
}

fn event_key(e: &Value) -> String {
    let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let by = e
        .get("contradictedBy")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    [text("at"), text("kind"), text("id"), by].join("\u{0}")
}

fn base(kind: &str, id: &str, at: &str, namespace: &str) -> Map<String, Value> {
    vec![
        ("kind".to_owned(), s(kind)),
        ("label".to_owned(), s(label(kind))),
        ("id".to_owned(), s(id)),
        ("at".to_owned(), s(at)),
        ("namespace".to_owned(), s(namespace)),
    ]
    .into_iter()
    .collect()
}

fn fm_text<'a>(file: &'a MemoryFile, key: &str) -> &'a str {
    file.frontmatter
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn collect(input: &ChangesInput<'_>, from: f64, to: f64) -> Vec<Value> {
    let in_window = |at: f64| at >= from && at <= to;
    let mut events: Vec<Value> = Vec::new();
    for file in input.memories {
        let id = fm_text(file, "id");
        let ns = fm_text(file, "namespace");
        if let Some(ms) =
            parse_instant(fm_text(file, "created")).filter(|m| m.is_finite() && in_window(*m))
        {
            events.push(Value::Object(base("new", id, &iso(ms), ns)));
        }
        let Some(life) = lifecycle_of(&file.frontmatter) else {
            continue;
        };
        let Some(ms) = parse_instant(&life.at).filter(|m| m.is_finite() && in_window(*m)) else {
            continue;
        };
        let kind = match life.kind {
            LifecycleKind::Superseded => "superseded",
            LifecycleKind::Retracted => "retracted",
            LifecycleKind::RevisionRemoved => "revision_removed",
            LifecycleKind::Removed => "removed",
        };
        let mut fields = base(kind, id, &iso(ms), ns);
        if kind != "removed"
            && let Some(cause) = file.frontmatter.get("supersessionCause")
        {
            fields.insert("cause".to_owned(), cause.clone());
        }
        if let Some(succ) = &life.successor_id {
            fields.insert("successorId".to_owned(), s(succ.clone()));
        }
        events.push(Value::Object(fields));
    }
    add_contradictions(input, in_window, &mut events);
    let wanted: Vec<&str> = match input.namespace {
        Some(ns) => vec![ns],
        None => input.namespaces.iter().map(String::as_str).collect(),
    };
    for rec in input.corrections {
        if !wanted.contains(&rec.namespace.as_str()) {
            continue;
        }
        let Some(ms) = parse_instant(&rec.at).filter(|m| m.is_finite() && in_window(*m)) else {
            continue;
        };
        let mut fields = base("correction", &rec.id, &iso(ms), &rec.namespace);
        fields.insert("outcome".to_owned(), s(rec.kind.clone()));
        if let Some(v) = &rec.superseded_id {
            fields.insert("memoryId".to_owned(), s(v.clone()));
        }
        if let Some(v) = &rec.successor_id {
            fields.insert("successorId".to_owned(), s(v.clone()));
        }
        if let Some(v) = &rec.polarity {
            fields.insert("polarity".to_owned(), s(v.clone()));
        }
        if input.admin {
            if let Some(v) = &rec.target_hint {
                fields.insert("hint".to_owned(), s(v.clone()));
            }
            if let Some(v) = &rec.reason {
                fields.insert("reason".to_owned(), s(v.clone()));
            }
        }
        events.push(Value::Object(fields));
    }
    events
}

fn add_contradictions(
    input: &ChangesInput<'_>,
    in_window: impl Fn(f64) -> bool,
    events: &mut Vec<Value>,
) {
    let Some(def) = input.vocab.edge_for(EdgeRole::Contradiction) else {
        return;
    };
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for file in input.memories {
        let Some(ms) =
            parse_instant(fm_text(file, "created")).filter(|m| m.is_finite() && in_window(*m))
        else {
            continue;
        };
        let Some(Value::Array(links)) = file.frontmatter.get("links") else {
            continue;
        };
        for link in links {
            if link.get("kind").and_then(Value::as_str) != Some(def.name.as_str()) {
                continue;
            }
            let Some(target_id) = link.get("targetId").and_then(Value::as_str) else {
                continue;
            };
            let Some(target) = input
                .memories
                .iter()
                .find(|m| fm_text(m, "id") == target_id)
            else {
                continue;
            };
            let key = (
                fm_text(file, "id").to_owned(),
                fm_text(target, "id").to_owned(),
            );
            if !seen.insert(key) {
                continue;
            }
            let mut fields = base(
                "contradicted",
                fm_text(target, "id"),
                &iso(ms),
                fm_text(target, "namespace"),
            );
            fields.insert(
                "contradictedBy".to_owned(),
                arr_s(&[fm_text(file, "id").to_owned()]),
            );
            let weight = link
                .get("weight")
                .and_then(Value::as_f64)
                .unwrap_or(def.weight);
            fields.insert(
                "edge".to_owned(),
                obj(vec![
                    ("from", s(fm_text(file, "id"))),
                    ("to", s(fm_text(target, "id"))),
                    ("kind", s(def.name.as_str())),
                    ("weight", n(weight)),
                ]),
            );
            events.push(Value::Object(fields));
        }
    }
}

pub fn build_changes(input: &ChangesInput<'_>, req: &ChangesRequest) -> Result<Value, AdminError> {
    let cursor = decode_cursor(req.cursor.as_ref())?;
    let req_from = req
        .since
        .as_deref()
        .map(|v| instant_of("since", v))
        .transpose()?;
    let req_to = req
        .until
        .as_deref()
        .map(|v| instant_of("until", v))
        .transpose()?;
    if let Some(c) = &cursor
        && (req_from.is_some_and(|f| f != c.from) || req_to.is_some_and(|t| t != c.to))
    {
        return Err(range("changes cursor does not match filters"));
    }
    let now_ms = parse_instant(input.now).unwrap_or(f64::NAN);
    let to_ms = req_to.or(cursor.as_ref().map(|c| c.to)).unwrap_or(now_ms);
    let from_ms = req_from
        .or(cursor.as_ref().map(|c| c.from))
        .unwrap_or(to_ms - CHANGES_DEFAULT_WINDOW_MS);
    if !from_ms.is_finite() || !to_ms.is_finite() || from_ms > to_ms {
        return Err(range("since must not be after until"));
    }
    let limit = match &req.limit {
        None => 50.0,
        Some(v) => to_num(v),
    };
    if limit.fract() != 0.0 || !limit.is_finite() || limit < 1.0 || limit > CHANGES_PAGE_MAX as f64
    {
        return Err(AdminError::Range(format!(
            "limit must be an integer from 1 to {CHANGES_PAGE_MAX}"
        )));
    }
    let limit = limit as usize;
    let scope_src = Value::Array(vec![
        s(input.token_id),
        arr_s(input.namespaces),
        input.namespace.map_or(Value::Null, s),
        n(from_ms),
        n(to_ms),
    ])
    .to_string();
    let scope = scope_fingerprint(&scope_src);
    if let Some(c) = &cursor
        && c.scope != scope
    {
        return Err(range("changes cursor does not match filters"));
    }
    let events = collect(input, from_ms, to_ms);
    let mut totals: Vec<(String, f64)> = CHANGE_KINDS
        .iter()
        .map(|k| ((*k).to_owned(), 0.0))
        .collect();
    for e in &events {
        let kind = e.get("kind").and_then(Value::as_str).unwrap_or("");
        if let Some(slot) = totals.iter_mut().find(|(k, _)| k == kind) {
            slot.1 += 1.0;
        }
    }
    let mut sorted: Vec<(String, Value)> = events.into_iter().map(|e| (event_key(&e), e)).collect();
    sorted.sort_by(|a, b| b.0.cmp(&a.0));
    let total = sorted.len();
    let remaining: Vec<&(String, Value)> = match &cursor {
        None => sorted.iter().collect(),
        Some(c) => sorted.iter().filter(|(k, _)| *k < c.key).collect(),
    };
    let page: Vec<&(String, Value)> = remaining.iter().take(limit).copied().collect();
    let next = match page.last() {
        Some((key, _)) if remaining.len() > limit => Some(bfm_core::base64_url_encode(
            obj(vec![
                ("key", s(key.clone())),
                ("scope", s(scope)),
                ("from", n(from_ms)),
                ("to", n(to_ms)),
            ])
            .to_string()
            .as_bytes(),
        )),
        _ => None,
    };
    Ok(obj(vec![
        (
            "namespace",
            s(input
                .namespace
                .map(str::to_owned)
                .or_else(|| input.namespaces.first().cloned())
                .unwrap_or_default()),
        ),
        ("namespaces", arr_s(input.namespaces)),
        (
            "window",
            obj(vec![("from", s(iso(from_ms))), ("to", s(iso(to_ms)))]),
        ),
        (
            "items",
            Value::Array(page.iter().map(|(_, e)| e.clone()).collect()),
        ),
        (
            "totals",
            Value::Object(totals.into_iter().map(|(k, c)| (k, num(c))).collect()),
        ),
        ("total", n(total as f64)),
        ("limit", n(limit as f64)),
        ("nextCursor", next.map_or(Value::Null, Value::String)),
        (
            "coverage",
            obj(vec![
                ("memoriesOnly", Value::Bool(true)),
                ("queuesRead", Value::Bool(false)),
                ("restoresRepresented", Value::Bool(false)),
                ("purgesRepresented", Value::Bool(false)),
                ("historicalRecordsReadAsNew", Value::Bool(true)),
                (
                    "ledgerHints",
                    s(if input.admin { "admin" } else { "redacted" }),
                ),
            ]),
        ),
    ]))
}
