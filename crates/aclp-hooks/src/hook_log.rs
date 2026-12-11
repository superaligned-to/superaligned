use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde_json::json;

use crate::paths::HookEnv;

pub const MAX_LOG_BYTES: u64 = 1_048_576;

const MAX_ERROR_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookRunOutcome {
    Ok,
    Failed,
    Denied,
}

impl HookRunOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Denied => "denied",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HookLogEntry<'a> {
    pub harness: &'a str,
    pub event: &'a str,
    pub server: &'a str,
    pub duration_ms: u128,
    pub outcome: HookRunOutcome,
    pub error: Option<&'a str>,
}

fn trim_log(path: &Path) -> std::io::Result<()> {
    let size = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(_) => return Ok(()),
    };
    if size < MAX_LOG_BYTES {
        return Ok(());
    }

    let bytes = fs::read(path)?;
    let keep = usize::try_from(MAX_LOG_BYTES / 2).unwrap_or(usize::MAX);
    let tail = &bytes[bytes.len().saturating_sub(keep)..];
    let start = tail.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);

    fs::write(path, &tail[start..])
}

fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    trim_log(path)?;

    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }

    options.open(path)?.write_all(line.as_bytes())
}

pub fn log_hook(env: &HookEnv, entry: &HookLogEntry<'_>) {
    let error: Option<String> = entry
        .error
        .map(|text| text.chars().take(MAX_ERROR_CHARS).collect());
    let line = json!({
        "timestamp": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "harness": entry.harness,
        "event": entry.event,
        "server": entry.server,
        "durationMs": u64::try_from(entry.duration_ms).unwrap_or(u64::MAX),
        "outcome": entry.outcome.as_str(),
        "error": error,
    });

    let _ = append_line(&env.hook_log_path(), &format!("{line}\n"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn temp_env(tag: &str) -> HookEnv {
        let dir = std::env::temp_dir().join(format!("aclp-hook-log-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        HookEnv::with_paths(&dir, &dir)
            .with_var("XDG_CONFIG_HOME", dir.join("cfg").to_string_lossy())
    }

    fn entry<'a>(outcome: HookRunOutcome, error: Option<&'a str>) -> HookLogEntry<'a> {
        HookLogEntry {
            harness: "claude-code",
            event: "UserPromptSubmit",
            server: "memory",
            duration_ms: 12,
            outcome,
            error,
        }
    }

    #[test]
    fn writes_one_json_line_with_the_shared_schema() {
        let env = temp_env("schema");

        log_hook(
            &env,
            &entry(HookRunOutcome::Failed, Some("deadline exceeded")),
        );
        log_hook(&env, &entry(HookRunOutcome::Ok, None));

        let raw = fs::read_to_string(env.hook_log_path())
            .unwrap_or_else(|err| panic!("read hook log failed: {err}"));
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| {
                serde_json::from_str(l)
                    .unwrap_or_else(|err| panic!("parse hook log line failed: {err}"))
            })
            .collect();

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["harness"], "claude-code");
        assert_eq!(lines[0]["event"], "UserPromptSubmit");
        assert_eq!(lines[0]["server"], "memory");
        assert_eq!(lines[0]["durationMs"], 12);
        assert_eq!(lines[0]["outcome"], "failed");
        assert_eq!(lines[0]["error"], "deadline exceeded");
        assert!(lines[0]["timestamp"].is_string());
        assert_eq!(lines[1]["outcome"], "ok");
        assert!(lines[1]["error"].is_null());
    }

    #[test]
    fn stays_bounded_and_keeps_whole_lines() {
        let env = temp_env("bounded");
        let long = "x".repeat(1_000);

        for _ in 0..3_000 {
            log_hook(&env, &entry(HookRunOutcome::Failed, Some(&long)));
        }

        let raw = fs::read_to_string(env.hook_log_path())
            .unwrap_or_else(|err| panic!("read hook log failed: {err}"));

        assert!(!raw.is_empty());
        assert!(raw.len() as u64 <= MAX_LOG_BYTES + 1_024);
        assert!(
            raw.lines()
                .all(|l| serde_json::from_str::<Value>(l).is_ok())
        );
    }

    #[test]
    fn truncates_long_errors() {
        let env = temp_env("truncate");
        let long = "y".repeat(2_000);

        log_hook(&env, &entry(HookRunOutcome::Failed, Some(&long)));

        let raw = fs::read_to_string(env.hook_log_path())
            .unwrap_or_else(|err| panic!("read hook log failed: {err}"));
        let Some(first_line) = raw.lines().next() else {
            panic!("expected a log line");
        };
        let line: Value = serde_json::from_str(first_line)
            .unwrap_or_else(|err| panic!("parse hook log line failed: {err}"));
        let Some(err_text) = line["error"].as_str() else {
            panic!("expected string error field");
        };

        assert_eq!(err_text.len(), MAX_ERROR_CHARS);
    }

    #[test]
    fn never_fails_when_the_path_is_unwritable() {
        let dir = std::env::temp_dir().join(format!("aclp-hook-log-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("mkdir failed: {err}");
        }
        if let Err(err) = fs::write(dir.join("cfg"), "not a directory") {
            panic!("write failed: {err}");
        }
        let env = HookEnv::with_paths(&dir, &dir)
            .with_var("XDG_CONFIG_HOME", dir.join("cfg").to_string_lossy());

        log_hook(&env, &entry(HookRunOutcome::Ok, None));
    }
}
