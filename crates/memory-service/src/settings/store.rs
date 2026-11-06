//! The settings store's mechanics: resolve, read, seed, write, audit, describe.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_store::registry::{read_state, with_state_lock, write_state_file};

use crate::agent_settings::migrate_stored_settings;
use crate::config::Config;
use crate::config::validate::type_name;
use crate::extraction::extraction_instruction;
use crate::signal::default_signal_words;

use super::schema::{
    AUDIT_TAIL, SECRET_KEYS, SettingsError, StoreEntries, editable_keys, parse_patch,
};
/// `state/settings.json`, the resource the store is bound to.
pub const SETTINGS_RESOURCE: &str = "settings.json";

/// The audit trail's note about the optional systemd timer.
pub const SYSTEMD_TIMER_NOTE: &str = "The systemd timer in deploy/ is optional; disable it while the in-process schedule is on, or the janitor runs twice a day.";

#[must_use]
pub fn settings_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join("settings.json")
}

#[must_use]
pub fn audit_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("state").join("audit.jsonl")
}

// ---------------------------------------------------------------------------
// Defaults and resolution.

/// The store defaults: what a key has when neither the config nor the store
/// mentions it.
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
    put("signalWords", JsonValue::Object(words));
    put(
        "extractionInstruction",
        JsonValue::String(extraction_instruction()),
    );
    put("judgeEnabled", JsonValue::Bool(true));
    put("correctionsEnabled", JsonValue::Bool(true));
    put("neverStorePatterns", JsonValue::Array(Vec::new()));
    put(
        "janitorSchedule",
        JsonValue::Object(vec![
            ("enabled".to_owned(), JsonValue::Bool(true)),
            (
                "timeOfDay".to_owned(),
                JsonValue::String("03:00".to_owned()),
            ),
        ]),
    );
    put("janitorMode", JsonValue::String("auto".to_owned()));
    put(
        "janitorBudget",
        JsonValue::Object(vec![
            ("maxLlmCalls".to_owned(), JsonValue::Number(25.0)),
            ("maxUsd".to_owned(), JsonValue::Number(1.0)),
        ]),
    );
    put("recallJournalRetentionDays", JsonValue::Number(7.0));
    put("agentSilenceHours", JsonValue::Number(24.0));
    put("auditRetentionDays", JsonValue::Number(90.0));
    put("agentOverrides", JsonValue::Object(Vec::new()));
    entries
}

/// `{...config, ...defaults}`: the base every resolution starts from, in the
/// order an ECMAScript spread produces (config keys first, then the defaults
/// it does not carry).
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
        // Only `undefined` is skipped in Node, and a JSON store cannot carry
        // one; a null is written through like any other value.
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
    if !store.iter().any(|(k, _)| k == "janitorMode")
        && store
            .iter()
            .any(|(k, v)| k == "maintenanceProposalOnly" && v.as_bool() == Some(true))
        && let Some((_, mode)) = out.iter_mut().find(|(k, _)| k == "janitorMode")
    {
        *mode = JsonValue::String("propose".to_owned());
    }
    out
}

/// One key of a resolved object.
#[must_use]
pub fn effective_get<'a>(effective: &'a StoreEntries, key: &str) -> Option<&'a JsonValue> {
    effective
        .iter()
        .find(|(entry_key, _)| entry_key == key)
        .map(|(_, value)| value)
}

// ---------------------------------------------------------------------------
// The file: reading, seeding, writing.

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
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "privateTiers"
                    | "identityAllowList"
                    | "credentialIndex"
                    | "tokenLabels"
                    | "machineClients"
            )
        })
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
            ("agentOverrides", JsonValue::Object(overrides)) => {
                for (_, value) in overrides {
                    if let JsonValue::Object(fields) = value {
                        fields.retain(|(key, _)| key != "scope");
                    }
                }
            }
            _ => {}
        }
    }
    let mut kept = JsonValue::Object(personal);
    if raw.get("janitorMode").is_none()
        && raw
            .get("maintenanceProposalOnly")
            .and_then(JsonValue::as_bool)
            == Some(true)
    {
        kept.object_insert("janitorMode", JsonValue::String("propose".to_owned()));
    }
    migrate_stored_settings(&kept).unwrap_or(kept)
}

