use serde_json::Value;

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
