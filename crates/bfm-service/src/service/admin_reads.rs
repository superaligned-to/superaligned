//! Admin reads over the ingest log and the recall log.

use std::collections::BTreeMap;

use bfm_core::access::{Admin, CatalogPermit, Permit, Read};
use bfm_core::base64url::{base64_url_decode, base64_url_encode};
use bfm_core::json::{num, ser};
use bfm_core::temporal::{iso_instant, parse_instant};
use bfm_store::port::StorageLike;
use serde_json::{Map, Value};

use crate::activity::{ActivityError, ActivityRequest, activity_filters, read_activity};
use crate::admin::eff::{n, obj, s};
use crate::ingest_log::{
    BUFFER_VERDICTS, LOG_STAGES, LOG_VERDICTS, LogEntry, LogMatch, REJECT_REASONS, log_matches,
    read_dropped_appends, read_log_since, read_log_tail,
};
use crate::recall::log::{
    RecallLogEntry, RecallMatch, decode_cursor, matches_recall_entry, page_recall_log,
    read_recall_log_tail,
};

use crate::fault::Fault;

pub(crate) const LOG_SLICE_MAX: f64 = 1000.0;

use super::MemoryService;
use super::settings::Eff;
const LOG_SLICE_DEFAULT: f64 = 200.0;
const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;
const DEFAULT_WINDOW_HOURS: f64 = 24.0;
const BASELINE_DAYS: f64 = 7.0;

const LOG_SCAN_ROWS: usize = 20_000;

#[derive(serde::Serialize, serde::Deserialize)]
struct LogCursor {
    at: String,
    skip: usize,
    scope: String,
}

fn encode_log_cursor(c: &LogCursor) -> String {
    base64_url_encode(serde_json::to_string(c).unwrap_or_default().as_bytes())
}

fn decode_log_cursor(raw: &str) -> Option<LogCursor> {
    serde_json::from_str(&base64_url_decode(raw).ok()?).ok()
}

