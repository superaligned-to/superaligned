//! Admin reads over the recall log.

use crate::core::access::{Admin, CatalogPermit, Permit, Read};
use crate::core::json::ser;
use crate::core::temporal::parse_instant;
use crate::store::port::StorageLike;
use serde_json::Value;

use crate::service::admin::eff::{n, obj, s};
use crate::service::fault::Fault;
use crate::service::recall::log::{
    RecallLogEntry, RecallMatch, decode_cursor, matches_recall_entry, page_recall_log,
    read_recall_log_tail,
};

use super::MemoryService;

pub(crate) const LOG_SLICE_MAX: f64 = 1000.0;
const LOG_SLICE_DEFAULT: f64 = 200.0;

#[derive(Clone, Debug, Default)]
pub struct RecallLogIn {
    pub token_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<f64>,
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

impl<S: StorageLike + 'static> MemoryService<S> {
    /// A page of the graph's recall log: the caller's own entries, or every
    /// principal's for a caller with catalog `admin`.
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
                    crate::service::fault::ServiceCode::Forbidden,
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
}
