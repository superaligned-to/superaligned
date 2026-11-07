//! Telegram alarm delivery and the alarm vocabulary.
//!
//! Ported from `apps/server/src/telegram.ts`. Best-effort
//! delivery to Telegram over plain HTTP, following the two lessons the
//! original paid for: a wrong chat id answers `HTTP 400` with a JSON
//! `description` naming the actual problem, and a fetch failure interpolates
//! the request URL, which embeds the bot token. Discarding the first leaves an
//! operator with an unactionable status code; leaking the second puts the
//! secret in every log and in the stamped `lastError` itself.
//!
//! Alarms travel in the opposite direction from the ingest content they
//! describe. [`Alarm`] therefore admits counts, enumerated stage and reason
//! names, and timestamps, and nothing else: no observation text, no rejection
//! `detail` prose, no provider error string. The builders below exist so a
//! caller holding an error or a rejection cannot pass its prose along by
//! accident.
//!
//! `parse_mode` is left unset, so Telegram still auto-links but no interpolated
//! value can break a message by containing `_` or `<`. The API base and the
//! send timeout come from the environment rather than the config schema:
//! neither is an operator-facing setting, and a test needs to point the sender
//! at a stub instead of api.telegram.org.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use memory_core::js_json::JsonValue;
use memory_store::registry::{read_state, with_state_lock, write_state_file};

use crate::log_scrub::scrub_text;

pub const ALARM_KINDS: [&str; 6] = [
    "arrivals_stopped",
    "rejection_mix",
    "zero_yield",
    "stage_error",
    "correction_burst",
    "backup_stale",
];

pub const ALARM_METRICS: [&str; 7] = [
    "observations",
    "baselineObservations",
    "facts",
    "written",
    "rejected",
    "duplicateShare",
    "corrections",
];

/// One alarm. Absent fields are absent, exactly as the Node object spreads
/// them.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Alarm {
    pub kind: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(rename = "windowHours", skip_serializing_if = "Option::is_none")]
    pub window_hours: Option<f64>,
    #[serde(
        default,
        serialize_with = "pairs::serialize",
        deserialize_with = "pairs::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub metrics: Option<Vec<(String, f64)>>,
    #[serde(
        default,
        serialize_with = "pairs::serialize",
        deserialize_with = "pairs::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasons: Option<Vec<(String, f64)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(rename = "errorName", skip_serializing_if = "Option::is_none")]
    pub error_name: Option<String>,
}

