use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use memory_core::access::AccessContext;
use memory_core::base64url::{base64_url_decode, base64_url_encode};
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_store::port::StoreError;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::ingest_journal::{JournalEntry, read_journal_since};
use crate::recall_journal::{RecallJournalEntry, read_recall_journal_since};
use crate::{iso_instant, parse_instant};

const DAY: f64 = 86_400_000.0;
const MAX_MS: f64 = 8.64e15;

#[derive(Debug)]
pub enum ActivityError {
    BadRequest(String),
    Forbidden(String),
    Store(StoreError),
}

impl From<StoreError> for ActivityError {
    fn from(err: StoreError) -> Self {
        ActivityError::Store(err)
    }
}

fn invalid<T>(msg: &str) -> Result<T, ActivityError> {
    Err(ActivityError::BadRequest(msg.to_owned()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActivityFilters {
    pub token_id: Option<String>,
    pub session: Option<String>,
    pub unlinked: Option<bool>,
    pub kind: Option<String>,
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub cursor: Option<String>,
    pub session_cursor: Option<String>,
    pub limit: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum EventEntry {
    Observe(Box<JournalEntry>),
    Recall(Box<RecallJournalEntry>),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEvent {
    pub id: String,
    pub at: String,
    pub kind: &'static str,
    pub token_id: Option<String>,
    pub session_key: Option<String>,
    pub entry: EventEntry,
    pub outcomes: Vec<JournalEntry>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub observes: u64,
    pub recalls: u64,
    pub packed_tokens: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySession {
    pub id: String,
    pub token_id: String,
    pub session_key: String,
    pub first_at: String,
    pub last_at: String,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActivityDay {
    pub day: String,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityAgent {
    pub token_id: Option<String>,
    pub sessions: u64,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActivityTotals {
    #[serde(flatten)]
    pub counts: Counts,
    pub sessions: u64,
    pub unlinked: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActivityWindow {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityCoverage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_sparse: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityResponse {
    pub namespace: String,
    pub window: ActivityWindow,
    pub events: Vec<ActivityEvent>,
    pub cursor: Option<String>,
    pub total: usize,
    pub sessions: Vec<ActivitySession>,
    pub session_cursor: Option<String>,
    pub session_total: usize,
    pub days: Vec<ActivityDay>,
    pub agents: Vec<ActivityAgent>,
    pub totals: ActivityTotals,
    pub coverage: ActivityCoverage,
}

impl ActivityResponse {
    pub fn to_json(&self) -> JsonValue {
        let line = serde_json::to_string(self).unwrap_or_default();
        JsonValue::from_json_str(&line).unwrap_or(JsonValue::Null)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Position {
    at: String,
    id: String,
}

#[derive(Clone, Debug)]
struct PageCursor {
    pos: Position,
    from: f64,
    to: f64,
    scope: String,
}

struct Query {
    cursor: Option<PageCursor>,
    session_cursor: Option<PageCursor>,
    from: f64,
    to: f64,
    limit: usize,
    token: Option<String>,
    scope: String,
    sessions_scope: String,
}

fn num(val: f64) -> JsonValue {
    JsonValue::Number(val)
}

fn text(val: &str) -> JsonValue {
    JsonValue::String(val.to_owned())
}

fn opt_text(val: Option<&str>) -> JsonValue {
    val.map_or(JsonValue::Null, text)
}

fn digest(items: Vec<JsonValue>) -> String {
    let body = JsonValue::Array(items).to_json_string();
    Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn ms_of(at: &str) -> f64 {
    parse_instant(at).unwrap_or(f64::NAN)
}

fn encode(cur: &PageCursor) -> String {
    let body = format!(
        "{{\"at\":{},\"id\":{},\"from\":{},\"to\":{},\"scope\":{}}}",
        text(&cur.pos.at).to_json_string(),
        text(&cur.pos.id).to_json_string(),
        num(cur.from).to_json_string(),
        num(cur.to).to_json_string(),
        text(&cur.scope).to_json_string(),
    );
    base64_url_encode(body.as_bytes())
}

fn decode(raw: Option<&str>) -> Result<Option<PageCursor>, ActivityError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let parsed = base64_url_decode(raw)
        .ok()
        .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
        .and_then(|val| {
            let at = val.get("at")?.as_str()?.to_owned();
            let id = val.get("id")?.as_str()?.to_owned();
            let scope = val.get("scope")?.as_str()?.to_owned();
            let from = val.get("from")?.as_f64()?;
            let to = val.get("to")?.as_f64()?;
            if !ms_of(&at).is_finite() || !from.is_finite() || !to.is_finite() || from > to {
                return None;
            }
            Some(PageCursor {
                pos: Position { at, id },
                from,
                to,
                scope,
            })
        });
    match parsed {
        Some(cur) => Ok(Some(cur)),
        None => invalid("invalid activity cursor"),
    }
}

fn compare(a: &Position, b: &Position) -> Ordering {
    let diff = ms_of(&b.at) - ms_of(&a.at);
    if diff != 0.0 && !diff.is_nan() {
        return if diff < 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    a.id.cmp(&b.id)
}

pub(crate) fn locale_cmp(a: &str, b: &str) -> Ordering {
    let key = |c: char| -> (u8, char) {
        if c.is_ascii_digit() {
            (1, c)
        } else if c.is_alphabetic() {
            (2, c.to_lowercase().next().unwrap_or(c))
        } else {
            (0, c)
        }
    };
    let mut left = a.chars();
    let mut right = b.chars();
    let mut tie = Ordering::Equal;
    loop {
        match (left.next(), right.next()) {
            (None, None) => return tie,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = key(x).cmp(&key(y));
                if ord != Ordering::Equal {
                    return ord;
                }
                if tie == Ordering::Equal && x != y {
                    tie = if x.is_lowercase() {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
            }
        }
    }
}

fn page(
    positions: &[Position],
    cur: Option<&PageCursor>,
    limit: usize,
    window: (f64, f64),
    scope: &str,
) -> (usize, usize, Option<String>) {
    let mut start = 0;
    if let Some(cur) = cur {
        let mut end = positions.len();
        while start < end {
            let mid = (start + end) / 2;
            if compare(&positions[mid], &cur.pos) != Ordering::Greater {
                start = mid + 1;
            } else {
                end = mid;
            }
        }
    }
    let stop = (start + limit).min(positions.len());
    let next = if stop > start && stop < positions.len() {
        Some(encode(&PageCursor {
            pos: positions[stop - 1].clone(),
            from: window.0,
            to: window.1,
            scope: scope.to_owned(),
        }))
    } else {
        None
    };
    (start, stop, next)
}

fn session_key_of(key: Option<&str>, token: Option<&str>) -> Option<String> {
    match (token, key) {
        (Some(_), Some(key)) if !key.is_empty() && key != "hook" => Some(key.to_owned()),
        _ => None,
    }
}

fn add(counts: &mut Counts, event: &ActivityEvent) {
    match &event.entry {
        EventEntry::Observe(_) => counts.observes += 1,
        EventEntry::Recall(entry) => {
            counts.recalls += 1;
            counts.packed_tokens += entry.packed_tokens;
        }
    }
}

fn assert_scope(access: &AccessContext<'_>, namespace: &str) -> Result<(), ActivityError> {
    if !access.can_read(namespace) {
        return Err(ActivityError::Forbidden(
            "activity namespace is not readable".to_owned(),
        ));
    }
    Ok(())
}

fn resolve_query(
    access: &AccessContext<'_>,
    namespace: &str,
    filters: &ActivityFilters,
    now_ms: f64,
) -> Result<Query, ActivityError> {
    assert_scope(access, namespace)?;
    let token = if access.capabilities.admin {
        filters.token_id.clone()
    } else {
        if filters
            .token_id
            .as_deref()
            .is_some_and(|token| token != access.token_id)
        {
            return Err(ActivityError::Forbidden(
                "filtering another token requires admin capability".to_owned(),
            ));
        }
        Some(access.token_id.to_owned())
    };
    let cursor = decode(filters.cursor.as_deref())?;
    let session_cursor = decode(filters.session_cursor.as_deref())?;
    let prev = cursor.as_ref().or(session_cursor.as_ref());
    let to = filters.until.or(prev.map(|p| p.to)).unwrap_or(now_ms);
    let from = filters
        .since
        .or(prev.map(|p| p.from))
        .unwrap_or(to - 7.0 * DAY);
    let limit = filters.limit.unwrap_or(50.0);
    if !from.is_finite() || !to.is_finite() || from > to || from.abs() > MAX_MS || to.abs() > MAX_MS
    {
        return invalid("invalid activity time window");
    }
    if !limit.is_finite() || limit.fract() != 0.0 || !(1.0..=200.0).contains(&limit) {
        return invalid("activity limit takes 1 to 200");
    }
    if let Some(kind) = &filters.kind
        && kind != "observe"
        && kind != "recall"
    {
        return invalid("invalid activity kind");
    }
    let common = vec![
        text(namespace),
        opt_text(token.as_deref()),
        num(from),
        num(to),
    ];
    let mut scoped = common.clone();
    scoped.push(opt_text(filters.session.as_deref()));
    scoped.push(opt_text(filters.kind.as_deref()));
    scoped.push(JsonValue::Bool(filters.unlinked == Some(true)));
    let scope = digest(scoped);
    let mut sess = common;
    sess.push(text("sessions"));
    let sessions_scope = digest(sess);
    for (cur, expected) in [(&cursor, &scope), (&session_cursor, &sessions_scope)] {
        if let Some(cur) = cur
            && (cur.scope != *expected || cur.from != from || cur.to != to)
        {
            return invalid("activity cursor does not match filters");
        }
    }
    Ok(Query {
        cursor,
        session_cursor,
        from,
        to,
        limit: limit as usize,
        token,
        scope,
        sessions_scope,
    })
}

fn collect_events(
    ingest: &[JournalEntry],
    recalls: &[RecallJournalEntry],
    namespace: &str,
    window: (f64, f64),
    token: Option<&str>,
) -> Vec<ActivityEvent> {
    let (from, to) = window;
    let in_window = |at: &str| {
        let time = ms_of(at);
        time >= from && time <= to
    };
    let allowed = |id: Option<&str>| token.is_none() || id == token;
    let local: Vec<&JournalEntry> = ingest.iter().filter(|e| e.namespace == namespace).collect();
    let mut outcomes: HashMap<String, Vec<JournalEntry>> = HashMap::new();
    for entry in &local {
        if entry.stage == "observed" || ms_of(&entry.at) > to {
            continue;
        }
        let mut ids = vec![entry.observation_id.clone()];
        if let Some(more) = &entry.observation_ids {
            for id in more {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        for id in ids {
            outcomes.entry(id).or_default().push((*entry).clone());
        }
    }
    let mut events: Vec<ActivityEvent> = Vec::new();
    for entry in local.iter().filter(|e| e.stage == "observed") {
        if !in_window(&entry.at) || !allowed(entry.token_id.as_deref()) {
            continue;
        }
        let mut outs = outcomes
            .get(&entry.observation_id)
            .cloned()
            .unwrap_or_default();
        outs.sort_by(|a, b| {
            ms_of(&a.at)
                .partial_cmp(&ms_of(&b.at))
                .unwrap_or(Ordering::Equal)
        });
        events.push(ActivityEvent {
            id: format!("observe:{}", entry.observation_id),
            at: entry.at.clone(),
            kind: "observe",
            token_id: entry.token_id.clone(),
            session_key: session_key_of(Some(&entry.session_key), entry.token_id.as_deref()),
            entry: EventEntry::Observe(Box::new((*entry).clone())),
            outcomes: outs,
        });
    }
    let mut duplicates: HashMap<String, u64> = HashMap::new();
    for entry in recalls {
        if entry.namespace != namespace
            || !in_window(&entry.at)
            || !allowed(Some(entry.token_id.as_str()))
        {
            continue;
        }
        let identity = digest(vec![
            text(&entry.at),
            num(entry.seq as f64),
            text(&entry.token_id),
            text(&entry.prompt_hash),
        ]);
        let occurrence = duplicates.get(&identity).copied().unwrap_or(0);
        duplicates.insert(identity.clone(), occurrence + 1);
        events.push(ActivityEvent {
            id: format!("recall:{identity}:{occurrence}"),
            at: entry.at.clone(),
            kind: "recall",
            token_id: Some(entry.token_id.clone()),
            session_key: session_key_of(entry.session_key.as_deref(), Some(&entry.token_id)),
            entry: EventEntry::Recall(Box::new(entry.clone())),
            outcomes: Vec::new(),
        });
    }
    events.sort_by(|a, b| {
        compare(
            &Position {
                at: a.at.clone(),
                id: a.id.clone(),
            },
            &Position {
                at: b.at.clone(),
                id: b.id.clone(),
            },
        )
    });
    events
}

struct Summary {
    totals: ActivityTotals,
    sessions: Vec<ActivitySession>,
    days: Vec<ActivityDay>,
    agents: Vec<ActivityAgent>,
    days_sparse: bool,
}

fn day_of(at: &str) -> String {
    iso_instant(ms_of(at))
        .map(|iso| iso[..10].to_owned())
        .unwrap_or_default()
}

fn summarize_events(events: &[ActivityEvent], namespace: &str) -> Summary {
    let mut totals = ActivityTotals {
        sessions: 0,
        unlinked: 0,
        counts: Counts::default(),
    };
    let mut sessions: Vec<ActivitySession> = Vec::new();
    let mut session_idx: HashMap<String, usize> = HashMap::new();
    let mut days: BTreeMap<String, Counts> = BTreeMap::new();
    let mut agents: Vec<ActivityAgent> = Vec::new();
    for event in events {
        add(&mut totals.counts, event);
        add(days.entry(day_of(&event.at)).or_default(), event);
        let agent_idx = match agents.iter().position(|a| a.token_id == event.token_id) {
            Some(idx) => idx,
            None => {
                agents.push(ActivityAgent {
                    token_id: event.token_id.clone(),
                    sessions: 0,
                    counts: Counts::default(),
                });
                agents.len() - 1
            }
        };
        add(&mut agents[agent_idx].counts, event);
        let (Some(key), Some(token)) = (&event.session_key, &event.token_id) else {
            totals.unlinked += 1;
            continue;
        };
        let id = JsonValue::Array(vec![text(namespace), text(token), text(key)]).to_json_string();
        let idx = match session_idx.get(&id) {
            Some(idx) => *idx,
            None => {
                sessions.push(ActivitySession {
                    id: id.clone(),
                    token_id: token.clone(),
                    session_key: key.clone(),
                    first_at: event.at.clone(),
                    last_at: event.at.clone(),
                    counts: Counts::default(),
                });
                session_idx.insert(id, sessions.len() - 1);
                agents[agent_idx].sessions += 1;
                sessions.len() - 1
            }
        };
        add(&mut sessions[idx].counts, event);
        if ms_of(&event.at) < ms_of(&sessions[idx].first_at) {
            sessions[idx].first_at = event.at.clone();
        }
        if ms_of(&event.at) > ms_of(&sessions[idx].last_at) {
            sessions[idx].last_at = event.at.clone();
        }
    }
    let first = days.keys().next().cloned();
    let last = days.keys().next_back().cloned();
    let mut days_sparse = false;
    if let (Some(first), Some(last)) = (first, last) {
        let (first_ms, last_ms) = (ms_of(&first), ms_of(&last));
        days_sparse = last_ms - first_ms > 3660.0 * DAY;
        if !days_sparse {
            let mut time = first_ms;
            while time <= last_ms {
                days.entry(day_of(&iso_instant(time).unwrap_or_default()))
                    .or_default();
                time += DAY;
            }
        }
    }
    totals.sessions = sessions.len() as u64;
    Summary {
        totals,
        sessions,
        days: days
            .into_iter()
            .map(|(day, counts)| ActivityDay { day, counts })
            .collect(),
        agents,
        days_sparse,
    }
}

pub fn build_activity(
    ingest: &[JournalEntry],
    recalls: &[RecallJournalEntry],
    access: &AccessContext<'_>,
    namespace: &str,
    filters: &ActivityFilters,
    now_ms: f64,
) -> Result<ActivityResponse, ActivityError> {
    let query = resolve_query(access, namespace, filters, now_ms)?;
    build_activity_with_query(ingest, recalls, namespace, filters, query)
}

fn build_activity_with_query(
    ingest: &[JournalEntry],
    recalls: &[RecallJournalEntry],
    namespace: &str,
    filters: &ActivityFilters,
    query: Query,
) -> Result<ActivityResponse, ActivityError> {
    let events = collect_events(
        ingest,
        recalls,
        namespace,
        (query.from, query.to),
        query.token.as_deref(),
    );
    let mut summary = summarize_events(&events, namespace);
    let session_pos = |s: &ActivitySession| Position {
        at: s.last_at.clone(),
        id: s.id.clone(),
    };
    summary
        .sessions
        .sort_by(|a, b| compare(&session_pos(a), &session_pos(b)));
    let selected: Vec<ActivityEvent> = events
        .into_iter()
        .filter(|event| {
            filters
                .kind
                .as_deref()
                .is_none_or(|kind| kind == event.kind)
                && filters
                    .session
                    .as_ref()
                    .is_none_or(|s| event.session_key.as_ref() == Some(s))
                && (filters.unlinked != Some(true) || event.session_key.is_none())
        })
        .collect();
    let positions: Vec<Position> = selected
        .iter()
        .map(|e| Position {
            at: e.at.clone(),
            id: e.id.clone(),
        })
        .collect();
    let window = (query.from, query.to);
    let (start, stop, cursor) = page(
        &positions,
        query.cursor.as_ref(),
        query.limit,
        window,
        &query.scope,
    );
    let session_positions: Vec<Position> = summary.sessions.iter().map(session_pos).collect();
    let (s_start, s_stop, session_cursor) = page(
        &session_positions,
        query.session_cursor.as_ref(),
        query.limit,
        window,
        &query.sessions_scope,
    );
    let total = selected.len();
    let session_total = summary.sessions.len();
    summary.agents.sort_by(|a, b| {
        locale_cmp(
            a.token_id.as_deref().unwrap_or(""),
            b.token_id.as_deref().unwrap_or(""),
        )
    });
    Ok(ActivityResponse {
        namespace: namespace.to_owned(),
        window: ActivityWindow {
            from: iso_instant(query.from).unwrap_or_default(),
            to: iso_instant(query.to).unwrap_or_default(),
        },
        events: selected[start..stop].to_vec(),
        cursor,
        total,
        sessions: summary.sessions[s_start..s_stop].to_vec(),
        session_cursor,
        session_total,
        days: summary.days,
        agents: summary.agents,
        totals: summary.totals,
        coverage: ActivityCoverage {
            days_sparse: summary.days_sparse.then_some(true),
        },
    })
}

pub async fn read_activity(
    data_dir: &Path,
    access: &AccessContext<'_>,
    namespace: &str,
    filters: &ActivityFilters,
    now_ms: f64,
) -> Result<ActivityResponse, ActivityError> {
    let query = resolve_query(access, namespace, filters, now_ms)?;
    let ingest = read_journal_since(data_dir, namespace, query.from).await?;
    let recalls = read_recall_journal_since(data_dir, namespace, query.from).await?;
    build_activity_with_query(&ingest, &recalls, namespace, filters, query)
}

#[derive(Clone, Debug, PartialEq)]
pub enum UnlinkedInput {
    Flag(bool),
    Text(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActivityRequest {
    pub namespace: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub kind: Option<String>,
    pub unlinked: Option<UnlinkedInput>,
    pub token_id: Option<String>,
    pub session: Option<String>,
    pub cursor: Option<String>,
    pub session_cursor: Option<String>,
    pub limit: Option<f64>,
}

pub fn activity_filters(req: &ActivityRequest) -> Result<ActivityFilters, ActivityError> {
    if let Some(kind) = &req.kind
        && kind != "observe"
        && kind != "recall"
    {
        return invalid("kind takes observe or recall");
    }
    let unlinked = match &req.unlinked {
        None => None,
        Some(UnlinkedInput::Flag(flag)) => Some(*flag),
        Some(UnlinkedInput::Text(val)) if val == "true" => Some(true),
        Some(UnlinkedInput::Text(val)) if val == "false" => Some(false),
        Some(UnlinkedInput::Text(_)) => return invalid("unlinked takes true or false"),
    };
    for (name, val) in [
        ("tokenId", &req.token_id),
        ("session", &req.session),
        ("cursor", &req.cursor),
        ("sessionCursor", &req.session_cursor),
    ] {
        if val.as_deref().is_some_and(|val| js_trim(val).is_empty()) {
            return Err(ActivityError::BadRequest(format!(
                "{name} must not be empty"
            )));
        }
    }
    if req.session.is_some() && unlinked == Some(true) {
        return invalid("session and unlinked cannot be combined");
    }
    let instant = |name: &str, val: &str| -> Result<f64, ActivityError> {
        match parse_instant(val) {
            Some(ms) => Ok(ms),
            None => Err(ActivityError::BadRequest(format!(
                "{name} takes an ISO timestamp"
            ))),
        }
    };
    Ok(ActivityFilters {
        token_id: req.token_id.clone(),
        session: req.session.clone(),
        unlinked,
        kind: req.kind.clone(),
        since: req
            .since
            .as_deref()
            .map(|val| instant("since", val))
            .transpose()?,
        until: req
            .until
            .as_deref()
            .map(|val| instant("until", val))
            .transpose()?,
        cursor: req.cursor.clone(),
        session_cursor: req.session_cursor.clone(),
        limit: req.limit,
    })
}

#[cfg(test)]
mod access_tests {
    use super::{ActivityError, ActivityFilters, Query, resolve_query};
    use memory_core::access::{AccessContext, Capabilities};

    #[test]
    fn non_admin_activity_is_bound_to_the_callers_token() {
        let namespaces = ["team".to_owned()];
        let access = AccessContext {
            token_id: "alice",
            read_namespaces: &namespaces,
            write_namespace: "team",
            capabilities: Capabilities {
                admin: false,
                maintain: true,
            },
        };
        assert!(matches!(
            resolve_query(&access, "team", &ActivityFilters::default(), 1_000.0),
            Ok(Query { token: Some(token), .. }) if token == "alice"
        ));
        let own = ActivityFilters {
            token_id: Some("alice".to_owned()),
            ..Default::default()
        };
        assert!(matches!(
            resolve_query(&access, "team", &own, 1_000.0),
            Ok(Query { token: Some(token), .. }) if token == "alice"
        ));
        let other = ActivityFilters {
            token_id: Some("bob".to_owned()),
            ..Default::default()
        };
        assert!(matches!(
            resolve_query(&access, "team", &other, 1_000.0),
            Err(ActivityError::Forbidden(_))
        ));
    }

    #[test]
    fn admin_activity_filter_cannot_escape_authorized_namespaces() {
        let namespaces = ["team".to_owned()];
        let access = AccessContext {
            token_id: "alice",
            read_namespaces: &namespaces,
            write_namespace: "team",
            capabilities: Capabilities {
                admin: true,
                maintain: true,
            },
        };
        let other = ActivityFilters {
            token_id: Some("bob".to_owned()),
            ..Default::default()
        };
        assert!(matches!(
            resolve_query(&access, "team", &other, 1_000.0),
            Ok(Query { token: Some(token), .. }) if token == "bob"
        ));
        assert!(matches!(
            resolve_query(&access, "unreadable", &other, 1_000.0),
            Err(ActivityError::Forbidden(_))
        ));
    }
}
