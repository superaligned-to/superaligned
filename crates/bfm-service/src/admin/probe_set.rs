use serde_json::Value;

use super::eff::{n, obj, s};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub id: String,
    pub prompt: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeSetError(pub String);

impl std::fmt::Display for ProbeSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProbeSetError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedProbeSet {
    pub probes: Vec<Probe>,
    pub present: bool,
    pub reason: Option<String>,
}

fn kind(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn path_json(path: &[Value]) -> Value {
    Value::Array(path.to_vec())
}

fn invalid_type(expected: &str, got: Option<&Value>, path: &[Value]) -> Value {
    let received = kind(got);
    let message = if received == "undefined" {
        "Required".to_owned()
    } else {
        format!("Expected {expected}, received {received}")
    };
    obj(vec![
        ("code", s("invalid_type")),
        ("expected", s(expected)),
        ("received", s(received)),
        ("path", path_json(path)),
        ("message", s(message)),
    ])
}

fn too_small(ty: &str, path: &[Value]) -> Value {
    let message = if ty == "string" {
        "String must contain at least 1 character(s)"
    } else {
        "Array must contain at least 1 element(s)"
    };
    obj(vec![
        ("code", s("too_small")),
        ("minimum", n(1.0)),
        ("type", s(ty)),
        ("inclusive", Value::Bool(true)),
        ("exact", Value::Bool(false)),
        ("path", path_json(path)),
        ("message", s(message)),
    ])
}

fn text_field(
    parent: &Value,
    key: &str,
    path: &[Value],
    issues: &mut Vec<Value>,
) -> Option<String> {
    let mut p = path.to_vec();
    p.push(s(key));
    match parent.get(key) {
        Some(Value::String(t)) if !t.is_empty() => Some(t.clone()),
        Some(Value::String(_)) => {
            issues.push(too_small("string", &p));
            None
        }
        other => {
            issues.push(invalid_type("string", other, &p));
            None
        }
    }
}

fn validate(parsed: &Value) -> Result<Vec<Probe>, Vec<Value>> {
    let mut issues = Vec::new();
    if !matches!(parsed, Value::Object(_)) {
        issues.push(invalid_type("object", Some(parsed), &[]));
        return Err(issues);
    }
    let path = vec![s("probes")];
    let Some(Value::Array(items)) = parsed.get("probes") else {
        issues.push(invalid_type("array", parsed.get("probes"), &path));
        return Err(issues);
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut ip = path.clone();
        ip.push(n(i as f64));
        if !matches!(item, Value::Object(_)) {
            issues.push(invalid_type("object", Some(item), &ip));
            continue;
        }
        let id = text_field(item, "id", &ip, &mut issues);
        let prompt = text_field(item, "prompt", &ip, &mut issues);
        let note = match item.get("note") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) => Some(t.clone()),
            other => {
                let mut np = ip.clone();
                np.push(s("note"));
                issues.push(invalid_type("string", other, &np));
                None
            }
        };
        if let (Some(id), Some(prompt)) = (id, prompt) {
            out.push(Probe { id, prompt, note });
        }
    }
    if items.is_empty() {
        issues.push(too_small("array", &path));
    }
    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

pub fn load_probe_set(path: Option<&str>) -> Result<LoadedProbeSet, ProbeSetError> {
    let absent = |reason: String| {
        Ok(LoadedProbeSet {
            probes: Vec::new(),
            present: false,
            reason: Some(reason),
        })
    };
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
        return absent("no probe set is configured".to_owned());
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return absent(format!("no probe set at {path}"));
    };
    let parsed = serde_json::from_str::<Value>(&raw)
        .map_err(|e| ProbeSetError(format!("probe set at {path} is not valid JSON: {e}")))?;
    let probes = validate(&parsed).map_err(|issues| {
        ProbeSetError(format!(
            "probe set at {path} does not match the schema: {}",
            serde_json::to_string_pretty(&Value::Array(issues)).unwrap_or_default()
        ))
    })?;
    let mut seen: Vec<&str> = Vec::new();
    for p in &probes {
        if seen.contains(&p.id.as_str()) {
            return Err(ProbeSetError(format!(
                "probe set has two probes named {}",
                p.id
            )));
        }
        seen.push(&p.id);
    }
    Ok(LoadedProbeSet {
        probes,
        present: true,
        reason: None,
    })
}
