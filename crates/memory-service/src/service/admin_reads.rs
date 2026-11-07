use std::collections::BTreeMap;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::pagination::{PageRequest, paginate};
use memory_core::temporal::{iso_instant, parse_instant};
use memory_store::port::StorageLike;

use crate::activity::{ActivityError, ActivityRequest, activity_filters, read_activity};
use crate::admin::eff::{n, obj, s};
use crate::agent_identity::AgentIdentity;
use crate::alarm::read_alarm_cooldowns;
use crate::ingest_journal::{
    BUFFER_VERDICTS, JOURNAL_STAGES, JOURNAL_VERDICTS, JournalEntry, JournalMatch, REJECT_REASONS,
    read_dropped_appends, read_journal, read_journal_since, select_journal_entries,
};
use crate::recall_journal::{
    RecallJournalEntry, RecallMatch, decode_cursor, matches_recall_entry, page_recall_journal,
    read_recall_journal_since, read_recall_journal_tail,
};

use crate::fault::Fault;

pub const JOURNAL_SLICE_MAX: f64 = 1000.0;

use super::MemoryService;
use super::settings::Eff;
const JOURNAL_SLICE_DEFAULT: f64 = 200.0;
const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;
const WINDOW_DAYS_MAX: f64 = 90.0;

#[derive(Clone, Debug, Default)]
pub struct IngestJournalIn {
    pub namespace: Option<String>,
    pub cursor: Option<String>,
    pub stage: Option<String>,
    pub reason: Option<String>,
    pub session: Option<String>,
    pub token_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct RecallJournalIn {
    pub namespace: Option<String>,
    pub token_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<f64>,
}

fn text_of(v: f64) -> String {
    JsonValue::Number(v).to_json_string()
}

fn ser<T: serde::Serialize>(v: &T) -> JsonValue {
    serde_json::to_string(v)
        .ok()
        .and_then(|t| JsonValue::from_json_str(&t).ok())
        .unwrap_or(JsonValue::Null)
}

fn iso(ms: f64) -> String {
    iso_instant(ms).unwrap_or_default()
}

fn one_of(field: &str, val: &str, allowed: &[&str]) -> Result<(), Fault> {
    if allowed.contains(&val) {
        return Ok(());
    }
    Err(Fault::bad_request(format!(
        "{field} takes one of: {}",
        allowed.join(", ")
    )))
}

fn instant(field: &str, val: &str) -> Result<f64, Fault> {
    match parse_instant(val) {
        Some(ms) if ms.is_finite() => Ok(ms),
        _ => Err(Fault::bad_request(format!(
            "{field} takes an ISO timestamp"
        ))),
    }
}

fn slice_limit(req: Option<f64>) -> Result<(f64, bool), Fault> {
    let Some(req) = req else {
        return Ok((JOURNAL_SLICE_DEFAULT, false));
    };
    if !req.is_finite() || req.fract() != 0.0 || req < 1.0 {
        return Err(Fault::bad_request(
            "limit takes a whole number of entries, at least 1",
        ));
    }
    if req > JOURNAL_SLICE_MAX {
        return Ok((JOURNAL_SLICE_MAX, true));
    }
    Ok((req, false))
}

fn identity_filter(field: &str, raw: &str) -> Result<(), Fault> {
    if raw.is_empty() {
        return Err(Fault::bad_request(format!(
            "{field} must be a non-empty string"
        )));
    }
    Ok(())
}

fn window_hours(eff: &Eff, requested: Option<f64>) -> Result<f64, Fault> {
    let ceiling = eff.num("journalMaxAgeDays") * 24.0;
    let Some(req) = requested else {
        return Ok(eff.num("alarmWindowHours").min(ceiling));
    };
    if !req.is_finite() || req.fract() != 0.0 || req < 1.0 || req > ceiling {
        return Err(Fault::bad_request(format!(
            "windowHours takes a whole number of hours from 1 to {}",
            text_of(ceiling)
        )));
    }
    Ok(req)
}

fn day_key(ms: f64) -> String {
    iso(ms).chars().take(10).collect()
}

fn days_of(from: f64, to: f64) -> Vec<String> {
    let mut days = Vec::new();
    let mut cur = (from / DAY_MS).floor() * DAY_MS;
    while cur < to {
        days.push(day_key(cur));
        cur += DAY_MS;
    }
    days
}

fn at_ms(entry: &JournalEntry) -> f64 {
    parse_instant(&entry.at).unwrap_or(f64::NAN)
}

fn counts_json(keys: &[&str], counts: &BTreeMap<String, f64>) -> JsonValue {
    JsonValue::Object(
        keys.iter()
            .map(|k| ((*k).to_owned(), n(counts.get(*k).copied().unwrap_or(0.0))))
            .collect(),
    )
}

fn summarize_ingest(
    entries: &[JournalEntry],
    window: (f64, f64),
    baseline: (f64, f64),
    dropped: f64,
) -> Vec<(String, JsonValue)> {
    let (from, to) = window;
    let mut verdicts: BTreeMap<String, f64> = BTreeMap::new();
    let mut rejected: BTreeMap<String, f64> = BTreeMap::new();
    let days = days_of(from, to);
    let mut per_day: BTreeMap<String, f64> = days.iter().map(|d| (d.clone(), 0.0)).collect();
    let mut observed: BTreeMap<String, f64> = days.iter().map(|d| (d.clone(), 0.0)).collect();
    let (mut observations, mut extractions, mut facts, mut stage_errors) = (0.0, 0.0, 0.0, 0.0);
    let (mut written, mut base_obs) = (0.0, 0.0);
    let mut last_at: Option<String> = None;
    let mut last_ms = f64::NEG_INFINITY;
    for e in entries {
        let t = at_ms(e);
        if e.stage == "observed" && t >= baseline.0 && t < baseline.1 {
            base_obs += 1.0;
        }
        if !(t >= from && t < to) {
            continue;
        }
        if e.is_stage_error() {
            stage_errors += 1.0;
            continue;
        }
        match e.stage.as_str() {
            "observed" => {
                observations += 1.0;
                if let Some(b) = observed.get_mut(&day_key(t)) {
                    *b += 1.0;
                }
            }
            "buffer" => {
                if let Some(v) = e.verdict() {
                    *verdicts.entry(v.to_owned()).or_insert(0.0) += 1.0;
                }
            }
            "extraction" => {
                extractions += 1.0;
                facts += e.facts.unwrap_or(0) as f64;
            }
            "persist" => {
                let v = e.verdict().unwrap_or_default();
                if v != "written" && v != "kept_by_operator" {
                    *rejected.entry(v.to_owned()).or_insert(0.0) += 1.0;
                    continue;
                }
                written += 1.0;
                if t > last_ms {
                    last_ms = t;
                    last_at = Some(e.at.clone());
                }
                if let Some(b) = per_day.get_mut(&day_key(t)) {
                    *b += 1.0;
                }
            }
            _ => {}
        }
    }
    let rejected_total: f64 = REJECT_REASONS
        .iter()
        .map(|r| rejected.get(*r).copied().unwrap_or(0.0))
        .sum();
    let dup = rejected.get("duplicate").copied().unwrap_or(0.0)
        + rejected.get("semantic_duplicate").copied().unwrap_or(0.0);
    let series = |m: &BTreeMap<String, f64>, k: &str| {
        JsonValue::Array(
            days.iter()
                .map(|d| obj(vec![("day", s(d.clone())), (k, n(m[d]))]))
                .collect(),
        )
    };
    let mut out = vec![
        ("observations".to_owned(), n(observations)),
        (
            "bufferVerdicts".to_owned(),
            counts_json(&BUFFER_VERDICTS, &verdicts),
        ),
        ("extractions".to_owned(), n(extractions)),
        ("factsProduced".to_owned(), n(facts)),
        ("stageErrors".to_owned(), n(stage_errors)),
        ("written".to_owned(), n(written)),
        (
            "rejected".to_owned(),
            counts_json(&REJECT_REASONS, &rejected),
        ),
        ("lastWriteAt".to_owned(), last_at.map_or(JsonValue::Null, s)),
        (
            "yieldPct".to_owned(),
            n(if facts == 0.0 {
                0.0
            } else {
                written / facts * 100.0
            }),
        ),
        (
            "duplicateShare".to_owned(),
            n(if rejected_total == 0.0 {
                0.0
            } else {
                dup / rejected_total
            }),
        ),
        ("droppedAppends".to_owned(), n(dropped)),
        ("baselineObservations".to_owned(), n(base_obs)),
    ];
    out.push(("writtenPerDay".to_owned(), series(&per_day, "written")));
    out.push(("observedPerDay".to_owned(), series(&observed, "observed")));
    out
}

fn window_json(from: f64, to: f64) -> JsonValue {
    obj(vec![("from", s(iso(from))), ("to", s(iso(to)))])
}

fn activity_fault(err: ActivityError) -> Fault {
    match err {
        ActivityError::BadRequest(m) => Fault::bad_request(m),
        ActivityError::Forbidden(m) => Fault::service(crate::fault::ServiceCode::Forbidden, m),
        ActivityError::Store(e) => Fault::from(e),
    }
}

#[derive(Default)]
struct Cell {
    recalls: f64,
    observes: f64,
    packed: f64,
    latency: f64,
    truncated: f64,
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn day_out(day: &str, c: &Cell) -> JsonValue {
    obj(vec![
        ("day", s(day)),
        ("recalls", n(c.recalls)),
        ("observes", n(c.observes)),
        ("packedTokens", n(c.packed)),
        (
            "latencyMs",
            n(if c.recalls == 0.0 {
                0.0
            } else {
                js_round(c.latency / c.recalls)
            }),
        ),
        ("truncated", n(c.truncated)),
    ])
}

fn window_days(raw: Option<&str>) -> Result<f64, Fault> {
    let Some(raw) = raw else {
        return Ok(7.0);
    };
    let digits = raw
        .strip_suffix('d')
        .filter(|d| (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()));
    let days = digits
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| (1.0..=WINDOW_DAYS_MAX).contains(d));
    days.ok_or_else(|| {
        Fault::bad_request(format!("window takes 1d to {}d", text_of(WINDOW_DAYS_MAX)))
    })
}

impl<S: StorageLike + 'static> MemoryService<S> {
    fn writable(&self, access: &AccessContext<'_>) -> String {
        access.write_namespace.to_owned()
    }