/// The metric/reason maps are JSON objects, and their key order is the order
/// the message renders in: the visitor preserves it (serde_json's map would
/// sort).
mod pairs {
    use serde::de::{MapAccess, Visitor};
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<Vec<(String, f64)>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match value {
            None => serializer.serialize_none(),
            Some(pairs) => {
                let mut map = serializer.serialize_map(Some(pairs.len()))?;
                for (key, value) in pairs {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<(String, f64)>>, D::Error> {
        struct PairsVisitor;

        impl<'de> Visitor<'de> for PairsVisitor {
            type Value = Option<Vec<(String, f64)>>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map of numbers or null")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_any(self)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, f64>()? {
                    pairs.push((key, value));
                }
                Ok(Some(pairs))
            }
        }

        deserializer.deserialize_option(PairsVisitor)
    }
}

impl Alarm {
    pub(crate) fn new(kind: &str, at: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            at: at.to_owned(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn metric(&self, name: &str) -> Option<f64> {
        self.metrics
            .as_ref()?
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| *value)
    }
}

/// The config view the sender needs.
#[derive(Clone, Debug, Default)]
pub struct TelegramConfig {
    pub data_dir: PathBuf,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub telegram_thread_id: Option<f64>,
}

/// `isTelegramConfigured`.
#[must_use]
pub fn is_telegram_configured(config: &TelegramConfig) -> bool {
    config
        .telegram_bot_token
        .as_deref()
        .is_some_and(|token| !token.is_empty())
        && config
            .telegram_chat_id
            .as_deref()
            .is_some_and(|chat| !chat.is_empty())
}

const TITLES: [(&str, &str); 6] = [
    (
        "arrivals_stopped",
        "ingest stopped - no observations in the window",
    ),
    ("rejection_mix", "abnormal rejection mix - nothing written"),
    ("zero_yield", "zero extraction yield"),
    ("stage_error", "ingest stage failed"),
    (
        "correction_burst",
        "correction bursts - applications paused",
    ),
    ("backup_stale", "no backup in the last 36 hours"),
];

const DEFAULT_API_BASE: &str = "https://api.telegram.org";
const DEFAULT_TIMEOUT_MS: u64 = 3000;

/// `apiBase`: `TELEGRAM_API_BASE` with trailing slashes stripped.
#[must_use]
pub fn api_base() -> String {
    let raw = std::env::var("TELEGRAM_API_BASE").unwrap_or_default();
    let base = if raw.is_empty() {
        DEFAULT_API_BASE.to_owned()
    } else {
        raw
    };
    base.trim_end_matches('/').to_owned()
}

/// `timeoutMs`: `TELEGRAM_TIMEOUT_MS` or the 3s default.
#[must_use]
pub fn timeout_ms() -> u64 {
    std::env::var("TELEGRAM_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| *value > 0.0)
        .map(|value| value as u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
}

/// An error becomes its class name and nothing more. `err.message` is where a
/// stage puts the observation it choked on, so keeping it would ship content
/// to the channel; the class name plus the stage is what an operator acts on.
#[must_use]
pub fn stage_error_alarm(
    stage: &str,
    error_name: &str,
    namespace: Option<&str>,
    at: Option<&str>,
) -> Alarm {
    let mut alarm = Alarm::new("stage_error", &crate::ingest_journal::stamp(at));
    alarm.namespace = namespace.map(str::to_owned);
    alarm.stage = Some(stage.to_owned());
    alarm.error_name = Some(error_name.to_owned());
    alarm
}

/// A burst of applied corrections trips this instead of the ingest evaluator:
/// the count of applications in the window is the whole alarm.
#[must_use]
pub fn correction_burst_alarm(
    at: &str,
    namespace: Option<&str>,
    applied: f64,
    window_hours: f64,
) -> Alarm {
    let mut alarm = Alarm::new("correction_burst", at);
    alarm.namespace = namespace.map(str::to_owned);
    alarm.window_hours = Some(window_hours);
    alarm.metrics = Some(vec![("corrections".to_owned(), applied)]);
    alarm
}

/// Rejections become a tally of reason names; every `detail` string is
/// dropped.
#[must_use]
pub fn reason_counts(rejected: &[String]) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for reason in rejected {
        match out.iter_mut().find(|(key, _)| key == reason) {
            Some((_, count)) => *count += 1.0,
            None => out.push((reason.clone(), 1.0)),
        }
    }
    out
}

fn pairs(counts: &[(String, f64)]) -> String {
    counts
        .iter()
        .map(|(key, value)| format!("{key} {}", render_number(*value)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_number(value: f64) -> String {
    JsonValue::Number(value).to_display_string()
}

/// `formatAlarm`: the message an operator reads.
#[must_use]
pub fn format_alarm(alarm: &Alarm) -> String {
    let title = TITLES
        .iter()
        .find(|(kind, _)| *kind == alarm.kind)
        .map(|(_, title)| (*title).to_owned())
        .unwrap_or_else(|| alarm.kind.clone());
    let mut lines = vec![format!("memory: {title}")];
    if let Some(namespace) = &alarm.namespace
        && !namespace.is_empty()
    {
        lines.push(format!("namespace: {namespace}"));
    }
    if let Some(window) = alarm.window_hours {
        lines.push(format!("window: {}h", render_number(window)));
    }
    if let Some(stage) = &alarm.stage {
        match &alarm.error_name {
            Some(name) => lines.push(format!("stage: {stage} ({name})")),
            None => lines.push(format!("stage: {stage}")),
        }
    }
    if let Some(metrics) = &alarm.metrics {
        let line = pairs(metrics);
        if !line.is_empty() {
            lines.push(line);
        }
    }
    if let Some(reasons) = &alarm.reasons {
        let line = pairs(reasons);
        if !line.is_empty() {
            lines.push(format!("rejections: {line}"));
        }
    }
    lines.push(format!("at: {}", alarm.at));
    scrub_text(&lines.join("\n"))
}

/// The wire view of a count map: a JSON object in list order.
#[must_use]
pub fn number_pairs_json(pairs: &[(String, f64)]) -> JsonValue {
    JsonValue::Object(
        pairs
            .iter()
            .map(|(key, value)| (key.clone(), JsonValue::Number(*value)))
            .collect(),
    )
}

/// `redactToken`: every occurrence of the token, replaced.
#[must_use]
pub fn redact_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_owned();
    }
    text.replace(token, "[redacted-bot-token]")
}

/// The Bot API answers every fixable failure with
/// `{"ok":false,"error_code":N,"description":"..."}`. The status alone reads
/// as "it does not work"; the description names the wrong chat id or the
/// missing thread.
#[must_use]
pub fn describe_failure(status: u16, raw: &str) -> String {
    if raw.is_empty() {
        return format!("Telegram sendMessage failed: HTTP {status}");
    }
    if let Ok(parsed) = JsonValue::from_json_str(raw)
        && let Some(description) = parsed.get("description").and_then(JsonValue::as_str)
    {
        return format!("Telegram sendMessage failed (HTTP {status}): {description}");
    }
    let trimmed = if raw.chars().count() > 200 {
        let head: String = raw.chars().take(200).collect();
        format!("{head}...")
    } else {
        raw.to_owned()
    };
    format!("Telegram sendMessage failed (HTTP {status}): {trimmed}")
}

/// A DNS or connect failure hides the actionable part (`ECONNREFUSED`) in the
/// cause chain; reqwest's error text carries it directly.
fn cause_of(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source: Option<&dyn std::error::Error> = std::error::Error::source(error);
    while let Some(inner) = source {
        let inner_text = inner.to_string();
        if !inner_text.is_empty() && !text.contains(&inner_text) {
            text = format!("{text} ({inner_text})");
        }
        source = inner.source();
    }
    text
}

/// `postMessage`: throws the redacted failure text.
pub async fn post_message(
    client: &reqwest::Client,
    token: &str,
    chat_id: &str,
    thread_id: Option<f64>,
    text: &str,
) -> Result<(), String> {
    let mut body = vec![
        ("chat_id".to_owned(), JsonValue::String(chat_id.to_owned())),
        ("text".to_owned(), JsonValue::String(text.to_owned())),
    ];
    if let Some(thread) = thread_id {
        body.push(("message_thread_id".to_owned(), JsonValue::Number(thread)));
    }
    let url = format!("{}/bot{token}/sendMessage", api_base());
    let response = client
        .post(&url)
        .header("content-type", "application/json")
        .timeout(std::time::Duration::from_millis(timeout_ms()))
        .body(JsonValue::Object(body).to_json_string())
        .send()
        .await
        .map_err(|error| redact_token(&cause_of(&error), token))?;
    let status = response.status().as_u16();
    let raw = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(redact_token(&describe_failure(status, &raw), token));
    }
    Ok(())
}

/// `alarmStatePath`.
#[must_use]
pub fn alarm_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("ingest-alarm.json")
}

/// `readAlarmState`: a missing or unreadable file reads as empty.
pub async fn read_alarm_state(data_dir: &Path) -> JsonValue {
    let Ok(Some(raw)) = read_state(&alarm_state_path(data_dir)).await else {
        return JsonValue::Object(Vec::new());
    };
    match JsonValue::from_json_str(&raw) {
        Ok(JsonValue::Object(entries)) => JsonValue::Object(entries),
        _ => JsonValue::Object(Vec::new()),
    }
}

/// `mergeAlarmState`: read, merge, write. `Null` values remove their key,
/// which is how Node's explicit `undefined` clears a stamped error.
pub async fn merge_alarm_state<P, F>(data_dir: &Path, patch: P)
where
    P: FnOnce(JsonValue) -> F + Send,
    F: std::future::Future<Output = JsonValue> + Send,
{
    let target = alarm_state_path(data_dir);
    with_state_lock(&target, || async {
        let held = read_alarm_state(data_dir).await;
        let resolved = patch(held).await;
        let JsonValue::Object(entries) = resolved else {
            return;
        };
        let mut next: Vec<(String, JsonValue)> = match read_alarm_state(data_dir).await {
            JsonValue::Object(existing) => existing,
            _ => Vec::new(),
        };
        for (key, value) in entries {
            match value {
                JsonValue::Null => next.retain(|(held_key, _)| *held_key != key),
                other => match next.iter_mut().find(|(held_key, _)| *held_key == key) {
                    Some(slot) => slot.1 = other,
                    None => next.push((key, other)),
                },
            }
        }
        let body = format!("{}\n", JsonValue::Object(next).to_json_pretty_string());
        let _ = write_state_file(&target, &body).await;
    })
    .await
}

/// `sendAlarm`: never throws and never blocks ingest on a channel that is
/// down. Returns whether the message was delivered.
pub async fn send_alarm(client: &reqwest::Client, config: &TelegramConfig, alarm: &Alarm) -> bool {
    let (Some(token), Some(chat_id)) = (
        config.telegram_bot_token.as_deref(),
        config.telegram_chat_id.as_deref(),
    ) else {
        return false;
    };
    match post_message(
        client,
        token,
        chat_id,
        config.telegram_thread_id,
        &format_alarm(alarm),
    )
    .await
    {
        Ok(()) => {
            clear_error_stamp(&config.data_dir).await;
            true
        }
        Err(error) => {
            let safe = redact_token(&scrub_text(&error), token);
            stamp_error(&config.data_dir, &safe).await;
            false
        }
    }
}

async fn stamp_error(data_dir: &Path, safe: &str) {
    let safe = safe.to_owned();
    let at = crate::costs::now_iso();
    merge_alarm_state(data_dir, move |held| async move {
        let mut entries = match held {
            JsonValue::Object(entries) => entries,
            _ => Vec::new(),
        };
        entries.retain(|(key, _)| key != "lastError" && key != "lastErrorAt");
        entries.push(("lastError".to_owned(), JsonValue::String(safe)));
        entries.push(("lastErrorAt".to_owned(), JsonValue::String(at)));
        JsonValue::Object(entries)
    })
    .await;
}

async fn clear_error_stamp(data_dir: &Path) {
    merge_alarm_state(data_dir, move |_held| async move {
        JsonValue::Object(vec![
            ("lastError".to_owned(), JsonValue::Null),
            ("lastErrorAt".to_owned(), JsonValue::Null),
        ])
    })
    .await;
}

/// A lazily built shared client for the alarm sender (the caller owns it in
/// the service; this exists for the direct call sites).
pub fn shared_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::llm::openai::http_client().unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_names_every_field_the_alarm_carries() {
        let alarm = stage_error_alarm(
            "extraction",
            "RangeError",
            Some("main"),
            Some("2026-03-01T10:00:00.000Z"),
        );
        assert_eq!(
            format_alarm(&alarm),
            "memory: ingest stage failed\nnamespace: main\nstage: extraction (RangeError)\nat: 2026-03-01T10:00:00.000Z"
        );
        let alarm = correction_burst_alarm("2026-03-01T10:00:00.000Z", Some("main"), 4.0, 24.0);
        assert_eq!(
            format_alarm(&alarm),
            "memory: correction bursts - applications paused\nnamespace: main\nwindow: 24h\ncorrections 4\nat: 2026-03-01T10:00:00.000Z"
        );
    }
    #[test]
    fn redaction_and_failure_descriptions_match_the_recorded_shapes() {
        assert_eq!(
            redact_token("token 123456:AAHsecretsecret", "123456:AAHsecretsecret"),
            "token [redacted-bot-token]"
        );
        assert_eq!(redact_token("no token", ""), "no token");
        assert_eq!(
            describe_failure(
                400,
                r#"{"ok":false,"error_code":400,"description":"chat not found"}"#
            ),
            "Telegram sendMessage failed (HTTP 400): chat not found"
        );
        assert_eq!(
            describe_failure(503, ""),
            "Telegram sendMessage failed: HTTP 503"
        );
        let long = "x".repeat(300);
        assert!(describe_failure(400, &long).ends_with("..."));
    }

    #[test]
    fn reason_counts_tally_names_only() {
        assert_eq!(
            reason_counts(&[
                "duplicate".to_owned(),
                "duplicate".to_owned(),
                "judge".to_owned()
            ]),
            vec![("duplicate".to_owned(), 2.0), ("judge".to_owned(), 1.0)]
        );
    }
}