#[derive(Clone, Debug, Default)]
pub struct IngestLogIn {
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
pub struct RecallLogIn {
    pub token_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<f64>,
}

fn text_of(v: f64) -> String {
    num(v).to_string()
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
        return Ok((LOG_SLICE_DEFAULT, false));
    };
    if !req.is_finite() || req.fract() != 0.0 || req < 1.0 {
        return Err(Fault::bad_request(
            "limit takes a whole number of entries, at least 1",
        ));
    }
    if req > LOG_SLICE_MAX {
        return Ok((LOG_SLICE_MAX, true));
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
    let ceiling = eff.num("ingest_log_max_age_days") * 24.0;
    let Some(req) = requested else {
        return Ok(DEFAULT_WINDOW_HOURS.min(ceiling));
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

fn at_ms(entry: &LogEntry) -> f64 {
    parse_instant(&entry.at).unwrap_or(f64::NAN)
}

fn counts_json(keys: &[&str], counts: &BTreeMap<String, f64>) -> Value {
    Value::Object(
        keys.iter()
            .map(|k| ((*k).to_owned(), n(counts.get(*k).copied().unwrap_or(0.0))))
            .collect(),
    )
}

fn summarize_ingest(
    entries: &[LogEntry],
    window: (f64, f64),
    dropped: f64,
    base_arrived: f64,
) -> Map<String, Value> {
    let (from, to) = window;
    let mut verdicts: BTreeMap<String, f64> = BTreeMap::new();
    let mut rejected: BTreeMap<String, f64> = BTreeMap::new();
    let days = days_of(from, to);
    let mut per_day: BTreeMap<String, f64> = days.iter().map(|d| (d.clone(), 0.0)).collect();
    let mut observed: BTreeMap<String, f64> = days.iter().map(|d| (d.clone(), 0.0)).collect();
    let (mut observations, mut extractions, mut facts, mut stage_errors) = (0.0, 0.0, 0.0, 0.0);
    let mut written = 0.0;
    let mut last_at: Option<String> = None;
    let mut last_ms = f64::NEG_INFINITY;
    for e in entries {
        let t = at_ms(e);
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
        Value::Array(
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
        ("lastWriteAt".to_owned(), last_at.map_or(Value::Null, s)),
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
        ("baselineObservations".to_owned(), n(base_arrived)),
    ];
    out.push(("writtenPerDay".to_owned(), series(&per_day, "written")));
    out.push(("observedPerDay".to_owned(), series(&observed, "observed")));
    out.into_iter().collect()
}

fn window_json(from: f64, to: f64) -> Value {
    obj(vec![("from", s(iso(from))), ("to", s(iso(to)))])
}

fn activity_fault(err: ActivityError) -> Fault {
    match err {
        ActivityError::BadRequest(m) => Fault::bad_request(m),
        ActivityError::Cursor(m) => Fault::cursor_invalid(m),
        ActivityError::Forbidden(m) => Fault::service(crate::fault::ServiceCode::Forbidden, m),
        ActivityError::Store(e) => Fault::from(e),
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// The ingest funnel of the graph. The `backup` block describes the
    /// deployment, so only a caller with catalog `admin` gets it.
    pub async fn ingest_health(
        &self,
        p: Permit<'_, Read>,
        admin: Option<CatalogPermit<'_, Admin>>,
        hours: Option<f64>,
    ) -> Result<Value, Fault> {
        let eff = &self.settings;
        let ns = p.graph().as_str().to_owned();
        let hours = window_hours(eff, hours)?;
        let now_ms = parse_instant(&self.now()).unwrap_or(0.0);
        let to = now_ms;
        let from = now_ms - hours * HOUR_MS;
        let base_from = from - BASELINE_DAYS * DAY_MS;
        let entries = read_log_since(&self.data_dir, &ns, from).await?;
        let rollup = crate::ingest_log::stats::ingest(&self.data_dir, &ns).await?;
        let base_arrived =
            crate::ingest_log::stats::ingest_window(&self.data_dir, &ns, &rollup, base_from, from)
                .await?
                .arrived as f64;
        let dropped = read_dropped_appends(&self.data_dir, &ns).await?;
        let mut out = vec![
            ("namespace".to_owned(), s(ns.clone())),
            ("window".to_owned(), window_json(from, to)),
            ("baseline".to_owned(), window_json(base_from, from)),
        ];
        out.extend(summarize_ingest(
            &entries,
            (from, to),
            dropped,
            base_arrived,
        ));
        if admin.is_some() {
            let sink = crate::backup::sink_of_settings(
                eff.str("backup_driver"),
                eff.str("backup_dir"),
                &self.data_dir.to_string_lossy(),
            );
            out.push((
                "backup".to_owned(),
                crate::backup::health(sink, now_ms).await,
            ));
        }
        out.push(("queue".to_owned(), self.queue_health().await));
        Ok(Value::Object(out.into_iter().collect()))
    }

    /// A page of the graph's ingest log: the caller's own entries, or every
    /// principal's for a caller with catalog `admin`.
    pub async fn ingest_log(
        &self,
        p: Permit<'_, Read>,
        admin: Option<CatalogPermit<'_, Admin>>,
        req: &IngestLogIn,
    ) -> Result<Value, Fault> {
        let ns = p.graph().as_str().to_owned();
        let own = p.actor().origin().token;
        let (limit, clamped) = slice_limit(req.limit)?;
        let limit = limit as usize;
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
            one_of("stage", v, &LOG_STAGES)?;
        }
        if let Some(v) = &req.reason {
            one_of("reason", v, &LOG_VERDICTS)?;
        }
        if let Some(v) = &req.token_id {
            identity_filter("tokenId", v)?;
            if admin.is_none() {
                return Err(Fault::service(
                    crate::fault::ServiceCode::Forbidden,
                    "tokenId filtering requires catalog scope admin",
                ));
            }
        }
        let filter = LogMatch {
            stage: req.stage.clone(),
            verdict: req.reason.clone(),
            session: req.session.clone(),
            token_id: match admin {
                Some(_) => req.token_id.clone(),
                None => Some(own.clone()),
            },
            since,
            until,
            limit: usize::MAX,
        };
        let mut scope_parts: Vec<(String, Value)> = Vec::new();
        for (k, v) in [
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
        let scope = crate::sha1::sha1_hex(
            format!(
                "{own}:{ns}:{}",
                Value::Object(scope_parts.into_iter().collect())
            )
            .as_bytes(),
        );
        let cursor = req
            .cursor
            .as_deref()
            .map(|raw| {
                decode_log_cursor(raw)
                    .filter(|c| c.scope == scope)
                    .ok_or_else(|| {
                        Fault::cursor_invalid("cursor is not one this log issued for these filters")
                    })
            })
            .transpose()?;
        let at_or_before = |e: &LogEntry| cursor.as_ref().is_none_or(|c| e.at <= c.at);
        let skip = cursor.as_ref().map_or(0, |c| c.skip);
        let truncated = |rows: &[LogEntry]| {
            rows.iter().filter(|e| at_or_before(e)).count() >= skip + LOG_SCAN_ROWS
        };
        let mut rows = match since {
            Some(ms) => read_log_since(&self.data_dir, &ns, ms).await?,
            None => {
                let mut rows = read_log_tail(&self.data_dir, &ns, |rows| {
                    truncated(rows)
                        || rows
                            .iter()
                            .zip(log_matches(rows, &filter))
                            .filter(|(e, keep)| *keep && at_or_before(e))
                            .count()
                            > skip + limit
                })
                .await?;
                rows.reverse();
                rows
            }
        };
        let more_on_disk = since.is_none() && truncated(&rows);
        rows.sort_by(|a, b| b.at.cmp(&a.at));
        let keep = log_matches(&rows, &filter);
        let start = cursor.as_ref().map_or(0, |c| {
            let newer = rows.iter().take_while(|e| e.at > c.at).count();
            newer
                + c.skip
                    .min(rows[newer..].iter().take_while(|e| e.at == c.at).count())
        });
        let mut items: Vec<Value> = Vec::new();
        let mut last = None;
        for (i, e) in rows.iter().enumerate().skip(start) {
            if items.len() == limit {
                break;
            }
            last = Some(i);
            if keep[i] {
                items.push(ser(e));
            }
        }
        let rest = last.map_or(start, |i| i + 1);
        let next = last
            .filter(|_| more_on_disk || keep[rest..].contains(&true))
            .map(|i| {
                let at = rows[i].at.clone();
                let skip = rows[..=i].iter().filter(|e| e.at == at).count();
                encode_log_cursor(&LogCursor { at, skip, scope })
            });
        Ok(obj(vec![
            ("namespace", s(ns)),
            ("items", Value::Array(items)),
            ("nextCursor", next.map_or(Value::Null, s)),
            ("limit", n(limit as f64)),
            ("clamped", Value::Bool(clamped)),
        ]))
    }

    /// A page of the graph's recall log, under the rule of
    /// [`MemoryService::ingest_log`].
    pub async fn recall_log(
        &self,
        p: Permit<'_, Read>,
        admin: Option<CatalogPermit<'_, Admin>>,
        req: &RecallLogIn,
    ) -> Result<Value, Fault> {
        let ns = p.graph().as_str().to_owned();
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
            if admin.is_none() {
                return Err(Fault::service(
                    crate::fault::ServiceCode::Forbidden,
                    "tokenId filter is not authorized: catalog scope admin is required",
                ));
            }
            identity_filter("tokenId", v)?;
        }
        let cursor = match &req.cursor {
            None => None,
            Some(raw) => Some(
                decode_cursor(raw)
                    .ok_or_else(|| Fault::cursor_invalid("cursor is not one this list issued"))?,
            ),
        };
        let m = RecallMatch {
            token_id: match admin {
                Some(_) => req.token_id.clone(),
                None => Some(p.actor().origin().token),
            },
            session: None,
            since,
            until,
        };
        let all = read_recall_log_tail(&self.data_dir, &ns, |rows| {
            let matching: Vec<_> = rows
                .iter()
                .filter(|e| matches_recall_entry(e, &m))
                .cloned()
                .collect();
            page_recall_log(&matching, cursor.as_ref(), limit as usize)
                .cursor
                .is_some()
        })
        .await?;
        let matching: Vec<RecallLogEntry> = all
            .into_iter()
            .filter(|e| matches_recall_entry(e, &m))
            .collect();
        let page = page_recall_log(&matching, cursor.as_ref(), limit as usize);
        let rows: Vec<Value> = page.entries.iter().map(ser).collect();
        Ok(obj(vec![
            ("namespace", s(ns)),
            ("items", Value::Array(rows)),
            ("nextCursor", page.cursor.map_or(Value::Null, s)),
            ("limit", n(limit)),
            ("clamped", Value::Bool(clamped)),
        ]))
    }

    /// The graph's activity, under the rule of [`MemoryService::ingest_log`].
    pub async fn activity(
        &self,
        p: Permit<'_, Read>,
        admin: Option<CatalogPermit<'_, Admin>>,
        req: &ActivityRequest,
    ) -> Result<Value, Fault> {
        let now_ms = parse_instant(&self.now()).unwrap_or(0.0);
        let filters = activity_filters(req).map_err(activity_fault)?;
        if req.token_id.is_some() && admin.is_none() {
            return Err(Fault::service(
                crate::fault::ServiceCode::Forbidden,
                "tokenId filtering requires catalog scope admin",
            ));
        }
        let res = read_activity(&self.data_dir, p, admin, &filters, now_ms)
            .await
            .map_err(activity_fault)?;
        Ok(ser(&res))
    }
}