    pub async fn ingest_health(
        &self,
        access: &AccessContext<'_>,
        _namespace: Option<&str>,
        hours: Option<f64>,
    ) -> Result<JsonValue, Fault> {
        let eff = self.settings.read().await;
        let ns = self.writable(access);
        let hours = window_hours(&eff, hours)?;
        let now_ms = parse_instant(&self.now()).unwrap_or(0.0);
        let to = now_ms;
        let from = now_ms - hours * HOUR_MS;
        let base_from = from - eff.num("alarmBaselineDays") * DAY_MS;
        let entries = read_journal_since(&self.data_dir, &ns, base_from).await?;
        let dropped = read_dropped_appends(&self.data_dir, &ns).await?;
        let alarms = read_alarm_cooldowns(&self.data_dir).await;
        let mut out = vec![
            ("namespace".to_owned(), s(ns)),
            ("window".to_owned(), window_json(from, to)),
            ("baseline".to_owned(), window_json(base_from, from)),
        ];
        out.extend(summarize_ingest(
            &entries,
            (from, to),
            (base_from, from),
            dropped,
        ));
        out.push(("alarms".to_owned(), alarms.to_json()));
        let sink = crate::backup::sink_of_settings(
            eff.str("backupDriver"),
            eff.str("backupDir"),
            &self.data_dir.to_string_lossy(),
        );
        out.push((
            "backup".to_owned(),
            crate::backup::health(sink, now_ms).await,
        ));
        Ok(JsonValue::Object(out))
    }

