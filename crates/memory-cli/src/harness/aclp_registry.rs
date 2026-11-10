use std::fs;
use std::os::unix::fs::PermissionsExt;

use memory_core::js_json::JsonValue;

use super::install::write_atomic;
use super::plan::{InstallError, path_join};

pub fn registry_path(home: &str) -> String {
    path_join(&[home, ".config", "aclp", "servers.json"])
}

fn text<'a>(v: &'a JsonValue, k: &str) -> Option<&'a str> {
    v.get(k).and_then(JsonValue::as_str)
}

pub fn is_stale_memory(entry: &JsonValue) -> bool {
    if text(entry, "id").or_else(|| text(entry, "name")) != Some("memory") {
        return false;
    }
    let Some(transport) = entry.get("manifest").and_then(|m| m.get("transport")) else {
        return false;
    };
    let args: Vec<&str> = transport
        .get("args")
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    text(transport, "type") == Some("stdio") && args == ["aclp", "serve"]
}

pub fn has_stale_memory(raw: &str) -> bool {
    JsonValue::from_json_str(raw)
        .ok()
        .and_then(|d| {
            d.get("servers")
                .and_then(JsonValue::as_array)
                .map(<[_]>::to_vec)
        })
        .is_some_and(|s| s.iter().any(is_stale_memory))
}

pub fn strip_stale_memory(raw: &str) -> Option<String> {
    let JsonValue::Object(root) = JsonValue::from_json_str(raw).ok()? else {
        return None;
    };
    let mut hit = false;
    let next: Vec<(String, JsonValue)> = root
        .into_iter()
        .map(|(k, v)| match (k.as_str(), v) {
            ("servers", JsonValue::Array(list)) => {
                let kept: Vec<JsonValue> = list
                    .into_iter()
                    .filter(|e| {
                        let stale = is_stale_memory(e);
                        hit |= stale;
                        !stale
                    })
                    .collect();
                (k, JsonValue::Array(kept))
            }
            (_, v) => (k, v),
        })
        .collect();
    hit.then(|| format!("{}\n", JsonValue::Object(next).to_json_pretty_string()))
}

pub fn remove_stale_memory(home: &str) -> Result<bool, InstallError> {
    let path = registry_path(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Ok(false);
    };
    let Some(next) = strip_stale_memory(&raw) else {
        return Ok(false);
    };
    let mode = fs::metadata(&path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    write_atomic(&path, &next, mode)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = r#"{"version":1,"servers":[
        {"id":"memory","manifest":{"transport":{"type":"stdio","command":"/b/memory","args":["aclp","serve"]}}},
        {"id":"endurance","manifest":{"transport":{"type":"http","url":"https://e.example/aclp"}}},
        {"name":"memory","endpoint":"http://127.0.0.1:8788/aclp"}
    ]}"#;

    fn dir(tag: &str) -> String {
        let d = std::env::temp_dir().join(format!("memory-reg-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".config/aclp")).unwrap_or_else(|e| panic!("{e}"));
        d.to_string_lossy().into_owned()
    }

    #[test]
    fn only_the_removed_stdio_entry_is_stale() {
        assert!(has_stale_memory(OLD));
        let next = strip_stale_memory(OLD).unwrap_or_default();
        assert!(!has_stale_memory(&next));
        assert!(next.contains("endurance"));
        assert!(next.contains("\"endpoint\""));
        assert!(!next.contains("\"serve\""));
        assert_eq!(strip_stale_memory(&next), None);
        assert_eq!(strip_stale_memory("not json"), None);
        assert!(!has_stale_memory(
            r#"{"servers":[{"id":"memory","endpoint":"x"}]}"#
        ));
    }

    #[test]
    fn removal_is_atomic_keeps_the_mode_and_is_a_noop_when_absent() {
        let home = dir("rm");
        assert!(!remove_stale_memory(&home).unwrap_or(true));
        let path = registry_path(&home);
        fs::write(&path, OLD).unwrap_or_else(|e| panic!("{e}"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(remove_stale_memory(&home).unwrap_or(false));
        let mode = fs::metadata(&path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o600);
        let raw = fs::read_to_string(&path).unwrap_or_default();
        assert!(raw.contains("endurance") && !has_stale_memory(&raw));
        assert!(!remove_stale_memory(&home).unwrap_or(true));
        let _ = fs::remove_dir_all(&home);
    }
}