/// The store's schema check: every editable key is validated, an unknown key
/// refuses, and the result is returned in schema order.
pub fn parse_store(raw: &JsonValue) -> Result<StoreEntries, SettingsError> {
    let stripped = upgraded_store(raw);
    let JsonValue::Object(entries) = &stripped else {
        return Err(SettingsError::message(
            "settings.json is invalid - <root>: Expected object, received ".to_owned()
                + type_name(&stripped),
        ));
    };
    match super::schema::validate_entries(entries) {
        Ok(parsed) => Ok(parsed),
        Err(issues) => Err(SettingsError::message(format!(
            "settings.json is invalid - {}",
            issues.join("; ")
        ))),
    }
}

/// `readStoreAsync`: the resource, parsed. A missing file is an empty store.
pub async fn read_store_async(data_dir: &str) -> Result<StoreEntries, SettingsError> {
    match read_state(&settings_path(data_dir)).await {
        Ok(None) => Ok(Vec::new()),
        Ok(Some(raw)) => {
            let parsed = JsonValue::from_json_str(&raw).unwrap_or(JsonValue::Null);
            parse_store(&parsed)
        }
        Err(error) => Err(SettingsError::message(error.to_string())),
    }
}

/// The synchronous read the Node port keeps a stat-cache around. The Rust port
/// reads through the state store, whose filesystem arm already short-circuits
/// unchanged files, so no second cache is layered here (it would be the
/// cross-process staleness).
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
    format!(
        "{}\n",
        JsonValue::Object(store.to_vec()).to_json_pretty_string()
    )
}

/// Creates the store from the config on first start; a present file is left
/// alone.
pub async fn seed_store(config: &Config) -> Result<(), SettingsError> {
    let path = settings_path(&config.data_dir);
    if matches!(read_state(&path).await, Ok(Some(_))) {
        return Ok(());
    }
    let seeded = editable_of(&resolve(config, &Vec::new()));
    write_state_file(&path, &render_store(&seeded))
        .await
        .map_err(|error| SettingsError::message(error.to_string()))
}

/// The outcome of a write: the resolved configuration afterwards and the keys
/// whose value changed.
#[derive(Debug, Clone)]
pub struct WriteOutcome {
    pub effective: StoreEntries,
    pub changed: Vec<String>,
    pub work: bool,
}

/// `writeStore`: validate, lock, read, merge, invariant-check, write, audit.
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

/// `parsePatch`'s compilation step: the operator patterns a patch carries are
/// compiled before anything is written, so a pattern the matcher cannot honour
/// is refused rather than stored (Node compiles `neverStorePatterns` first,
/// then `signalWords`; the order is kept because it decides which message a
/// patch with two bad patterns reports).
fn compile_patch_patterns(parsed: &[(String, JsonValue)]) -> Result<(), SettingsError> {
    let find = |key: &str| {
        parsed
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value)
    };
    if let Some(value) = find("neverStorePatterns")
        && let Some(items) = value.as_array()
    {
        let patterns: Vec<String> = items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect();
        crate::sanitize::compile_never_store(&patterns)
            .map_err(|error| SettingsError::message(error.message().to_owned()))?;
    }
    if let Some(value) = find("signalWords") {
        let words = crate::signal::SignalWords::from_json(value);
        crate::signal::CompiledSignals::compile(&words)
            .map_err(|error| SettingsError::message(error.message().to_owned()))?;
    }
    Ok(())
}

/// The cross-key rules, read off a resolved object.
fn invariant_of(effective: &StoreEntries) -> Option<String> {
    let number = |key: &str| -> u32 {
        match effective_get(effective, key) {
            Some(JsonValue::Number(value)) if *value >= 0.0 => *value as u32,
            _ => 0,
        }
    };
    let default_namespace = match effective_get(effective, "defaultNamespace") {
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
                    }),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
    crate::config::config_invariant(
        number("journalMaxAgeDays"),
        number("journalRetentionDays"),
        number("alarmWindowHours"),
        number("alarmBaselineDays"),
        &default_namespace,
        &namespaces,
    )
}

// ---------------------------------------------------------------------------
// The audit trail.

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub at: String,
    pub token_id: String,
    pub key: String,
    pub from: JsonValue,
    pub to: JsonValue,
}