    pub async fn ingest_journal(
        &self,
        access: &AccessContext<'_>,
        req: &IngestJournalIn,
    ) -> Result<JsonValue, Fault> {
        let ns = self.writable(access);
        let (limit, clamped) = slice_limit(req.limit)?;
        let since = req
            .since
            .as_deref()
            .map(|v| instant("since", v))
            .transpose()?;
        let until = req
            .until
            .as_deref()
            .map(|v| instant("until", v))
            .transpose()?;
        if let (Some(a), Some(b)) = (since, until)
            && b < a
        {
            return Err(Fault::bad_request("until is before since"));
        }
        if let Some(v) = &req.stage {
            one_of("stage", v, &JOURNAL_STAGES)?;
        }
        if let Some(v) = &req.reason {
            one_of("reason", v, &JOURNAL_VERDICTS)?;
        }
        if let Some(v) = &req.token_id {
            identity_filter("tokenId", v)?;
            if !access.capabilities.admin {
                return Err(Fault::service(
                    crate::fault::ServiceCode::Forbidden,
                    "tokenId filtering requires admin capability",
                ));
            }
        }
        let match_ = JournalMatch {
            stage: req.stage.clone(),
            verdict: req.reason.clone(),
            session: req.session.clone(),
            token_id: req.token_id.clone(),
            since,
            until,
            limit: usize::MAX,
        };
        let entries = read_journal(&self.data_dir, &ns, usize::MAX).await?;
        let total_entries = entries.len();
        let mut counts: BTreeMap<String, i64> = BTreeMap::new();
        let mut fact_idx: Vec<Option<i64>> = vec![None; total_entries];
        let mut numbered: Vec<JournalEntry> = Vec::with_capacity(total_entries);
        for (idx, entry) in entries.iter().enumerate().rev() {
            let refused = entry.stage == "persist"
                && !entry.is_stage_error()
                && entry.verdict() != Some("written")
                && entry.verdict() != Some("kept_by_operator");
            let pos = total_entries - 1 - idx;
            if refused {
                let held = counts.entry(entry.observation_id.clone()).or_insert(0);
                fact_idx[pos] = Some(*held);
                *held += 1;
            }
            let mut e = entry.clone();
            e.fact_index = Some(pos as i64);
            numbered.push(e);
        }
        numbered.reverse();
        let matching = select_journal_entries(&numbered, &match_);
        let mut scope_parts: Vec<(String, JsonValue)> = Vec::new();
        for (k, v) in [
            ("namespace", &req.namespace),
            ("stage", &req.stage),
            ("reason", &req.reason),
            ("session", &req.session),
            ("tokenId", &req.token_id),
            ("since", &req.since),
            ("until", &req.until),
        ] {
            if let Some(v) = v {
                scope_parts.push((k.to_owned(), s(v.clone())));
            }
        }
        let fingerprint = format!(
            "journal:{}:{}:{}",
            access.token_id,
            ns,
            JsonValue::Object(scope_parts).to_json_string()
        );
        let page = paginate(
            &matching,
            &PageRequest {
                limit: Some(n(limit)),
                cursor: req.cursor.clone().map(s),
            },
            &fingerprint,
            |e| format!("{}:{:016}", e.at, e.fact_index.unwrap_or(0)),
            true,
            1000,
        )?;
        let items: Vec<(JournalEntry, Option<i64>)> = page
            .items
            .iter()
            .map(|e| {
                let pos = e.fact_index.unwrap_or(0) as usize;
                let mut e = e.clone();
                e.fact_index = None;
                (e, fact_idx.get(pos).copied().flatten())
            })
            .collect();
        let rows: Vec<JsonValue> = items
            .iter()
            .map(|(e, fi)| {
                let mut v = ser(e);
                if let Some(fi) = fi {
                    v.object_insert("factIndex", n(*fi as f64));
                }
                v
            })
            .collect();
        Ok(obj(vec![
            ("namespace", s(ns)),
            ("entries", JsonValue::Array(rows)),
            ("nextCursor", page.next_cursor.map_or(JsonValue::Null, s)),
            ("total", n(page.total as f64)),
            ("limit", n(limit)),
            ("clamped", JsonValue::Bool(clamped)),
        ]))
    }

