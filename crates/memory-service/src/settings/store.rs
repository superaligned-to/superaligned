//! The settings store's mechanics: resolve, read, seed, write, audit, describe.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::toml_json;
use memory_store::registry::{read_state, remove_state_file, with_state_lock, write_state_file};

use crate::agent_settings::migrate_stored_settings;
use crate::config::Config;
use crate::config::validate::type_name;
use crate::extraction::{extraction_guidance, extraction_instruction};
use crate::signal::default_signal_words;

use super::schema::{
    AUDIT_TAIL, SECRET_KEYS, SettingsError, StoreEntries, editable_keys, parse_patch,
};
pub const SETTINGS_RESOURCE: &str = "settings.toml";
pub const LEGACY_SETTINGS_RESOURCE: &str = "settings.json";

#[must_use]
pub fn settings_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join(SETTINGS_RESOURCE)
}

#[must_use]
pub fn legacy_settings_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir)
        .join("state")
        .join(LEGACY_SETTINGS_RESOURCE)
}

#[must_use]
pub fn audit_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join("audit.jsonl")
}

#[must_use]
pub fn store_defaults() -> StoreEntries {
    let mut entries: Vec<(String, JsonValue)> = Vec::new();
    let mut put = |key: &str, value: JsonValue| entries.push((key.to_owned(), value));
    let words: Vec<(String, JsonValue)> = default_signal_words()
        .into_iter()
        .map(|(level, words)| {
            (
                level.to_owned(),
                JsonValue::Array(
                    words
                        .into_iter()
                        .map(|word| JsonValue::String(word.to_owned()))
                        .collect(),
                ),
            )
        })
        .collect();
    put("signal_words", JsonValue::Object(words));
    put(
        "extraction_instruction",
        JsonValue::String(extraction_instruction()),
    );
    put("judge_enabled", JsonValue::Bool(true));
    put("corrections_enabled", JsonValue::Bool(true));
    put("never_store_patterns", JsonValue::Array(Vec::new()));
    put("recall_journal_retention_days", JsonValue::Number(7.0));
    put("agent_silence_hours", JsonValue::Number(24.0));
    put("audit_retention_days", JsonValue::Number(90.0));
    put("agent_overrides", JsonValue::Object(Vec::new()));
    entries
}

#[must_use]
pub fn effective_base(config: &Config) -> StoreEntries {
    let mut base = match config.to_json_value() {
        JsonValue::Object(entries) => entries,
        _ => Vec::new(),
    };
    for (key, value) in store_defaults() {
        match base.iter_mut().find(|(entry_key, _)| *entry_key == key) {
            Some(slot) => slot.1 = value,
            None => base.push((key, value)),
        }
    }
    base
}

/// Store value where present, else the config value, else the store-only
/// default. An emptied secret is a cleared secret, not an empty bearer token.
#[must_use]
pub fn resolve(config: &Config, store: &StoreEntries) -> StoreEntries {
    let mut out = effective_base(config);
    for (key, value) in store {
        if matches!(value, JsonValue::String(text) if text.is_empty())
            && SECRET_KEYS.contains(&key.as_str())
        {
            out.retain(|(entry_key, _)| entry_key != key);
            continue;
        }
        match out.iter_mut().find(|(entry_key, _)| entry_key == key) {
            Some(slot) => slot.1 = value.clone(),
            None => out.push((key.clone(), value.clone())),
        }
    }
    out
}

#[must_use]
pub fn effective_get<'a>(effective: &'a StoreEntries, key: &str) -> Option<&'a JsonValue> {
    effective
        .iter()
        .find(|(entry_key, _)| entry_key == key)
        .map(|(_, value)| value)
}

