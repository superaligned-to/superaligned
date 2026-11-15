//! Focused settings-store contract tests for durable writes and refusal atomicity.
//!
//! Historical fixture data supplies representative generic patches; it is not
//! used as a byte-for-byte settings schema or wording oracle.

#![recursion_limit = "256"]

use std::path::Path;

use bfm_core::compat::Env;
use bfm_service::config::{Config, parse_config};
use bfm_service::settings::{
    audit_path, describe_settings, read_store_async, seed_store, settings_path, write_store,
};
use bfm_tests::temp_dir;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/config/settings-cases.json");
const FIXTURE_HOME: &str = "/fixture-home";

fn fixture() -> Value {
    match serde_json::from_str::<Value>(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn config_for(data_dir: &str) -> Config {
    let raw = Value::Object(
        vec![
            ("data_dir".to_owned(), Value::String(data_dir.to_owned())),
            (
                "storage_driver".to_owned(),
                Value::String("sqlite".to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    );
    match parse_config(&raw, &Env::new(), FIXTURE_HOME) {
        Ok(config) => config,
        Err(error) => panic!("{error}"),
    }
}

async fn file_bytes(path: &Path) -> String {
    bfm_store::registry::read_state(path)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

#[tokio::test]
async fn generic_setting_patch_is_retained_and_resolved() {
    let dir = temp_dir("memory-settings-generic-");
    let dir_string = dir.path().to_string_lossy().into_owned();
    let config = config_for(&dir_string);
    seed_store(&config)
        .await
        .unwrap_or_else(|error| panic!("seed: {error}"));
    let patch = serde_json::from_str::<Value>(r#"{"mmr_lambda":0.5}"#)
        .unwrap_or_else(|error| panic!("patch: {error}"));
    let outcome = write_store(&config, &patch, "test:actor", "test-time")
        .await
        .unwrap_or_else(|error| panic!("write: {error}"));
    assert!(outcome.changed.iter().any(|key| key == "mmr_lambda"));
    assert!(
        outcome
            .effective
            .iter()
            .any(|(key, value)| key == "mmr_lambda" && value.as_f64() == Some(0.5))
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
        let before = file_bytes(&settings_path(&dir_string)).await;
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
        assert_eq!(
            file_bytes(&settings_path(&dir_string)).await,
            before,
            "{name}"
        );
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
    let raw = Value::Object(
        vec![
            ("data_dir".to_owned(), Value::String(data_dir)),
            (
                "storage_driver".to_owned(),
                Value::String("postgres".to_owned()),
            ),
            ("database_url".to_owned(), Value::String(secret.to_owned())),
        ]
        .into_iter()
        .collect(),
    );
    let config =
        parse_config(&raw, &Env::new(), FIXTURE_HOME).unwrap_or_else(|error| panic!("{error}"));
    let view = describe_settings(&config, &Env::new())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        view.secrets
            .iter()
            .any(|(key, presence)| key == "database_url" && *presence == "set")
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
        let msg = error.to_string();
        assert!(
            msg.starts_with(text(case, "message")) && msg.ends_with(text(case, "detail")),
            "{name}: {msg}"
        );
        let after = read_store_async(&dir_string)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(before, after, "{name}: nothing was written");
    }
}