    pub async fn recall_journal(
        &self,
        access: &AccessContext<'_>,
        req: &RecallJournalIn,
    ) -> Result<JsonValue, Fault> {
        let ns = self.writable(access);
        let (limit, clamped) = slice_limit(req.limit)?;
        let since = req
            .since
            .as_deref()
            .map(|v| instant("since", v))
            .transpose()?;
        let until = req
            .until
            .as_deref()
            .map(|v| instant("until", v))
            .transpose()?;
        if let (Some(a), Some(b)) = (since, until)
            && b < a
        {
            return Err(Fault::bad_request("until is before since"));
        }
        if let Some(v) = &req.token_id {
            identity_filter("tokenId", v)?;
        }
        let cursor = match &req.cursor {
            None => None,
            Some(raw) => Some(
                decode_cursor(raw)
                    .ok_or_else(|| Fault::bad_request("cursor is not one this journal issued"))?,
            ),
        };
        let m = RecallMatch {
            token_id: if access.capabilities.admin {
                req.token_id.clone()
            } else {
                Some(access.token_id.to_owned())
            },
            session: None,
            since,
            until,
        };
        let all = read_recall_journal_tail(&self.data_dir, &ns, |rows| {
            let matching: Vec<_> = rows
                .iter()
                .filter(|e| matches_recall_entry(e, &m))
                .cloned()
                .collect();
            page_recall_journal(&matching, cursor.as_ref(), limit as usize)
                .cursor
                .is_some()
        })
        .await?;
        let matching: Vec<RecallJournalEntry> = all
            .into_iter()
            .filter(|e| matches_recall_entry(e, &m))
            .collect();
        let page = page_recall_journal(&matching, cursor.as_ref(), limit as usize);
        let rows: Vec<JsonValue> = page.entries.iter().map(ser).collect();
        Ok(obj(vec![
            ("namespace", s(ns)),
            ("entries", JsonValue::Array(rows)),
            ("cursor", page.cursor.map_or(JsonValue::Null, s)),
            ("limit", n(limit)),
            ("clamped", JsonValue::Bool(clamped)),
        ]))
    }