impl AuditEntry {
    /// The line's bytes: `{at, tokenId, key, from, to}` in that key order.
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

/// The newest `limit` entries, newest first.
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

/// Every key the audited store has ever been written with, so "never set" is
/// decidable. The autonomy upgrade is its caller; nothing in this crate uses
/// it yet, which is why the crate keeps it exported rather than private.
#[allow(dead_code)]
pub async fn audited_keys(data_dir: &str) -> Result<Vec<String>, SettingsError> {
    let raw = match read_state(&audit_path(data_dir)).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(Vec::new()),
        Err(error) => return Err(SettingsError::message(error.to_string())),
    };
    let mut keys: Vec<String> = Vec::new();
    for entry in parse_audit_lines(&raw) {
        if let Some(key) = entry.get("key").and_then(JsonValue::as_str)
            && !keys.iter().any(|existing| existing == key)
        {
            keys.push(key.to_owned());
        }
    }
    Ok(keys)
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

/// `Date.parse` for the timestamps the audit writes: ISO-8601 with a `Z`.
fn parse_iso_ms(value: &str) -> Option<f64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    Some(parsed.timestamp_millis() as f64)
}

// ---------------------------------------------------------------------------
// The description view.

pub type Source = &'static str;

#[derive(Debug, Clone)]
pub struct SettingsView {
    pub values: Vec<(String, JsonValue)>,
    pub sources: Vec<(String, Source)>,
    pub read_only: Vec<(String, JsonValue)>,
    pub secrets: Vec<(String, &'static str)>,
    pub narrative: Vec<String>,
    /// The janitor's clock: the zone this process resolves, the next
    /// fire after now with the ledger's last fired day taken into account, and
    /// the upcoming runs when the schedule is a cron expression.
    pub janitor_clock: JanitorClock,
    pub audit: Vec<JsonValue>,
}

/// `janitorClock` on the wire: `timeZone`, `nextRunAt` and, for a cron
/// schedule, `upcomingRuns`.
#[derive(Debug, Clone, PartialEq)]
pub struct JanitorClock {
    pub time_zone: String,
    pub next_run_at: Option<String>,
    pub upcoming_runs: Option<Vec<String>>,
}

#[must_use]
pub fn secret_presence(key: &str, effective: &StoreEntries) -> &'static str {
    match effective_get(effective, key) {
        None | Some(JsonValue::Null) => "unset",
        Some(JsonValue::String(text)) if text.is_empty() => "unset",
        Some(_) => "set",
    }
}

/// `describeSettings`: values, where each came from, the read-only half, the
/// secret presence map, the narrative and the audit tail.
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
    let janitor_clock = janitor_clock_of(config, &effective).await;
    Ok(SettingsView {
        values,
        sources,
        read_only,
        secrets,
        narrative: narrative(&effective),
        janitor_clock,
        audit: read_audit_tail(&config.data_dir, AUDIT_TAIL).await?,
    })
}

/// The clock Node renders from `Intl.DateTimeFormat().resolvedOptions()
/// .timeZone`, `nextScheduledAt(schedule, Date.now(), await
/// lastScheduledDay(...))` and — for a cron schedule — `nextCronRuns`.
async fn janitor_clock_of(config: &Config, effective: &StoreEntries) -> JanitorClock {
    use crate::janitor::schedule::{
        cron_of, default_zone, enabled, last_scheduled_day, next_scheduled_at, schedule_of,
    };
    let zone = default_zone();
    let schedule = schedule_of(&json_of_effective(effective)).clone();
    let now_ms = now_epoch_ms();
    // An unreadable ledger seeds as "unknown", the same as no run: the clock
    // describes the next fire rather than failing the description view over it.
    let data_dir = std::path::Path::new(&config.data_dir);
    let last_day = last_scheduled_day(data_dir, zone).await.ok().flatten();
    let next_run_at = next_scheduled_at(&schedule, now_ms, last_day.as_deref(), zone);
    let upcoming_runs = match (enabled(&schedule), cron_of(&schedule)) {
        (true, Some(cron)) => Some(crate::janitor_cron::next_cron_runs(cron, now_ms, 3, zone)),
        _ => None,
    };
    JanitorClock {
        time_zone: zone.name().to_owned(),
        next_run_at,
        upcoming_runs,
    }
}

/// The effective store as one JSON object; the janitor clock reads the
/// schedule out of it the way every other schedule consumer does.
fn json_of_effective(effective: &StoreEntries) -> JsonValue {
    JsonValue::Object(effective.clone())
}