/// The keys a previous version wrote and this one no longer has, dropped
/// before the strict parse so an upgrade does not fail on the key it retired,
/// and the pre-ACLP observe event names mapped onto their successors.
#[must_use]
pub fn upgraded_store(raw: &JsonValue) -> JsonValue {
    let JsonValue::Object(entries) = raw else {
        return raw.clone();
    };
    let mut personal: Vec<(String, JsonValue)> = entries
        .iter()
        .filter(|(key, _)| !crate::config::LEGACY_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    for (key, value) in &mut personal {
        match (key.as_str(), value) {
            ("namespaces", JsonValue::Array(namespaces)) => {
                for namespace in namespaces {
                    if let JsonValue::Object(fields) = namespace {
                        fields
                            .retain(|(key, _)| key != "readPrincipals" && key != "writePrincipals");
                    }
                }
            }
            ("agent_overrides", JsonValue::Object(overrides)) => {
                for (_, value) in overrides {
                    if let JsonValue::Object(fields) = value {
                        fields.retain(|(key, _)| key != "scope");
                    }
                }
            }
            _ => {}
        }
    }
    let kept = JsonValue::Object(personal);
    migrate_stored_settings(&kept).unwrap_or(kept)
}

pub fn parse_store(raw: &JsonValue) -> Result<StoreEntries, SettingsError> {
    let stripped = upgraded_store(raw);
    let JsonValue::Object(entries) = &stripped else {
        return Err(SettingsError::message(
            "settings.toml is invalid - <root>: Expected object, received ".to_owned()
                + type_name(&stripped),
        ));
    };
    match super::schema::validate_entries(entries) {
        Ok(parsed) => Ok(parsed),
        Err(issues) => Err(SettingsError::message(format!(
            "settings.toml is invalid - {}",
            issues.join("; ")
        ))),
    }
}

async fn read_raw(data_dir: &str) -> Result<Option<JsonValue>, SettingsError> {
    match read_state(&settings_path(data_dir)).await {
        Ok(Some(raw)) => toml_json::parse(&raw)
            .map(Some)
            .map_err(|error| SettingsError::message(format!("settings.toml is invalid - {error}"))),
        Ok(None) => match read_state(&legacy_settings_path(data_dir)).await {
            Ok(Some(raw)) => Ok(Some(
                JsonValue::from_json_str(&raw).unwrap_or(JsonValue::Null),
            )),
            Ok(None) => Ok(None),
            Err(error) => Err(SettingsError::message(error.to_string())),
        },
        Err(error) => Err(SettingsError::message(error.to_string())),
    }
}

pub async fn read_store_async(data_dir: &str) -> Result<StoreEntries, SettingsError> {
    match read_raw(data_dir).await? {
        None => Ok(Vec::new()),
        Some(parsed) => parse_store(&parsed),
    }
}

pub async fn read_store(data_dir: &str) -> Result<StoreEntries, SettingsError> {
    read_store_async(data_dir).await
}

fn editable_of(effective: &StoreEntries) -> StoreEntries {
    editable_keys()
        .into_iter()
        .filter_map(|key| {
            effective_get(effective, key).map(|value| (key.to_owned(), value.clone()))
        })
        .collect()
}

fn render_store(store: &StoreEntries) -> String {
    let order = editable_keys();
    let mut sorted = store.to_vec();
    sorted.sort_by_key(|(key, _)| {
        order
            .iter()
            .position(|known| known == key)
            .unwrap_or(order.len())
    });
    toml_json::to_string(&JsonValue::Object(sorted))
}

pub async fn seed_store(config: &Config) -> Result<(), SettingsError> {
    let path = settings_path(&config.data_dir);
    if matches!(read_state(&path).await, Ok(Some(_)))
        || matches!(
            read_state(&legacy_settings_path(&config.data_dir)).await,
            Ok(Some(_))
        )
    {
        return Ok(());
    }
    let seeded = editable_of(&resolve(config, &Vec::new()));
    write_state_file(&path, &render_store(&seeded))
        .await
        .map_err(|error| SettingsError::message(error.to_string()))
}

#[derive(Debug, Clone)]
pub struct WriteOutcome {
    pub effective: StoreEntries,
    pub changed: Vec<String>,
    pub work: bool,
}

pub async fn write_store(
    config: &Config,
    patch: &JsonValue,
    actor: &str,
    at: &str,
) -> Result<WriteOutcome, SettingsError> {
    let parsed = parse_patch(patch)?;
    compile_patch_patterns(&parsed)?;
    let parsed_obj = JsonValue::Object(parsed);
    let keys = parsed_keys(&parsed_obj);
    update_store_transaction(config, actor, at, move |current| {
        let mut next = current.clone();
        if let JsonValue::Object(entries) = &parsed_obj {
            for (key, value) in entries {
                match next.iter_mut().find(|(entry_key, _)| entry_key == key) {
                    Some(slot) => slot.1 = value.clone(),
                    None => next.push((key.clone(), value.clone())),
                }
            }
        }
        Ok((next, keys))
    })
    .await
}

/// Atomically updates the latest persisted settings under the same state lock
/// as `write_store`. The closure's complete result is schema-validated before
/// any write; changed keys receive the usual audit entries.
pub async fn update_store_with<F>(
    config: &Config,
    actor: &str,
    at: &str,
    update: F,
) -> Result<WriteOutcome, SettingsError>
where
    F: FnOnce(&StoreEntries) -> Result<StoreEntries, SettingsError> + Send,
{
    update_store_transaction(config, actor, at, move |current| {
        let candidate = JsonValue::Object(update(current)?);
        let next = parse_patch(&candidate)?;
        compile_patch_patterns(&next)?;
        Ok((
            next,
            editable_keys().into_iter().map(str::to_owned).collect(),
        ))
    })
    .await
}

async fn update_store_transaction<F>(
    config: &Config,
    actor: &str,
    at: &str,
    update: F,
) -> Result<WriteOutcome, SettingsError>
where
    F: FnOnce(&StoreEntries) -> Result<(StoreEntries, Vec<String>), SettingsError> + Send,
{
    let path = settings_path(&config.data_dir);
    let data_dir = config.data_dir.clone();
    let actor = actor.to_owned();
    let at = at.to_owned();
    with_state_lock(&path, || async {
        let current = read_store_async(&data_dir).await?;
        let before = resolve(config, &current);
        let (next, keys) = update(&current)?;
        let effective = resolve(config, &next);
        if let Some(broken) = invariant_of(&effective) {
            return Err(SettingsError::message(broken));
        }
        let changed: Vec<String> = keys
            .into_iter()
            .filter(|key| effective_get(&before, key) != effective_get(&effective, key))
            .collect();
        let work = !changed.is_empty();
        if !work {
            return Ok(WriteOutcome {
                effective,
                changed,
                work,
            });
        }
        write_state_file(&path, &render_store(&next))
            .await
            .map_err(|error| SettingsError::message(error.to_string()))?;
        for key in &changed {
            let entry = AuditEntry {
                at: at.clone(),
                token_id: actor.clone(),
                key: key.clone(),
                from: audit_value(key, effective_get(&before, key)),
                to: audit_value(key, effective_get(&effective, key)),
            };
            if let Err(error) = append_audit_strict(&data_dir, &entry).await {
                return Err(SettingsError::message(error.to_string()));
            }
        }
        Ok(WriteOutcome {
            effective,
            changed,
            work,
        })
    })
    .await
}

fn parsed_keys(parsed: &JsonValue) -> Vec<String> {
    match parsed.as_object() {
        Some(entries) => entries.iter().map(|(key, _)| key.clone()).collect(),
        None => Vec::new(),
    }
}

/// Compiled before anything is written, so a pattern the matcher cannot honour is refused
/// rather than stored. `never_store_patterns` goes before `signal_words`: the order decides which
/// message a patch with two bad patterns reports.
fn compile_patch_patterns(parsed: &[(String, JsonValue)]) -> Result<(), SettingsError> {
    let find = |key: &str| {
        parsed
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value)
    };
    if let Some(value) = find("never_store_patterns")
        && let Some(items) = value.as_array()
    {
        let patterns: Vec<String> = items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect();
        crate::sanitize::compile_never_store(&patterns)
            .map_err(|error| SettingsError::message(error.message().to_owned()))?;
    }
    if let Some(value) = find("signal_words") {
        let words = crate::signal::SignalWords::from_json(value);
        crate::signal::CompiledSignals::compile(&words)
            .map_err(|error| SettingsError::message(error.message().to_owned()))?;
    }
    Ok(())
}

