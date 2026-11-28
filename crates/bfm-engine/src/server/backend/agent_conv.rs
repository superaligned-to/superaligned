use crate::core::json::num;
use crate::core::pagination::{PageRequest, paginate};
use crate::server::transport::ParsedUrl;
use serde_json::Value;

use crate::server::seam::{CURSOR_INVALID, Call, Fail, Out};

pub fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

pub fn n(v: f64) -> Value {
    num(v)
}

pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

pub fn bstr(body: &Value, k: &str) -> Option<String> {
    body.get(k).and_then(Value::as_str).map(str::to_owned)
}

pub fn braw(body: &Value, k: &str) -> Option<Value> {
    body.get(k).cloned()
}

pub fn bnum(body: &Value, k: &str) -> Option<f64> {
    body.get(k).and_then(Value::as_f64)
}

pub fn bflag(body: &Value, k: &str) -> bool {
    body.get(k).and_then(Value::as_bool) == Some(true)
}

pub fn qstr(url: &ParsedUrl, k: &str) -> Option<String> {
    url.get(k).map(str::to_owned)
}

pub fn form_escape(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn filters_of(url: &ParsedUrl) -> String {
    let mut pairs: Vec<(&String, &String)> = url
        .params()
        .iter()
        .filter(|(k, _)| k != "cursor" && k != "limit")
        .map(|(k, v)| (k, v))
        .collect();
    pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_escape(k), form_escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn page_json(items: Value, next: Option<String>, total: usize) -> Value {
    obj(vec![
        ("items", items),
        ("nextCursor", next.map_or(Value::Null, Value::String)),
        ("total", n(total as f64)),
    ])
}

pub fn list_response<T: Clone, P>(
    call: &Call<'_, P>,
    items: &[T],
    key: impl Fn(&T) -> String,
    descending: bool,
    wrap: impl Fn(&[T]) -> Value,
) -> Result<Out, Fail> {
    let scope = format!(
        "{}:{}:{}",
        call.access.actor.token,
        call.url.pathname,
        filters_of(call.url)
    );
    let req = PageRequest {
        limit: call.url.get("limit").map(s),
        cursor: call.url.get("cursor").map(s),
    };
    let page = paginate(items, &req, &scope, key, descending, 100).map_err(|err| {
        if err.is_cursor() {
            Fail::coded(400, CURSOR_INVALID, err.message)
        } else {
            Fail::range(err.message)
        }
    })?;
    Ok(Out::Json(page_json(
        wrap(&page.items),
        page.next_cursor,
        page.total,
    )))
}
