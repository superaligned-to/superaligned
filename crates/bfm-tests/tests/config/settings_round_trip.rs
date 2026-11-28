//! The settings description never shows a secret.

use bfm_engine::core::compat::Env;
use bfm_engine::service::config::parse_config;
use bfm_engine::service::settings::describe_settings;
use bfm_tests::temp_dir;
use serde_json::Value;

const FIXTURE_HOME: &str = "/fixture-home";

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
    let access = bfm_engine::core::access::Access::full("test");
    let permit = access.catalog_permit().unwrap_or_else(|e| panic!("{e}"));
    let view = describe_settings(permit, &config)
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