    pub async fn activity(
        &self,
        access: &AccessContext<'_>,
        req: &ActivityRequest,
    ) -> Result<JsonValue, Fault> {
        let ns = self.writable(access);
        let now_ms = parse_instant(&self.now()).unwrap_or(0.0);
        let filters = activity_filters(req).map_err(activity_fault)?;
        if req.token_id.is_some() && !access.capabilities.admin {
            return Err(Fault::service(
                crate::fault::ServiceCode::Forbidden,
                "tokenId filtering requires admin capability",
            ));
        }
        let res = read_activity(&self.data_dir, access, &ns, &filters, now_ms)
            .await
            .map_err(activity_fault)?;
        Ok(ser(&res))
    }

    pub async fn traffic(
        &self,
        access: &AccessContext<'_>,
        _namespace: Option<&str>,
        window: Option<&str>,
    ) -> Result<JsonValue, Fault> {
        let ns = access.write_namespace.to_owned();
        let days = window_days(window)?;
        let now_ms = parse_instant(&self.now()).unwrap_or(0.0);
        let from = now_ms - days * DAY_MS;
        let journaled = access.read_namespaces.to_vec();
        let inside = |at: &str| {
            let t = parse_instant(at).unwrap_or(f64::NAN);
            t >= from && t < now_ms
        };
        let mut counts: BTreeMap<String, BTreeMap<String, Cell>> = BTreeMap::new();
        for j in &journaled {
            for e in read_recall_journal_since(&self.data_dir, j, from).await? {
                if !inside(&e.at) {
                    continue;
                }
                let day: String = e.at.chars().take(10).collect();
                let cell = counts
                    .entry(e.token_id.clone())
                    .or_default()
                    .entry(day)
                    .or_default();
                cell.recalls += 1.0;
                cell.packed += e.packed_tokens;
                cell.latency += e.latency_ms;
                if e.truncated {
                    cell.truncated += 1.0;
                }
            }
            for e in read_journal_since(&self.data_dir, j, from).await? {
                let Some(tok) = e.token_id.as_deref() else {
                    continue;
                };
                if e.stage != "observed" || !inside(&e.at) {
                    continue;
                }
                let day: String = e.at.chars().take(10).collect();
                counts
                    .entry(tok.to_owned())
                    .or_default()
                    .entry(day)
                    .or_default()
                    .observes += 1.0;
            }
        }
        let mut day_keys: Vec<String> = Vec::new();
        let mut t = from;
        while t < now_ms {
            day_keys.push(iso(t).chars().take(10).collect());
            t += DAY_MS;
        }
        let last_day: String = iso(now_ms).chars().take(10).collect();
        if day_keys.last() != Some(&last_day) {
            day_keys.push(last_day);
        }
        let mut tokens: Vec<&String> = counts.keys().collect();
        tokens.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let by_token: Vec<JsonValue> = tokens
            .into_iter()
            .map(|tok| {
                let agent = AgentIdentity {
                    kind: "token".to_owned(),
                    id: tok.clone(),
                    display_label: None,
                };
                let per_day = &counts[tok];
                let empty = Cell::default();
                obj(vec![
                    ("agent", ser(&agent)),
                    (
                        "days",
                        JsonValue::Array(
                            day_keys
                                .iter()
                                .map(|d| day_out(d, per_day.get(d).unwrap_or(&empty)))
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect();
        Ok(obj(vec![
            ("namespace", s(ns)),
            ("window", window_json(from, now_ms)),
            ("byToken", JsonValue::Array(by_token)),
        ]))
    }
}