/// `Date.now`.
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

/// The effective ingest policy as sentences: what is sent, when, and what is
/// kept.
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
    let extraction_min_chars = number("extractionMinChars");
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
        plural(number("bufferMaxTurns"), "turn"),
        plural(number("bufferMaxMinutes"), "minute")
    );
    let instruction = if text("extractionInstruction") == extraction_instruction() {
        "the built-in instruction"
    } else {
        "a custom instruction"
    };
    let model_fast = text("modelFast");
    let extraction = format!("Extraction runs on {model_fast} with {instruction}.");
    let judge = if flag("judgeEnabled") {
        format!(
            "Each extracted fact is then judged for durability on {model_fast}; a fact that will not matter in a month is refused."
        )
    } else {
        "The durability judge is off; every extracted fact that passes screening is written."
            .to_owned()
    };
    let never_store = list("neverStorePatterns");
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
        render_number(effective_get(effective, "semanticDedupThreshold"))
    );
    let journal = format!(
        "The ingest journal keeps refused text for {} and its entries for {}.",
        plural(number("journalRetentionDays"), "day"),
        plural(number("journalMaxAgeDays"), "day")
    );
    let corrections = if flag("correctionsEnabled") {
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
        janitor_narrative(effective),
    ]
}

fn list_of_signal<'a>(effective: &'a StoreEntries, level: &str) -> Vec<&'a str> {
    match effective_get(effective, "signalWords").and_then(JsonValue::as_object) {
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

/// The janitor's clock as a sentence, with the timer note the UI shows beside
/// the toggle.
#[must_use]
pub fn janitor_narrative(effective: &StoreEntries) -> String {
    if effective_get(effective, "janitorMode").and_then(JsonValue::as_str) == Some("off") {
        return "The janitor is off. Pending jobs stay queued.".to_owned();
    }
    let schedule = effective_get(effective, "janitorSchedule");
    let field =
        |name: &str| -> Option<JsonValue> { schedule.and_then(|value| value.get(name)).cloned() };
    let enabled = matches!(field("enabled"), Some(JsonValue::Bool(true)));
    let posture =
        if effective_get(effective, "janitorMode").and_then(JsonValue::as_str) == Some("propose") {
            "proposes its changes for review"
        } else {
            "applies its decisions on its own"
        };
    if !enabled {
        return format!(
            "The in-process janitor schedule is off; runs happen on demand, or from the optional systemd timer in deploy/, and each one {posture}."
        );
    }
    if let Some(JsonValue::String(cron)) = field("cron") {
        return format!(
            "The janitor follows cron {cron} on the server clock and {posture}. {SYSTEMD_TIMER_NOTE}"
        );
    }
    let days = field("daysOfWeek").and_then(|value| value.as_array().map(<[JsonValue]>::to_vec));
    let cadence = match days {
        None => "every day".to_owned(),
        Some(days) => {
            let names = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
            format!(
                "on {}",
                days.iter()
                    .filter_map(|day| day.as_f64())
                    .map(|day| names.get(day as usize).copied().unwrap_or_default())
                    .collect::<Vec<&str>>()
                    .join(", ")
            )
        }
    };
    let window = match field("windowMinutes") {
        Some(JsonValue::Number(minutes)) => format!(
            " It starts only within {} minutes of that time.",
            render_number(Some(&JsonValue::Number(minutes)))
        ),
        _ => String::new(),
    };
    let time_of_day = match field("timeOfDay") {
        Some(JsonValue::String(text)) => text,
        _ => String::new(),
    };
    format!(
        "The janitor runs in-process {cadence} at {time_of_day} local time and {posture}.{window} {SYSTEMD_TIMER_NOTE}"
    )
}

// ---------------------------------------------------------------------------
// The store handle the rest of the service holds.

/// The handle a long-lived caller holds: it re-reads on demand, because the
/// store is shared state (an operator's edit, a CLI write, another request).
pub struct SettingsStore {
    config: Config,
    snapshot: StoreEntries,
}

impl SettingsStore {
    /// The resolved configuration as of the last read.
    #[must_use]
    pub fn read(&self) -> &StoreEntries {
        &self.snapshot
    }

    /// Re-reads and re-resolves (`openSettingsAsync`'s `refresh`).
    pub async fn refresh(&mut self) -> Result<(), SettingsError> {
        self.snapshot = resolve(
            &self.config,
            &read_store_async(&self.config.data_dir).await?,
        );
        Ok(())
    }

    /// The audited write path, with the handle's snapshot kept in step.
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

    /// The description view, re-read from disk.
    pub async fn describe(
        &self,
        env: &crate::env_compat::Env,
    ) -> Result<SettingsView, SettingsError> {
        describe_settings(&self.config, env).await
    }
}

async fn migrate_store(config: &Config) -> Result<(), SettingsError> {
    let path = settings_path(&config.data_dir);
    with_state_lock(&path, || async {
        let raw = read_state(&path)
            .await
            .map_err(|error| SettingsError::message(error.to_string()))?;
        let Some(next) = raw
            .and_then(|raw| JsonValue::from_json_str(&raw).ok())
            .and_then(|parsed| migrate_stored_settings(&parsed))
        else {
            return Ok(());
        };
        write_state_file(&path, &format!("{}\n", next.to_json_pretty_string()))
            .await
            .map_err(|error| SettingsError::message(error.to_string()))
    })
    .await
}

/// `openSettings`: seed on first start, then hand out a handle that resolves
/// against the store and re-reads on every `refresh`/`write`.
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
        let raw = JsonValue::from_json_str(&format!(r#"{{"dataDir":"{data_dir}"}}"#))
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
        assert!(raw.ends_with("}\n"), "the file ends with a newline");
        let parsed = match JsonValue::from_json_str(&raw) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{error}"),
        };
        let keys: Vec<&str> = match parsed.as_object() {
            Some(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
            None => panic!("not an object"),
        };
        // The seeded values follow the generic editable schema order.
        assert!(!keys.is_empty(), "the seeded key set is nonempty");
        let mut remaining = editable_keys().into_iter();
        for key in &keys {
            assert!(
                remaining.any(|schema_key| schema_key == *key),
                "{key} is out of schema order"
            );
        }
        assert_eq!(keys[0], "namespaces");
        // A second seed leaves the file alone.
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
            &patch(r#"{"judgeEnabled":false,"llmApiKey":"sk-test"}"#),
            "google:abc",
            "2026-10-16T00:00:00.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        // The audit order follows the *parsed* patch, which is schema-ordered
        // (`llmApiKey` sits before `judgeEnabled` in the schema).
        assert_eq!(outcome.changed, ["llmApiKey", "judgeEnabled"]);
        let audit = std::fs::read_to_string(audit_path(&config.data_dir))
            .unwrap_or_else(|error| panic!("{error}"));
        let lines: Vec<&str> = audit.lines().collect();
        assert_eq!(lines.len(), 2, "the audit lines: {audit:?}");
        assert!(
            lines[0].contains(r#""key":"llmApiKey""#)
                && lines[0].contains(r#""from":"unset","to":"set""#),
            "the secret's value is redacted, never written: {}",
            lines[0]
        );
        assert!(
            lines[1].contains(r#""key":"judgeEnabled""#)
                && lines[1].contains(r#""from":true,"to":false"#),
            "{}",
            lines[1]
        );
        // A second identical write is no work and appends nothing.
        let again = write_store(
            &config,
            &patch(r#"{"judgeEnabled":false}"#),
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

    #[tokio::test]
    async fn a_pre_aclp_override_loads_migrated_and_is_rewritten_once() {
        let dir = temp_dir("memory-settings-migrate-");
        let config = config_at(&dir.path().to_string_lossy());
        let path = settings_path(&config.data_dir);
        if let Some(parent) = Path::new(&path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
        }
        std::fs::write(
            &path,
            r#"{"agentOverrides":{"google:1":{"limit":4,"observeEvents":["user-prompt-recall"]}}}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let handle = open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let want =
            r#"{"google:1":{"limit":4,"observeEvents":["context.resolve","message.received"]}}"#;
        assert_eq!(
            effective_get(handle.read(), "agentOverrides").map(JsonValue::to_json_string),
            Some(want.to_owned())
        );
        let body = std::fs::read_to_string(&path).unwrap_or_default();
        let stored = JsonValue::from_json_str(&body).unwrap_or(JsonValue::Null);
        assert_eq!(
            stored.get("agentOverrides").map(JsonValue::to_json_string),
            Some(want.to_owned())
        );
        open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(std::fs::read_to_string(&path).unwrap_or_default(), body);
    }

    #[tokio::test]
    async fn the_handle_re_reads_the_store_it_writes() {
        let dir = temp_dir("memory-settings-handle-");
        let config = config_at(&dir.path().to_string_lossy());
        let mut handle = open_settings(&config)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judgeEnabled"),
            Some(&JsonValue::Bool(true))
        );
        handle
            .write(
                &patch(r#"{"judgeEnabled":false}"#),
                "google:abc",
                "2026-10-16T00:00:00.000Z",
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judgeEnabled"),
            Some(&JsonValue::Bool(false)),
            "the handle's snapshot follows its own write"
        );
        // A write from elsewhere (the CLI, another request) is picked up by
        // the next refresh.
        write_store(
            &config,
            &patch(r#"{"judgeEnabled":true}"#),
            "google:abc",
            "2026-10-16T00:00:01.000Z",
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judgeEnabled"),
            Some(&JsonValue::Bool(false)),
            "the snapshot is stale until it is refreshed"
        );
        handle
            .refresh()
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(handle.read(), "judgeEnabled"),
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
            r#"{"listenPort":9}"#,
            r#"{"nope":1}"#,
            r#"{"journalMaxAgeDays":1}"#,
            r#"{"storageDriver":"postgres"}"#,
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
            ("judgeEnabled".to_owned(), JsonValue::Bool(false)),
            ("llmApiKey".to_owned(), JsonValue::String(String::new())),
        ];
        let effective = resolve(&config, &store);
        assert_eq!(
            effective_get(&effective, "judgeEnabled"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            effective_get(&effective, "llmApiKey"),
            None,
            "an emptied secret is a cleared secret"
        );
        assert!(effective_get(&effective, "configKeyPlease").is_none());
        assert_eq!(
            effective_get(&effective, "modelFast"),
            Some(&JsonValue::String("gpt-5.5".to_owned())),
            "the config value is still there"
        );
    }

    #[test]
    fn personal_upgrade_preserves_models_and_projects_without_hosted_state() {
        let legacy = patch(
            r#"{
            "modelFast": "preserved-fast-model",
            "llmApiKey": "preserved-test-key",
            "namespaces": [
                {"name": "team", "readPrincipals": ["alice"], "writePrincipals": ["alice"]},
                {"name": "scratch", "readPrincipals": [], "writePrincipals": []}
            ],
            "agentOverrides": {"capture": {"scope": "private", "observeEvents": ["message.received"]}},
            "privateTiers": true,
            "identityAllowList": ["alice"],
            "credentialIndex": {},
            "tokenLabels": {},
            "machineClients": {}
        }"#,
        );
        let store = parse_store(&legacy).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            effective_get(&store, "modelFast"),
            Some(&patch(r#""preserved-fast-model""#))
        );
        assert_eq!(
            effective_get(&store, "llmApiKey"),
            Some(&patch(r#""preserved-test-key""#))
        );
        assert_eq!(
            effective_get(&store, "namespaces"),
            Some(&patch(r#"[{"name":"team"},{"name":"scratch"}]"#))
        );
        assert_eq!(
            effective_get(&store, "agentOverrides"),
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
    #[tokio::test]
    async fn concurrent_agent_override_updates_and_reset_preserve_other_identities() {
        let dir = temp_dir("memory-settings-agent-overrides-");
        let config = config_at(&dir.path().to_string_lossy());
        let set_agent = |id: &'static str, value: Option<JsonValue>| {
            move |current: &StoreEntries| -> Result<StoreEntries, SettingsError> {
                let mut overrides = effective_get(current, "agentOverrides")
                    .and_then(JsonValue::as_object)
                    .map(|fields| fields.to_vec())
                    .unwrap_or_default();
                overrides.retain(|(existing, _)| existing != id);
                if let Some(value) = value {
                    overrides.push((id.to_owned(), value));
                }
                let mut next = current.clone();
                match next.iter_mut().find(|(key, _)| key == "agentOverrides") {
                    Some((_, slot)) => *slot = JsonValue::Object(overrides),
                    None => next.push(("agentOverrides".to_owned(), JsonValue::Object(overrides))),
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
        let overrides = effective_get(&concurrent, "agentOverrides")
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
            effective_get(&persisted, "agentOverrides"),
            Some(&patch(
                r#"{"agent-b":{"observeEvents":["context.resolve"]}}"#
            ))
        );
    }
}
