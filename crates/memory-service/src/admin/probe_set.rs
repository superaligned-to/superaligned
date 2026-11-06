use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;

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

fn kind(v: Option<&JsonValue>) -> &'static str {
    match v {
        None => "undefined",
        Some(JsonValue::Null) => "null",
        Some(JsonValue::Bool(_)) => "boolean",
        Some(JsonValue::Number(_)) => "number",
        Some(JsonValue::String(_)) => "string",
        Some(JsonValue::Array(_)) => "array",
        Some(JsonValue::Object(_)) => "object",
    }
}

fn path_json(path: &[JsonValue]) -> JsonValue {
    JsonValue::Array(path.to_vec())
}

fn invalid_type(expected: &str, got: Option<&JsonValue>, path: &[JsonValue]) -> JsonValue {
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

fn too_small(ty: &str, path: &[JsonValue]) -> JsonValue {
    let message = if ty == "string" {
        "String must contain at least 1 character(s)"
    } else {
        "Array must contain at least 1 element(s)"
    };
    obj(vec![
        ("code", s("too_small")),
        ("minimum", n(1.0)),
        ("type", s(ty)),
        ("inclusive", JsonValue::Bool(true)),
        ("exact", JsonValue::Bool(false)),
        ("path", path_json(path)),
        ("message", s(message)),
    ])
}

fn text_field(
    parent: &JsonValue,
    key: &str,
    path: &[JsonValue],
    issues: &mut Vec<JsonValue>,
) -> Option<String> {
    let mut p = path.to_vec();
    p.push(s(key));
    match parent.get(key) {
        Some(JsonValue::String(t)) if !t.is_empty() => Some(t.clone()),
        Some(JsonValue::String(_)) => {
            issues.push(too_small("string", &p));
            None
        }
        other => {
            issues.push(invalid_type("string", other, &p));
            None
        }
    }
}

fn validate(parsed: &JsonValue) -> Result<Vec<Probe>, Vec<JsonValue>> {
    let mut issues = Vec::new();
    if !matches!(parsed, JsonValue::Object(_)) {
        issues.push(invalid_type("object", Some(parsed), &[]));
        return Err(issues);
    }
    let path = vec![s("probes")];
    let Some(JsonValue::Array(items)) = parsed.get("probes") else {
        issues.push(invalid_type("array", parsed.get("probes"), &path));
        return Err(issues);
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let mut ip = path.clone();
        ip.push(n(i as f64));
        if !matches!(item, JsonValue::Object(_)) {
            issues.push(invalid_type("object", Some(item), &ip));
            continue;
        }
        let id = text_field(item, "id", &ip, &mut issues);
        let prompt = text_field(item, "prompt", &ip, &mut issues);
        let note = match item.get("note") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(t)) => Some(t.clone()),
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
    let Some(path) = path.filter(|p| !js_trim(p).is_empty()) else {
        return absent("no probe set is configured".to_owned());
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return absent(format!("no probe set at {path}"));
    };
    let parsed = JsonValue::from_json_str(&raw)
        .map_err(|e| ProbeSetError(format!("probe set at {path} is not valid JSON: {e}")))?;
    let probes = validate(&parsed).map_err(|issues| {
        ProbeSetError(format!(
            "probe set at {path} does not match the schema: {}",
            JsonValue::Array(issues).to_json_pretty_string()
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
