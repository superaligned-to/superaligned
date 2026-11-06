use serde_json::{Number, Value};

use super::event::Event;
use super::initialize::{Grants, Limits, Residency, ServerIdentity};
use super::primitives::{Boundary, EventType, Id, Profile, Scope, ScopeKind};
use super::resolve::ResolveParams;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedConnection {
    pub connection_id: Id,
    pub installation_id: Id,
    pub version: String,
    pub server: ServerIdentity,
    pub grants: Grants,
    pub boundaries: Vec<Boundary>,
    pub profiles: Vec<Profile>,
    pub limits: Limits,
    pub residency: Residency,
}

pub fn same_scope(a: &Scope, b: &Scope) -> bool {
    a.kind == b.kind && a.id == b.id
}

pub fn resolve_authorized(req: &ResolveParams, conn: &NegotiatedConnection) -> bool {
    let fields = &conn.grants.input_fields;
    req.connection_id == conn.connection_id
        && conn.boundaries.contains(&req.boundary)
        && conn.grants.scopes.iter().any(|s| same_scope(s, &req.scope))
        && (req.scope.kind != ScopeKind::Session || req.scope.id == req.session_id)
        && req.input.fields().iter().all(|f| fields.contains(f))
        && req.truncations.iter().all(|t| fields.contains(&t.field))
}

pub fn event_authorized(
    event: &Event,
    conn: &NegotiatedConnection,
    binding: Option<&Scope>,
) -> bool {
    let fields = &conn.grants.input_fields;
    conn.profiles.contains(&Profile::EventsV1)
        && conn.grants.events.contains(&event.event_type)
        && conn.grants.scopes.iter().any(|s| match s.kind {
            ScopeKind::Session => s.id == event.session_id,
            ScopeKind::Project => binding.is_some_and(|b| same_scope(s, b)),
        })
        && (event.data.outcome.is_none() || event.event_type == EventType::ToolCompleted)
        && event.data.input.fields().iter().all(|f| fields.contains(f))
        && event.truncations.iter().all(|t| fields.contains(&t.field))
}

pub fn item_scope_authorized(scope: &Scope, req: &ResolveParams) -> bool {
    same_scope(scope, &req.scope)
        || (scope.kind == ScopeKind::Session && scope.id == req.session_id)
}

pub fn canonical_value(val: &Value) -> String {
    match val {
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_value).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            let parts: Vec<String> = entries
                .into_iter()
                .map(|(k, v)| format!("{}:{}", json_string(k), canonical_value(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::String(s) => json_string(s),
        Value::Number(n) => js_number(n),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_owned(),
    }
}

fn json_string(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

fn js_number(n: &Number) -> String {
    let Some(f) = n.as_f64() else {
        return n.to_string();
    };

    if f == 0.0 {
        return "0".to_owned();
    }

    let sci = format!("{:e}", f.abs());
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits = mant.replace('.', "");
    let k = digits.len() as i64;
    let n = exp.parse::<i64>().unwrap_or(0) + 1;

    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        let m = if k == 1 {
            digits.clone()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        format!("{m}e{sign}{}", e.abs())
    };

    if f < 0.0 { format!("-{body}") } else { body }
}