fn invariant_of(effective: &StoreEntries) -> Option<String> {
    let number = |key: &str| -> u32 {
        match effective_get(effective, key) {
            Some(JsonValue::Number(value)) if *value >= 0.0 => *value as u32,
            _ => 0,
        }
    };
    let default_namespace = match effective_get(effective, "default_namespace") {
        Some(JsonValue::String(text)) => text.clone(),
        _ => String::new(),
    };
    let namespaces: Vec<crate::config::NamespacePolicy> =
        match effective_get(effective, "namespaces") {
            Some(JsonValue::Array(items)) => items
                .iter()
                .filter_map(|item| match item {
                    JsonValue::Object(entries) => Some(crate::config::NamespacePolicy {
                        name: match entries.iter().find(|(key, _)| key == "name") {
                            Some((_, JsonValue::String(name))) => name.clone(),
                            _ => String::new(),
                        },
                        profiles: match entries.iter().find(|(key, _)| key == "profiles") {
                            Some((_, JsonValue::Array(ids))) => ids
                                .iter()
                                .filter_map(|id| match id {
                                    JsonValue::String(text) => Some(text.clone()),
                                    _ => None,
                                })
                                .collect(),
                            _ => Vec::new(),
                        },
                    }),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
    crate::config::config_invariant(
        number("journal_max_age_days"),
        number("journal_retention_days"),
        &default_namespace,
        &namespaces,
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub at: String,
    pub token_id: String,
    pub key: String,
    pub from: JsonValue,
    pub to: JsonValue,
}

impl AuditEntry {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("at".to_owned(), JsonValue::String(self.at.clone())),
            (
                "tokenId".to_owned(),
                JsonValue::String(self.token_id.clone()),
            ),
            ("key".to_owned(), JsonValue::String(self.key.clone())),
            ("from".to_owned(), self.from.clone()),
            ("to".to_owned(), self.to.clone()),
        ])
    }
}

/// A secret's *value* never reaches the audit file — only whether the write
/// set or cleared it — because the audit is read back, shipped and archived
/// while the secret must not be.
#[must_use]
pub fn audit_value(key: &str, value: Option<&JsonValue>) -> JsonValue {
    if !SECRET_KEYS.contains(&key) {
        return value.cloned().unwrap_or(JsonValue::Null);
    }
    match value {
        None | Some(JsonValue::Null) => JsonValue::String("unset".to_owned()),
        Some(JsonValue::String(text)) if text.is_empty() => JsonValue::String("unset".to_owned()),
        Some(_) => JsonValue::String("set".to_owned()),
    }
}

/// Throws: a read leaves no trace of its own, so one that cannot be audited
/// must fail.
pub async fn append_audit_strict(data_dir: &str, entry: &AuditEntry) -> Result<(), SettingsError> {
    let target = audit_path(data_dir);
    let line = format!("{}\n", entry.to_json_value().to_json_string());
    // The sweep replaces the file from a snapshot, so an append and a rewrite
    // queue on the same chain.
    with_state_lock(&target, || async {
        append_state(&target, &line)
            .await
            .map_err(|error| SettingsError::message(error.to_string()))
    })
    .await
}

async fn append_state(target: &Path, body: &str) -> Result<(), memory_store::port::StoreError> {
    memory_store::registry::append_state_file(target, body).await
}

/// Never throws: a lost audit line must not fail the write it describes.
pub async fn append_audit(data_dir: &str, entry: &AuditEntry) {
    if let Err(error) = append_audit_strict(data_dir, entry).await {
        eprintln!(
            "memory: audit append dropped: key={} reason={}",
            entry.key,
            error.text()
        );
    }
}

fn parse_audit_lines(raw: &str) -> Vec<JsonValue> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            JsonValue::from_json_str(trimmed).ok()
        })
        .collect()
}

pub async fn read_audit_tail(
    data_dir: &str,
    limit: usize,
) -> Result<Vec<JsonValue>, SettingsError> {
    let raw = match read_state(&audit_path(data_dir)).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(Vec::new()),
        Err(error) => return Err(SettingsError::message(error.to_string())),
    };
    let all = parse_audit_lines(&raw);
    let start = all.len().saturating_sub(limit);
    let mut tail: Vec<JsonValue> = all[start..].to_vec();
    tail.reverse();
    Ok(tail)
}

