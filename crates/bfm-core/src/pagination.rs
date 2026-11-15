//! Keyset pages.
//!
//! New items ahead of the cursor cannot duplicate earlier results: the cursor
//! carries the last key, not an offset, and is bound to its filters by a
//! fingerprint of the scope string, so reusing a cursor under different filters
//! refuses rather than paging into a different result set.
//!
//! Two conventions are stated rather than implied:
//!
//! - **Collation.** Node sorts with `String.prototype.localeCompare`, which is
//!   ICU collation, not code-unit order; the port compares code points. Every
//!   key shape the routes build — `<created>:<id>`, `<at>:<zero-padded
//!   sequence>`, lowercase namespace and id names — orders identically under
//!   both (asserted against `fixtures/wire/pagination-vectors.json`, which also
//!   records the two shapes where they differ: mixed case and punctuation
//!   order). No route reaches either of those, and the fixture keeps the
//!   difference visible if one ever appears.
//! - **`limit` coercion.** The limit arrives from a URL query string or a JSON
//!   body: a number or a numeric string (`"  50  "`, `"1e2"`) is accepted;
//!   a boolean, null, or anything else is refused. See `json::to_num`.

use crate::content_hash::compute_hash;
use crate::json::to_num;
use serde_json::Map;
use serde_json::Value;

/// The keyset page a request asked for, as it arrives: the limit and cursor are
/// raw request values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageRequest {
    pub limit: Option<Value>,
    pub cursor: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub total: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagingError {
    pub message: String,
    /// True when the cursor length check refused before decoding, which is the
    /// one refusal with its own message.
    pub invalid_length: bool,
}

impl std::fmt::Display for PagingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PagingError {}

impl PagingError {
    #[must_use]
    pub fn is_cursor(&self) -> bool {
        self.invalid_length || self.message == Self::invalid_cursor().message
    }

    fn bad_limit(max_limit: usize) -> Self {
        Self {
            message: format!("limit must be an integer from 1 to {max_limit}"),
            invalid_length: false,
        }
    }

    fn cursor_too_long() -> Self {
        Self {
            message: "Invalid page cursor".to_owned(),
            invalid_length: true,
        }
    }

    fn invalid_cursor() -> Self {
        Self {
            message: "Invalid page cursor for these filters".to_owned(),
            invalid_length: false,
        }
    }
}

fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// The scope fingerprint: the first 24 hex characters of SHA-256 over the scope
/// string.
#[must_use]
pub fn scope_fingerprint(scope: &str) -> String {
    compute_hash(scope).chars().take(24).collect()
}

fn encode_cursor(key: &str, fingerprint: &str) -> String {
    let mut value = Value::Object(Map::new());
    value["key"] = Value::String(key.to_owned());
    value["scope"] = Value::String(fingerprint.to_owned());
    crate::base64_url_encode(value.to_string().as_bytes())
}

fn decode_cursor(cursor: &str, fingerprint: &str) -> Result<String, PagingError> {
    let decoded = crate::base64_url_decode(cursor).map_err(|_| PagingError::invalid_cursor())?;
    let Ok(parsed) = serde_json::from_str::<Value>(&decoded) else {
        return Err(PagingError::invalid_cursor());
    };
    let key = parsed.get("key").and_then(Value::as_str);
    let scope = parsed.get("scope").and_then(Value::as_str);
    match (key, scope) {
        (Some(key), Some(scope)) if scope == fingerprint => Ok(key.to_owned()),
        _ => Err(PagingError::invalid_cursor()),
    }
}

/// `paginate`: the limit is validated, the cursor decoded and checked against
/// the scope fingerprint, and the sorted remainder paged after the cursor's key.
///
/// `descending` is the default; `max_limit` is 100 for most routes and 1000 for
/// the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageWindow {
    pub limit: usize,
    pub after: Option<String>,
    pub fingerprint: String,
}

impl PageWindow {
    #[must_use]
    pub fn cursor(&self, key: &str) -> String {
        encode_cursor(key, &self.fingerprint)
    }
}

pub fn page_window(
    request: &PageRequest,
    scope: &str,
    max_limit: usize,
) -> Result<PageWindow, PagingError> {
    let limit = match &request.limit {
        None => 50.0,
        Some(value) => to_num(value),
    };
    if !is_safe_integer(limit) || limit < 1.0 || limit > max_limit as f64 {
        return Err(PagingError::bad_limit(max_limit));
    }
    let limit = limit as usize;

    let fingerprint = scope_fingerprint(scope);
    let mut after: Option<String> = None;
    if let Some(cursor) = &request.cursor {
        let is_absent =
            cursor.as_str().is_some_and(|text| text.is_empty()) || matches!(cursor, Value::Null);
        if !is_absent {
            let Some(cursor) = cursor.as_str() else {
                return Err(PagingError::cursor_too_long());
            };
            if cursor.chars().count() > 4096 {
                return Err(PagingError::cursor_too_long());
            }
            after = Some(decode_cursor(cursor, &fingerprint)?);
        }
    }
    Ok(PageWindow {
        limit,
        after,
        fingerprint,
    })
}

pub fn paginate<T: Clone>(
    items: &[T],
    request: &PageRequest,
    scope: &str,
    key: impl Fn(&T) -> String,
    descending: bool,
    max_limit: usize,
) -> Result<Page<T>, PagingError> {
    let PageWindow {
        limit,
        after,
        fingerprint,
    } = page_window(request, scope, max_limit)?;

    let mut sorted: Vec<&T> = items.iter().collect();
    sorted.sort_by(|a, b| {
        let (a_key, b_key) = (key(a), key(b));
        if descending {
            b_key.cmp(&a_key)
        } else {
            a_key.cmp(&b_key)
        }
    });
    let remaining: Vec<&T> = match &after {
        None => sorted,
        Some(after) => sorted
            .into_iter()
            .filter(|item| {
                let item_key = key(item);
                if descending {
                    item_key.as_str() < after.as_str()
                } else {
                    item_key.as_str() > after.as_str()
                }
            })
            .collect(),
    };

    let selected: Vec<T> = remaining
        .iter()
        .take(limit)
        .map(|item| (*item).clone())
        .collect();
    let next_cursor = if remaining.len() > limit && !selected.is_empty() {
        let last_key = key(selected.last().unwrap_or(&selected[0]));
        Some(encode_cursor(&last_key, &fingerprint))
    } else {
        None
    };
    Ok(Page {
        items: selected,
        next_cursor,
        total: items.len(),
        limit,
    })
}

#[cfg(test)]
mod tests;
