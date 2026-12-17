use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use aclp::events::{ModelCompletion, ModelFinishedParams, ModelOutput, ModelRef, Usage};
use serde_json::{Map, Number, Value, json};

use crate::types::{AclpEvent, HookMessage};

const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecord {
    pub id: Option<String>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
}

#[must_use]
pub fn non_neg_u64(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

fn read_jsonl_objects(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(pre_meta) = fs::metadata(path) else {
        return Vec::new();
    };
    if !pre_meta.is_file() || pre_meta.len() > MAX_TRANSCRIPT_BYTES {
        return Vec::new();
    }
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_TRANSCRIPT_BYTES {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_TRANSCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Vec::new();
    }
    if (bytes.len() as u64) > MAX_TRANSCRIPT_BYTES {
        return Vec::new();
    }
    let Ok(raw) = String::from_utf8(bytes) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|val| match val {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .collect()
}

fn is_prompt_content(content: Option<&Value>) -> bool {
    match content {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => {
            let mut has_text = false;
            for item in items {
                match item {
                    Value::String(s) if !s.trim().is_empty() => {
                        has_text = true;
                    }
                    Value::Object(obj) => match obj.get("type").and_then(Value::as_str) {
                        Some("tool_result") => return false,
                        None | Some("text")
                            if obj
                                .get("text")
                                .or_else(|| obj.get("content"))
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.trim().is_empty()) =>
                        {
                            has_text = true;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            has_text
        }
        _ => false,
    }
}

fn is_prompt_line(entry: &Map<String, Value>) -> bool {
    if entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        || entry.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
    {
        return false;
    }
    if entry.get("type").and_then(Value::as_str) == Some("user") {
        let Some(message) = entry.get("message").and_then(Value::as_object) else {
            return false;
        };
        return is_prompt_content(message.get("content"));
    }
    if entry.get("type").is_none() && entry.get("role").and_then(Value::as_str) == Some("user") {
        return is_prompt_content(entry.get("content").or_else(|| entry.get("text")));
    }
    false
}

#[must_use]
pub fn claude_turn_usage(path: &Path) -> Vec<UsageRecord> {
    let entries = read_jsonl_objects(path);
    let mut start = 0usize;
    for (idx, entry) in entries.iter().enumerate() {
        if is_prompt_line(entry) {
            start = idx + 1;
        }
    }

    let mut ordered: Vec<(String, UsageRecord)> = Vec::new();
    for entry in &entries[start..] {
        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = entry.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            continue;
        };
        let id = message
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("line-{}", ordered.len()));
        let model = message
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let cached = non_neg_u64(usage.get("cache_read_input_tokens"));
        let cache_write = non_neg_u64(usage.get("cache_creation_input_tokens"));
        let input_tokens = non_neg_u64(usage.get("input_tokens")) + cache_write + cached;
        let output_tokens = non_neg_u64(usage.get("output_tokens"));
        let record = UsageRecord {
            id: Some(id.clone()),
            model,
            input_tokens,
            output_tokens,
            cached_input_tokens: cached,
            cache_write_tokens: cache_write,
        };
        if let Some((_, slot)) = ordered.iter_mut().find(|(k, _)| k == &id) {
            *slot = record;
        } else {
            ordered.push((id, record));
        }
    }

    ordered.into_iter().map(|(_, r)| r).collect()
}

#[must_use]
pub fn codex_turn_usage(path: &Path) -> Vec<UsageRecord> {
    let entries = read_jsonl_objects(path);
    let mut out = Vec::new();
    let mut model: Option<String> = None;

    for entry in &entries {
        let payload = entry.get("payload").and_then(Value::as_object);
        let entry_type = entry.get("type").and_then(Value::as_str);

        if entry_type == Some("turn_context")
            && let Some(m) = payload.and_then(|p| p.get("model")).and_then(Value::as_str)
        {
            model = Some(m.to_owned());
        }

        if entry_type != Some("event_msg") {
            continue;
        }

        let Some(payload) = payload else {
            continue;
        };

        let payload_type = payload.get("type").and_then(Value::as_str);
        if payload_type == Some("user_message") {
            out.clear();
        }

        if payload_type == Some("token_count")
            && let Some(usage) = payload
                .get("info")
                .and_then(Value::as_object)
                .and_then(|info| info.get("last_token_usage"))
                .and_then(Value::as_object)
        {
            out.push(UsageRecord {
                id: None,
                model: model.clone(),
                input_tokens: non_neg_u64(usage.get("input_tokens")),
                output_tokens: non_neg_u64(usage.get("output_tokens")),
                cached_input_tokens: non_neg_u64(usage.get("cached_input_tokens")),
                cache_write_tokens: non_neg_u64(usage.get("cache_write_input_tokens")),
            });
        }
    }

    out
}

fn trimmed_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn transcript_content_text(value: Option<&Value>) -> Option<String> {
    if let Some(direct) = trimmed_str(value) {
        return Some(direct);
    }
    let items = value?.as_array()?;
    let parts: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s.as_str()),
            Value::Object(part) => {
                let block_type = part.get("type").and_then(Value::as_str);
                matches!(block_type, None | Some("text" | "output_text"))
                    .then(|| {
                        part.get("text")
                            .or_else(|| part.get("content"))
                            .and_then(Value::as_str)
                    })
                    .flatten()
            }
            _ => None,
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn assistant_entry_text_and_id(entry: &Map<String, Value>) -> Option<(Option<String>, String)> {
    if entry.get("type").and_then(Value::as_str) == Some("assistant") {
        let message = entry.get("message").and_then(Value::as_object)?;
        let text = transcript_content_text(message.get("content"))
            .or_else(|| trimmed_str(message.get("text")))?;
        let id = trimmed_str(message.get("id"));
        return Some((id, text));
    }
    if entry.get("role").and_then(Value::as_str) == Some("assistant") {
        let text = transcript_content_text(entry.get("content"))
            .or_else(|| trimmed_str(entry.get("text")))?;
        let id = trimmed_str(entry.get("id"));
        return Some((id, text));
    }
    None
}

fn claude_last_assistant_text_entries(entries: &[Map<String, Value>]) -> Option<String> {
    let mut start = 0usize;
    for (idx, entry) in entries.iter().enumerate() {
        if is_prompt_line(entry) {
            start = idx + 1;
        }
    }

    let mut target_id: Option<String> = None;
    let mut chunks_rev: Vec<String> = Vec::new();
    for entry in entries[start..].iter().rev() {
        let Some((id, text)) = assistant_entry_text_and_id(entry) else {
            continue;
        };
        match (&target_id, id) {
            (None, Some(msg_id)) => {
                target_id = Some(msg_id);
                chunks_rev.push(text);
            }
            (None, None) => {
                return Some(text);
            }
            (Some(wanted), Some(msg_id)) if wanted == &msg_id => {
                chunks_rev.push(text);
            }
            (Some(_), _) => break,
        }
    }

    if chunks_rev.is_empty() {
        return None;
    }
    chunks_rev.reverse();
    let mut combined: Vec<String> = Vec::new();
    for chunk in chunks_rev {
        if let Some(prev) = combined.last_mut() {
            if *prev == chunk {
                continue;
            }
            if chunk.starts_with(prev.as_str()) {
                *prev = chunk;
                continue;
            }
        }
        combined.push(chunk);
    }
    (!combined.is_empty()).then(|| combined.join("\n"))
}

fn codex_last_assistant_text_entries(entries: &[Map<String, Value>]) -> Option<String> {
    let mut last_text: Option<String> = None;

    for entry in entries {
        let entry_type = entry.get("type").and_then(Value::as_str);
        let payload = entry.get("payload").and_then(Value::as_object);

        if entry_type == Some("event_msg")
            && let Some(p) = payload
        {
            match p.get("type").and_then(Value::as_str) {
                Some("user_message") => {
                    last_text = None;
                }
                Some("agent_message") => {
                    if let Some(text) = transcript_content_text(p.get("message"))
                        .or_else(|| transcript_content_text(p.get("text")))
                    {
                        last_text = Some(text);
                    }
                }
                Some("task_complete") => {
                    if let Some(text) = transcript_content_text(p.get("last_agent_message"))
                        .or_else(|| transcript_content_text(p.get("message")))
                    {
                        last_text = Some(text);
                    }
                }
                _ => {}
            }
            continue;
        }

        if entry_type == Some("response_item")
            && let Some(p) = payload
            && p.get("type").and_then(Value::as_str) == Some("message")
        {
            match p.get("role").and_then(Value::as_str) {
                Some("user") => {
                    last_text = None;
                }
                Some("assistant") => {
                    if let Some(text) = transcript_content_text(p.get("content"))
                        .or_else(|| trimmed_str(p.get("text")))
                    {
                        last_text = Some(text);
                    }
                }
                _ => {}
            }
        }
    }

    last_text
}

fn antigravity_last_assistant_text_entries(entries: &[Map<String, Value>]) -> Option<String> {
    let mut last_text: Option<String> = None;

    for entry in entries {
        let entry_type = entry.get("type").and_then(Value::as_str);
        let source = entry.get("source").and_then(Value::as_str);

        if entry_type == Some("USER_INPUT") || source == Some("USER") {
            last_text = None;
            continue;
        }

        if entry_type == Some("PLANNER_RESPONSE")
            && let Some(text) = transcript_content_text(entry.get("response"))
                .or_else(|| transcript_content_text(entry.get("content")))
                .or_else(|| trimmed_str(entry.get("text")))
                .or_else(|| transcript_content_text(entry.get("message")))
        {
            last_text = Some(text);
        }
    }

    last_text
}

#[must_use]
pub fn transcript_last_assistant_text(path: &Path) -> Option<String> {
    let entries = read_jsonl_objects(path);
    claude_last_assistant_text_entries(&entries)
        .or_else(|| codex_last_assistant_text_entries(&entries))
        .or_else(|| antigravity_last_assistant_text_entries(&entries))
}

#[must_use]
pub fn usage_messages(
    session_id: &str,
    usages: Vec<UsageRecord>,
    agent_id: Option<&str>,
) -> Vec<HookMessage> {
    usages
        .into_iter()
        .map(|u| {
            HookMessage::new(
                AclpEvent::ModelFinished(ModelFinishedParams {
                    session_id: session_id.to_owned(),
                    run_id: None,
                    agent_id: agent_id.map(str::to_owned),
                    model: u.model.map(|name| ModelRef {
                        name,
                        provider: None,
                    }),
                    model_call_id: u.id,
                    outcome: ModelCompletion::Succeeded {
                        output: (u.cache_write_tokens > 0).then(|| ModelOutput {
                            content: Vec::new(),
                            structured_content: Some(
                                json!({ "cacheWriteInputTokens": u.cache_write_tokens }),
                            ),
                            calls: None,
                        }),
                    },
                    usage: Some(Usage {
                        input_tokens: Some(Number::from(u.input_tokens)),
                        output_tokens: Some(Number::from(u.output_tokens)),
                        cached_input_tokens: Some(Number::from(u.cached_input_tokens)),
                    }),
                }),
                false,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn write_temp_jsonl(tag: &str, body: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "aclp-transcript-{tag}-{}-{id}.jsonl",
            std::process::id()
        ));
        if let Err(err) = fs::write(&path, body) {
            panic!("write transcript failed: {err}");
        }
        path
    }

    #[test]
    fn claude_transcript_ignores_tool_result_with_trailing_reminder_text_and_merges_streamed_blocks()
     {
        let path = write_temp_jsonl(
            "claude-streamed",
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Fix routing\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_1\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"Inspecting...\"}],\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_1\",\"content\":[{\"type\":\"text\",\"text\":\"Investigated session.rs.\"}],\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_1\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Edit\",\"input\":{}}]}}\n",
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\",\"content\":\"ok\"},{\"type\":\"text\",\"text\":\"<system-reminder>hook note</system-reminder>\"}]}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_2\",\"content\":[{\"type\":\"text\",\"text\":\"Fixed workspace routing.\"}],\"usage\":{\"input_tokens\":12,\"output_tokens\":8}}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_2\",\"content\":[{\"type\":\"text\",\"text\":\"Fixed workspace routing.\"}],\"usage\":{\"input_tokens\":12,\"output_tokens\":8}}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_2\",\"content\":[{\"type\":\"text\",\"text\":\"All regression tests pass.\"}],\"usage\":{\"input_tokens\":12,\"output_tokens\":15}}}\n"
            ),
        );

        let usage = claude_turn_usage(&path);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].id.as_deref(), Some("msg_1"));
        assert_eq!(usage[1].id.as_deref(), Some("msg_2"));
        assert_eq!(
            transcript_last_assistant_text(&path).as_deref(),
            Some("Fixed workspace routing.\nAll regression tests pass.")
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn claude_transcript_deduplicates_cumulative_snapshots_and_handles_tool_result_after_text() {
        let path = write_temp_jsonl(
            "claude-snapshot",
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Check logs\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_snap\",\"content\":[{\"type\":\"text\",\"text\":\"Found\"}]}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_snap\",\"content\":[{\"type\":\"text\",\"text\":\"Found two issues in capture.\"}]}}\n",
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_2\",\"content\":\"done\"},{\"type\":\"text\",\"text\":\"<system-reminder>post tool</system-reminder>\"}]}}\n"
            ),
        );

        assert_eq!(
            transcript_last_assistant_text(&path).as_deref(),
            Some("Found two issues in capture.")
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn flat_transcript_respects_user_turn_boundary_and_keeps_shorter_follow_up_chunks() {
        let boundary_path = write_temp_jsonl(
            "flat-boundary",
            concat!(
                "{\"role\":\"user\",\"content\":\"First question\"}\n",
                "{\"role\":\"assistant\",\"content\":\"First answer\"}\n",
                "{\"role\":\"user\",\"content\":\"Second question\"}\n"
            ),
        );
        assert_eq!(transcript_last_assistant_text(&boundary_path), None);

        let follow_up_path = write_temp_jsonl(
            "shorter-chunk",
            concat!(
                "{\"role\":\"user\",\"content\":\"Run checks\"}\n",
                "{\"role\":\"assistant\",\"id\":\"m-short\",\"content\":\"Done with phase 1.\"}\n",
                "{\"role\":\"assistant\",\"id\":\"m-short\",\"content\":\"Done\"}\n"
            ),
        );
        assert_eq!(
            transcript_last_assistant_text(&follow_up_path).as_deref(),
            Some("Done with phase 1.\nDone")
        );

        let _ = fs::remove_file(&boundary_path);
        let _ = fs::remove_file(&follow_up_path);
    }

    #[test]
    fn non_regular_paths_are_rejected_without_reading() {
        let dir = std::env::temp_dir();
        assert!(read_jsonl_objects(&dir).is_empty());
        assert_eq!(transcript_last_assistant_text(&dir), None);
        #[cfg(unix)]
        {
            assert!(read_jsonl_objects(Path::new("/dev/null")).is_empty());
            assert_eq!(transcript_last_assistant_text(Path::new("/dev/null")), None);
        }
    }
}