const DAY_MS: f64 = 86_400_000.0;

/// Drops lines older than the retention; returns how many went. Undated lines
/// go too.
pub async fn sweep_audit(
    data_dir: &str,
    retention_days: u32,
    now_ms: f64,
) -> Result<usize, SettingsError> {
    let target = audit_path(data_dir);
    let cutoff = now_ms - f64::from(retention_days) * DAY_MS;
    with_state_lock(&target, || async {
        let raw = match read_state(&target).await {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(0),
            Err(error) => return Err(SettingsError::message(error.to_string())),
        };
        let mut kept: Vec<String> = Vec::new();
        let mut removed = 0_usize;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let at = JsonValue::from_json_str(trimmed)
                .ok()
                .and_then(|entry| {
                    entry
                        .get("at")
                        .and_then(JsonValue::as_str)
                        .map(str::to_owned)
                })
                .and_then(|at| parse_iso_ms(&at));
            match at {
                Some(at) if at >= cutoff => kept.push(trimmed.to_owned()),
                _ => removed += 1,
            }
        }
        if removed == 0 {
            return Ok(0);
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        match write_state_file(&target, &body).await {
            Ok(()) => Ok(removed),
            Err(error) => {
                eprintln!("memory: audit sweep left the file untouched: reason={error}");
                Ok(0)
            }
        }
    })
    .await
}

fn parse_iso_ms(value: &str) -> Option<f64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    Some(parsed.timestamp_millis() as f64)
}

pub type Source = &'static str;

#[derive(Debug, Clone)]
pub struct SettingsView {
    pub values: Vec<(String, JsonValue)>,
    pub sources: Vec<(String, Source)>,
    pub read_only: Vec<(String, JsonValue)>,
    pub secrets: Vec<(String, &'static str)>,
    pub narrative: Vec<String>,
    pub audit: Vec<JsonValue>,
}

#[must_use]
pub fn secret_presence(key: &str, effective: &StoreEntries) -> &'static str {
    match effective_get(effective, key) {
        None | Some(JsonValue::Null) => "unset",
        Some(JsonValue::String(text)) if text.is_empty() => "unset",
        Some(_) => "set",
    }
}

