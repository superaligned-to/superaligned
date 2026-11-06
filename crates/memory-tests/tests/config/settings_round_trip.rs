//! Focused settings-store contract tests for durable writes and refusal atomicity.
//!
//! Historical fixture data supplies representative generic patches and cron
//! inputs; it is not used as a byte-for-byte settings schema or wording oracle.

use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_service::config::{Config, parse_config};
use memory_service::env_compat::Env;
use memory_service::settings::{
    audit_path, describe_settings, read_store_async, seed_store, settings_path, write_store,
};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/config/settings-cases.json");
const FIXTURE_HOME: &str = "/fixture-home";

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn config_for(data_dir: &str) -> Config {
    let raw = JsonValue::Object(vec![
        ("dataDir".to_owned(), JsonValue::String(data_dir.to_owned())),
        (
            "storageDriver".to_owned(),
            JsonValue::String("filesystem".to_owned()),
        ),
    ]);
    match parse_config(&raw, &Env::new(), FIXTURE_HOME) {
        Ok(config) => config,
        Err(error) => panic!("{error}"),
    }
}

fn file_bytes(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn generic_setting_patch_is_retained_and_resolved() {
    let dir = temp_dir("memory-settings-generic-");
    let dir_string = dir.path().to_string_lossy().into_owned();
    let config = config_for(&dir_string);
    seed_store(&config)
        .await
        .unwrap_or_else(|error| panic!("seed: {error}"));
    let patch = JsonValue::from_json_str(r#"{"mmrLambda":0.5}"#)
        .unwrap_or_else(|error| panic!("patch: {error}"));
    let outcome = write_store(&config, &patch, "test:actor", "test-time")
        .await
        .unwrap_or_else(|error| panic!("write: {error}"));
    assert!(outcome.changed.iter().any(|key| key == "mmrLambda"));
    assert!(
        outcome
            .effective
            .iter()
            .any(|(key, value)| key == "mmrLambda" && value.as_f64() == Some(0.5))
    );
}

#[tokio::test]
async fn invalid_patches_leave_the_store_untouched() {
    let fixture = fixture();
    for case in array(&fixture, "refusals") {
        if matches!(
            text(case, "name"),
            "an-invalid-agent-override-key" | "a-server-managed-key"
        ) {
            continue;
        }
        let name = text(case, "name");
        let dir = temp_dir("memory-settings-refusal-");
        let dir_string = dir.path().to_string_lossy().into_owned();
        let config = config_for(&dir_string);
        seed_store(&config)
            .await
            .unwrap_or_else(|error| panic!("{name}: seed: {error}"));
        let before = file_bytes(&settings_path(&dir_string));
        let error = write_store(
            &config,
            field(case, "patch"),
            "google:abc",
            "2026-10-16T12:00:00.000Z",
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("{name}: expected a refusal"));
        assert!(!error.to_string().is_empty(), "{name}: refusal is reported");
        assert_eq!(file_bytes(&settings_path(&dir_string)), before, "{name}");
        assert!(
            !audit_path(&dir_string).exists(),
            "{name}: a refusal audits nothing"
        );
    }
}

#[tokio::test]
async fn settings_description_masks_secrets() {
    let secret = "postgres://mask-user:mask-password@database.example.test/memory";
    let dir = temp_dir("memory-settings-mask-");
    let data_dir = dir.path().to_string_lossy().into_owned();
    let raw = JsonValue::Object(vec![
        ("dataDir".to_owned(), JsonValue::String(data_dir)),
        (
            "storageDriver".to_owned(),
            JsonValue::String("filesystem".to_owned()),
        ),
        (
            "databaseUrl".to_owned(),
            JsonValue::String(secret.to_owned()),
        ),
    ]);
    let config =
        parse_config(&raw, &Env::new(), FIXTURE_HOME).unwrap_or_else(|error| panic!("{error}"));
    let view = describe_settings(&config, &Env::new())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        view.secrets
            .iter()
            .any(|(key, presence)| key == "databaseUrl" && *presence == "set")
    );
    assert!(!format!("{:?}", view.values).contains("mask-password"));
    assert!(!format!("{:?}", view.secrets).contains("mask-password"));
}

#[tokio::test]
async fn pattern_compilation_refusal_is_atomic() {
    let fixture = fixture();
    for case in array(&fixture, "patternCompilation") {
        let name = text(case, "name");
        let dir = temp_dir("memory-settings-pattern-");
        let dir_string = dir.path().to_string_lossy().into_owned();
        let config = config_for(&dir_string);
        seed_store(&config)
            .await
            .unwrap_or_else(|error| panic!("{name}: seed: {error}"));
        let before = read_store_async(&dir_string)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let error = write_store(&config, field(case, "patch"), "google:abc", "at")
            .await
            .err()
            .unwrap_or_else(|| panic!("{name}: expected pattern refusal"));
        assert!(!error.to_string().is_empty(), "{name}: refusal reported");
        let after = read_store_async(&dir_string)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(before, after, "{name}: nothing was written");
    }
}

/// The expressions Node's parser accepts and the Rust crate does not: `L`
/// (last day of the month) and `#` (nth weekday) are `cron-parser` extensions
/// the workspace's `cron` crate has no equivalent for. Nothing in this port
/// can write a cron expression the janitor could never fire, so the
/// divergence is refused, named, and left to the scheduler, which owns its DST
/// fixtures along with the rest of the corpus. The list is
/// asserted exactly: a corpus or engine change has to update it deliberately.
const CRON_ENGINE_DIVERGENCES: [&str; 2] = ["0 3 * * 5#2", "0 3 L * *"];

#[test]
fn the_recorded_cron_corpus_agrees_with_the_rust_parser() {
    let fixture = fixture();
    let mut divergences: Vec<String> = Vec::new();
    for case in array(&fixture, "cronCorpus") {
        let expression = text(case, "expression");
        let expected = field(case, "valid").as_bool().unwrap_or(false);
        let ours = memory_service::janitor_cron::valid_cron(expression);
        if ours != expected {
            divergences.push(expression.to_owned());
            assert!(expected, "{expression:?}: Rust accepts what Node refuses");
            continue;
        }
    }
    divergences.sort();
    assert_eq!(
        divergences, CRON_ENGINE_DIVERGENCES,
        "the divergence list moved"
    );
}