pub async fn describe_settings(
    config: &Config,
    _env: &crate::env_compat::Env,
) -> Result<SettingsView, SettingsError> {
    let store = read_store_async(&config.data_dir).await?;
    let effective = resolve(config, &store);
    let config_object = config.to_json_value();
    let mut values: Vec<(String, JsonValue)> = Vec::new();
    let mut sources: Vec<(String, Source)> = Vec::new();
    for key in editable_keys() {
        let value = if SECRET_KEYS.contains(&key) {
            JsonValue::Null
        } else {
            effective_get(&effective, key)
                .cloned()
                .unwrap_or(JsonValue::Null)
        };
        values.push((key.to_owned(), value));
        let source = if store.iter().any(|(entry_key, _)| entry_key == key) {
            "store"
        } else if config_object.get(key).is_some() {
            "config"
        } else {
            "default"
        };
        sources.push((key.to_owned(), source));
    }
    let mut read_only: Vec<(String, JsonValue)> = Vec::new();
    for key in super::schema::READ_ONLY_KEYS {
        if let Some(value) = config_object.get(key) {
            read_only.push((key.to_owned(), value.clone()));
        }
    }
    let secrets: Vec<(String, &'static str)> = SECRET_KEYS
        .iter()
        .map(|key| ((*key).to_owned(), secret_presence(key, &effective)))
        .collect();
    Ok(SettingsView {
        values,
        sources,
        read_only,
        secrets,
        narrative: narrative(&effective),
        audit: read_audit_tail(&config.data_dir, AUDIT_TAIL).await?,
    })
}

#[must_use]
pub fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

fn plural(n: u32, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[must_use]
pub fn narrative(effective: &StoreEntries) -> Vec<String> {
    let text = |key: &str| -> String {
        match effective_get(effective, key) {
            Some(JsonValue::String(value)) => value.clone(),
            _ => String::new(),
        }
    };
    let number = |key: &str| -> u32 {
        match effective_get(effective, key) {
            Some(JsonValue::Number(value)) if *value >= 0.0 => *value as u32,
            _ => 0,
        }
    };
    let flag = |key: &str| -> bool {
        matches!(effective_get(effective, key), Some(JsonValue::Bool(true)))
    };
    let list = |key: &str| -> Vec<String> {
        match effective_get(effective, key) {
            Some(JsonValue::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    };
    let extraction_min_chars = number("extraction_min_chars");
    let min_chars = if extraction_min_chars == 0 {
        "Every turn counts toward extraction, however short.".to_owned()
    } else {
        format!(
            "A session's turns are held until they add up to {extraction_min_chars} characters; below that nothing is sent."
        )
    };
    let high = list_of_signal(effective, "high");
    let default_high: Vec<&str> = default_signal_words()[0].1.clone();
    let phrases = if high == default_high {
        "a high-signal phrase (a decision, a commitment, a correction or a rule)".to_owned()
    } else {
        format!(
            "one of {}",
            plural(high.len() as u32, "operator-defined high-signal phrase")
        )
    };
    let trigger = format!(
        "Once past that, the session is sent to extraction as soon as a turn carries {phrases}, \
         or after {}, or after {}, whichever comes first.",
        plural(number("buffer_max_turns"), "turn"),
        plural(number("buffer_max_minutes"), "minute")
    );
    let instruction = if [extraction_instruction(), extraction_guidance()]
        .contains(&text("extraction_instruction"))
    {
        "the built-in instruction"
    } else {
        "a custom instruction"
    };
    let model_fast = text("model_fast");
    let extraction = format!("Extraction runs on {model_fast} with {instruction}.");
    let judge = if flag("judge_enabled") {
        format!(
            "Each extracted fact is then judged for durability on {model_fast}; a fact that will not matter in a month is refused."
        )
    } else {
        "The durability judge is off; every extracted fact that passes screening is written."
            .to_owned()
    };
    let never_store = list("never_store_patterns");
    let screening = if never_store.is_empty() {
        "Facts are screened against the built-in credential shapes only.".to_owned()
    } else {
        format!(
            "Facts are screened against the built-in credential shapes plus {}.",
            plural(never_store.len() as u32, "operator pattern")
        )
    };
    let dedup = format!(
        "A fact at or above {} similarity to an existing memory is treated as a duplicate and not written again.",
        render_number(effective_get(effective, "semantic_dedup_threshold"))
    );
    let journal = format!(
        "The ingest queue keeps refused text for {} and its entries for {}.",
        plural(number("journal_retention_days"), "day"),
        plural(number("journal_max_age_days"), "day")
    );
    let corrections = if flag("corrections_enabled") {
        "Detected corrections are applied to the memories they name, and the ledger records each application."
            .to_owned()
    } else {
        "Detected corrections are recorded in the ledger; applying them is off.".to_owned()
    };
    vec![
        min_chars,
        trigger,
        extraction,
        judge,
        screening,
        dedup,
        journal,
        corrections,
    ]
}

fn list_of_signal<'a>(effective: &'a StoreEntries, level: &str) -> Vec<&'a str> {
    match effective_get(effective, "signal_words").and_then(JsonValue::as_object) {
        Some(entries) => entries
            .iter()
            .find(|(key, _)| key == level)
            .and_then(|(_, value)| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<&str>>()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

fn render_number(value: Option<&JsonValue>) -> String {
    match value {
        Some(JsonValue::Number(number)) => JsonValue::Number(*number).to_json_string(),
        _ => "0".to_owned(),
    }
}

/// The handle a long-lived caller holds: it re-reads on demand, because the
/// store is shared state (an operator's edit, a CLI write, another request).
pub struct SettingsStore {
    config: Config,
    snapshot: StoreEntries,
}

impl SettingsStore {
    #[must_use]
    pub fn read(&self) -> &StoreEntries {
        &self.snapshot
    }

    pub async fn refresh(&mut self) -> Result<(), SettingsError> {
        self.snapshot = resolve(
            &self.config,
            &read_store_async(&self.config.data_dir).await?,
        );
        Ok(())
    }

    pub async fn write(
        &mut self,
        patch: &JsonValue,
        actor: &str,
        at: &str,
    ) -> Result<WriteOutcome, SettingsError> {
        let outcome = write_store(&self.config, patch, actor, at).await?;
        self.snapshot = outcome.effective.clone();
        Ok(outcome)
    }

    pub async fn describe(
        &self,
        env: &crate::env_compat::Env,
    ) -> Result<SettingsView, SettingsError> {
        describe_settings(&self.config, env).await
    }
}

async fn migrate_store(config: &Config) -> Result<(), SettingsError> {
    let path = settings_path(&config.data_dir);
    let legacy = legacy_settings_path(&config.data_dir);
    with_state_lock(&path, || async {
        let fail =
            |error: memory_store::port::StoreError| SettingsError::message(error.to_string());
        let current = read_state(&path).await.map_err(fail)?;
        if let Some(raw) = current {
            let Some(next) = toml_json::parse(&raw)
                .ok()
                .and_then(|parsed| migrate_stored_settings(&parsed))
            else {
                return Ok(());
            };
            return write_state_file(&path, &toml_json::to_string(&next))
                .await
                .map_err(fail);
        }
        let Some(old) = read_state(&legacy).await.map_err(fail)? else {
            return Ok(());
        };
        let parsed = JsonValue::from_json_str(&old).unwrap_or(JsonValue::Null);
        let upgraded = upgraded_store(&parsed);
        let JsonValue::Object(entries) = &upgraded else {
            return Ok(());
        };
        write_state_file(&path, &render_store(&entries.to_vec()))
            .await
            .map_err(fail)?;
        write_state_file(&migrated_path(&legacy), &old)
            .await
            .map_err(fail)?;
        remove_state_file(&legacy).await.map_err(fail)
    })
    .await
}

fn migrated_path(legacy: &Path) -> PathBuf {
    legacy.with_file_name(format!("{LEGACY_SETTINGS_RESOURCE}.migrated"))
}

pub async fn open_settings(config: &Config) -> Result<SettingsStore, SettingsError> {
    seed_store(config).await?;
    migrate_store(config).await?;
    let snapshot = resolve(config, &read_store_async(&config.data_dir).await?);
    Ok(SettingsStore {
        config: config.clone(),
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_compat::Env;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn temp_dir(prefix: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        match std::fs::create_dir_all(&path) {
            // Canonical on purpose: on macOS `temp_dir()` spells `/var/...`
            // while the store resolves `/private/var/...`, and a read through
            // the other spelling can see a stale size immediately after a
            // write (`memory-store` writes under the resolved root).
            Ok(()) => TempDir {
                path: std::fs::canonicalize(&path).unwrap_or(path),
            },
            Err(error) => panic!("could not create {}: {error}", path.display()),
        }
    }

    fn config_at(data_dir: &str) -> Config {
        let raw = JsonValue::from_json_str(&format!(r#"{{"data_dir":"{data_dir}"}}"#))
            .unwrap_or(JsonValue::Null);
        match crate::config::parse_config(&raw, &Env::new(), "/fixture-home") {
            Ok(config) => config,
            Err(error) => panic!("{error}"),
        }
    }

    fn patch(value: &str) -> JsonValue {
        match JsonValue::from_json_str(value) {
            Ok(value) => value,
            Err(error) => panic!("{value} is not JSON: {error}"),
        }
    }

    #[tokio::test]
    async fn seeding_writes_the_editable_keys_in_schema_order() {
        let dir = temp_dir("memory-settings-seed-");
        let config = config_at(&dir.path().to_string_lossy());
        seed_store(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let raw = std::fs::read_to_string(settings_path(&config.data_dir))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(raw.ends_with('\n'), "the file ends with a newline");
        let parsed = match toml_json::parse(&raw) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{error}"),
        };
        let keys: Vec<&str> = match parsed.as_object() {
            Some(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
            None => panic!("not an object"),
        };
        assert!(!keys.is_empty(), "the seeded key set is nonempty");
        let entries = parsed.as_object().unwrap_or(&[]);
        let is_table = |key: &str| {
            entries
                .iter()
                .find(|(k, _)| k == key)
                .is_some_and(|(_, v)| {
                    matches!(v, JsonValue::Object(_))
                        || v.as_array().is_some_and(|a| {
                            a.first().is_some_and(|f| matches!(f, JsonValue::Object(_)))
                        })
                })
        };
        let (scalars, tables): (Vec<&str>, Vec<&str>) =
            keys.iter().copied().partition(|key| !is_table(key));
        for group in [scalars, tables] {
            let mut remaining = editable_keys().into_iter();
            for key in &group {
                assert!(
                    remaining.any(|schema_key| schema_key == *key),
                    "{key} is out of schema order"
                );
            }
        }
        assert_eq!(keys[0], "namespaces");
        std::fs::write(settings_path(&config.data_dir), "{}\n")
            .unwrap_or_else(|error| panic!("{error}"));
        seed_store(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            std::fs::read_to_string(settings_path(&config.data_dir))
                .unwrap_or_else(|error| panic!("{error}")),
            "{}\n",
            "a present file is never rewritten by the seed"
        );
    }

    #[tokio::test]
    async fn a_write_changes_the_store_and_appends_one_audit_line_per_key() {
        let dir = temp_dir("memory-settings-write-");
        let config = config_at(&dir.path().to_string_lossy());
        let outcome = write_store(
            &config,
            &patch(r#"{"judge_enabled":false,"llm_api_key":"sk-test"}"#),
            "google:abc",
            "2026-10-16T00:00:00.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        // The audit order follows the *parsed* patch, which is schema-ordered
        // (`llm_api_key` sits before `judge_enabled` in the schema).
        assert_eq!(outcome.changed, ["llm_api_key", "judge_enabled"]);
        let audit = std::fs::read_to_string(audit_path(&config.data_dir))
            .unwrap_or_else(|error| panic!("{error}"));
        let lines: Vec<&str> = audit.lines().collect();
        assert_eq!(lines.len(), 2, "the audit lines: {audit:?}");
        assert!(
            lines[0].contains(r#""key":"llm_api_key""#)
                && lines[0].contains(r#""from":"unset","to":"set""#),
            "the secret's value is redacted, never written: {}",
            lines[0]
        );
        assert!(
            lines[1].contains(r#""key":"judge_enabled""#)
                && lines[1].contains(r#""from":true,"to":false"#),
            "{}",
            lines[1]
        );
        let again = write_store(
            &config,
            &patch(r#"{"judge_enabled":false}"#),
            "google:abc",
            "2026-10-16T00:00:01.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(!again.work, "an unchanged value is not work");
        assert_eq!(
            std::fs::read_to_string(audit_path(&config.data_dir))
                .unwrap_or_else(|error| panic!("{error}"))
                .lines()
                .count(),
            2
        );
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
        }
        std::fs::write(path, body).unwrap_or_else(|error| panic!("{error}"));
    }

    const LEGACY: &str = r#"{
        "model_fast": "m-fast",
        "judge_enabled": false,
        "never_store_patterns": ["secret\\w+"],
        "namespaces": [{"name": "team"}, {"name": "scratch"}],
        "signal_words": {"high": ["decid\\w*"], "medium": [], "low": ["remember"]},
        "agent_overrides": {"google:1": {"limit": 4, "observeEvents": ["user-prompt-recall"]}},
        "alarm_window_hours": 24
    }"#;

    #[tokio::test]
    async fn a_legacy_json_file_is_converted_once_and_kept_as_migrated() {
        let dir = temp_dir("memory-settings-migrate-");
        let config = config_at(&dir.path().to_string_lossy());
        let legacy = legacy_settings_path(&config.data_dir);
        write_file(&legacy, LEGACY);
        let handle = open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let want =
            r#"{"google:1":{"limit":4,"observeEvents":["context.resolve","message.received"]}}"#;
        assert_eq!(
            effective_get(handle.read(), "agent_overrides").map(JsonValue::to_json_string),
            Some(want.to_owned())
        );
        assert_eq!(
            effective_get(handle.read(), "model_fast"),
            Some(&JsonValue::String("m-fast".to_owned()))
        );
        assert_eq!(
            effective_get(handle.read(), "judge_enabled"),
            Some(&JsonValue::Bool(false))
        );
        assert!(!legacy.exists());
        let kept = legacy.with_file_name("settings.json.migrated");
        assert_eq!(std::fs::read_to_string(kept).unwrap_or_default(), LEGACY);
        let path = settings_path(&config.data_dir);
        let body = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!body.contains("alarm_window_hours"), "{body}");
        let stored = toml_json::parse(&body).unwrap_or(JsonValue::Null);
        assert_eq!(
            stored.get("agent_overrides").map(JsonValue::to_json_string),
            Some(want.to_owned())
        );
        assert!(
            stored
                .get("namespaces")
                .is_some_and(|n| n.as_array().is_some_and(|a| a.len() == 2))
        );
        open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(std::fs::read_to_string(&path).unwrap_or_default(), body);
    }

    #[tokio::test]
    async fn settings_toml_wins_over_a_leftover_json_file() {
        let dir = temp_dir("memory-settings-both-");
        let config = config_at(&dir.path().to_string_lossy());
        write_file(
            &legacy_settings_path(&config.data_dir),
            r#"{"model_fast":"from-json"}"#,
        );
        write_file(
            &settings_path(&config.data_dir),
            "model_fast = \"from-toml\"\n",
        );
        let handle = open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "model_fast"),
            Some(&JsonValue::String("from-toml".to_owned()))
        );
        assert!(legacy_settings_path(&config.data_dir).exists());
    }

    #[tokio::test]
    async fn every_default_and_a_rich_store_survive_the_toml_round_trip() {
        let rich = JsonValue::from_json_str(LEGACY).unwrap_or(JsonValue::Null);
        let mut stores = vec![store_defaults()];
        if let Ok(entries) = parse_store(&rich) {
            stores.push(entries);
        }
        for store in stores {
            let text = render_store(&store);
            let back = toml_json::parse(&text).unwrap_or(JsonValue::Null);
            let reparsed = parse_store(&back).unwrap_or_else(|error| panic!("{error}"));
            let ordered = |entries: &StoreEntries| {
                let mut v = entries.clone();
                v.sort_by(|a, b| a.0.cmp(&b.0));
                JsonValue::Object(v).to_json_string()
            };
            assert_eq!(ordered(&reparsed), ordered(&store), "{text}");
        }
    }

    #[tokio::test]
    async fn a_broken_settings_toml_names_the_file() {
        let dir = temp_dir("memory-settings-broken-");
        let config = config_at(&dir.path().to_string_lossy());
        write_file(&settings_path(&config.data_dir), "model_fast = [\n");
        let err = read_store_async(&config.data_dir).await.err();
        assert!(
            err.is_some_and(|e| e.to_string().starts_with("settings.toml is invalid")),
            "broken file must be refused by name"
        );
    }

    #[tokio::test]
    async fn the_handle_re_reads_the_store_it_writes() {
        let dir = temp_dir("memory-settings-handle-");
        let config = config_at(&dir.path().to_string_lossy());
        let mut handle = open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judge_enabled"),
            Some(&JsonValue::Bool(true))
        );
        handle
            .write(
                &patch(r#"{"judge_enabled":false}"#),
                "google:abc",
                "2026-10-16T00:00:00.000Z",
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judge_enabled"),
            Some(&JsonValue::Bool(false)),
            "the handle's snapshot follows its own write"
        );
        write_store(
            &config,
            &patch(r#"{"judge_enabled":true}"#),
            "google:abc",
            "2026-10-16T00:00:01.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judge_enabled"),
            Some(&JsonValue::Bool(false)),
            "the snapshot is stale until it is refreshed"
        );
        handle
            .refresh()
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judge_enabled"),
            Some(&JsonValue::Bool(true))
        );
    }

    #[tokio::test]
    async fn a_refused_write_leaves_the_file_exactly_as_it_was() {
        let dir = temp_dir("memory-settings-refuse-");
        let config = config_at(&dir.path().to_string_lossy());
        seed_store(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let before = std::fs::read_to_string(settings_path(&config.data_dir))
            .unwrap_or_else(|error| panic!("{error}"));
        for raw in [
            r#"{"listen_port":9}"#,
            r#"{"nope":1}"#,
            r#"{"journal_max_age_days":1}"#,
            r#"{"storage_driver":"postgres"}"#,
        ] {
            let result = write_store(&config, &patch(raw), "actor", "at").await;
            assert!(result.is_err(), "{raw} should have been refused");
        }
        assert_eq!(
            std::fs::read_to_string(settings_path(&config.data_dir))
                .unwrap_or_else(|error| panic!("{error}")),
            before,
            "a refused write never touches the file"
        );
        assert!(
            !audit_path(&config.data_dir).exists(),
            "a refused write never audits"
        );
    }

    #[tokio::test]
    async fn the_effective_config_keeps_the_store_wins_the_config_second() {
        let dir = temp_dir("memory-settings-resolve-");
        let config = config_at(&dir.path().to_string_lossy());
        let store = vec![
            ("judge_enabled".to_owned(), JsonValue::Bool(false)),
            ("llm_api_key".to_owned(), JsonValue::String(String::new())),
        ];
        let effective = resolve(&config, &store);
        assert_eq!(
            effective_get(&effective, "judge_enabled"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            effective_get(&effective, "llm_api_key"),
            None,
            "an emptied secret is a cleared secret"
        );
        assert!(effective_get(&effective, "configKeyPlease").is_none());
        assert_eq!(
            effective_get(&effective, "model_fast"),
            Some(&JsonValue::String("gpt-5.5".to_owned())),
            "the config value is still there"
        );
    }

    #[test]
    fn a_namespace_keeps_its_profiles_through_the_store() {
        let raw = patch(r#"{"namespaces":[{"name":"work","profiles":["coding","product"]}]}"#);
        let store = parse_store(&raw).unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(
            effective_get(&store, "namespaces"),
            Some(&patch(
                r#"[{"name":"work","profiles":["coding","product"]}]"#
            ))
        );

        let bad = patch(r#"{"namespaces":[{"name":"work","profiles":["Bad Id"]}]}"#);

        assert!(parse_store(&bad).is_err());
    }

    #[test]
    fn personal_upgrade_preserves_models_and_projects_without_hosted_state() {
        let legacy = patch(
            r#"{
            "model_fast": "preserved-fast-model",
            "llm_api_key": "preserved-test-key",
            "namespaces": [
                {"name": "team", "readPrincipals": ["alice"], "writePrincipals": ["alice"]},
                {"name": "scratch", "readPrincipals": [], "writePrincipals": []}
            ],
            "agent_overrides": {"capture": {"scope": "private", "observeEvents": ["message.received"]}},
            "privateTiers": true,
            "identityAllowList": ["alice"],
            "credentialIndex": {},
            "tokenLabels": {},
            "machineClients": {}
        }"#,
        );
        let store = parse_store(&legacy).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(&store, "model_fast"),
            Some(&patch(r#""preserved-fast-model""#))
        );
        assert_eq!(
            effective_get(&store, "llm_api_key"),
            Some(&patch(r#""preserved-test-key""#))
        );
        assert_eq!(
            effective_get(&store, "namespaces"),
            Some(&patch(r#"[{"name":"team"},{"name":"scratch"}]"#))
        );
        assert_eq!(
            effective_get(&store, "agent_overrides"),
            Some(&patch(
                r#"{"capture":{"observeEvents":["message.received"]}}"#
            ))
        );
        assert!(!store.iter().any(|(key, _)| matches!(
            key.as_str(),
            "privateTiers"
                | "identityAllowList"
                | "credentialIndex"
                | "tokenLabels"
                | "machineClients"
        )));
        assert!(parse_store(&patch(r#"{"unknownFutureSetting":1}"#)).is_err());
    }

    #[test]
    fn a_settings_file_holding_removed_keys_still_loads() {
        let legacy = patch(
            r#"{
            "model_fast": "preserved-fast-model",
            "maintenance_proposal_only": false,
            "retention_archive_days": 365,
            "retention_protected_categories": ["decision"],
            "alarm_window_hours": 24,
            "telegram_chat_id": "1"
        }"#,
        );
        let store = parse_store(&legacy).unwrap_or_else(|error| panic!("{error}"));
        let keys: Vec<&str> = store.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["model_fast"]);
    }
    #[tokio::test]
    async fn concurrent_agent_override_updates_and_reset_preserve_other_identities() {
        let dir = temp_dir("memory-settings-agent-overrides-");
        let config = config_at(&dir.path().to_string_lossy());
        let set_agent = |id: &'static str, value: Option<JsonValue>| {
            move |current: &StoreEntries| -> Result<StoreEntries, SettingsError> {
                let mut overrides = effective_get(current, "agent_overrides")
                    .and_then(JsonValue::as_object)
                    .map(|fields| fields.to_vec())
                    .unwrap_or_default();
                overrides.retain(|(existing, _)| existing != id);
                if let Some(value) = value {
                    overrides.push((id.to_owned(), value));
                }
                let mut next = current.clone();
                match next.iter_mut().find(|(key, _)| key == "agent_overrides") {
                    Some((_, slot)) => *slot = JsonValue::Object(overrides),
                    None => next.push(("agent_overrides".to_owned(), JsonValue::Object(overrides))),
                }
                Ok(next)
            }
        };

        let (first, second) = tokio::join!(
            update_store_with(
                &config,
                "operator",
                "2026-11-06T00:00:00.000Z",
                set_agent(
                    "agent-a",
                    Some(patch(r#"{"observeEvents":["message.received"]}"#))
                ),
            ),
            update_store_with(
                &config,
                "operator",
                "2026-11-06T00:00:00.000Z",
                set_agent(
                    "agent-b",
                    Some(patch(r#"{"observeEvents":["context.resolve"]}"#))
                ),
            ),
        );
        first.unwrap_or_else(|error| panic!("{error}"));
        second.unwrap_or_else(|error| panic!("{error}"));
        let concurrent = read_store_async(&config.data_dir)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let overrides = effective_get(&concurrent, "agent_overrides")
            .unwrap_or_else(|| panic!("persisted agent overrides"));
        assert_eq!(
            overrides.get("agent-a"),
            Some(&patch(r#"{"observeEvents":["message.received"]}"#))
        );
        assert_eq!(
            overrides.get("agent-b"),
            Some(&patch(r#"{"observeEvents":["context.resolve"]}"#))
        );

        update_store_with(
            &config,
            "operator",
            "2026-11-06T00:01:00.000Z",
            set_agent("agent-a", None),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let persisted = read_store_async(&config.data_dir)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(&persisted, "agent_overrides"),
            Some(&patch(
                r#"{"agent-b":{"observeEvents":["context.resolve"]}}"#
            ))
        );
    }
}
