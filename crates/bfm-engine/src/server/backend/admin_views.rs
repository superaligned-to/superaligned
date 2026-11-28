use crate::core::access::{Admin, CatalogPermit};
use crate::service::admin::eff::Eff;
use crate::service::config::Entries;
use crate::service::config::ingest::model_for;
use crate::service::settings::SettingsView;
use serde_json::Value;

use crate::core::json::{obj, s};
use crate::core::log;

pub(super) fn settings_json(view: &SettingsView) -> Value {
    let sources: Vec<(String, Value)> = view
        .sources
        .iter()
        .map(|(k, v)| (k.clone(), s(v)))
        .collect();
    obj(vec![
        ("values", Value::Object(view.values.clone())),
        ("sources", Value::Object(sources.into_iter().collect())),
        ("readOnly", Value::Object(view.read_only.clone())),
        (
            "secrets",
            Value::Object(
                view.secrets
                    .iter()
                    .map(|(k, v)| (k.clone(), s(v)))
                    .collect(),
            ),
        ),
        (
            "narrative",
            Value::Array(view.narrative.iter().map(|n| s(n)).collect()),
        ),
        ("audit", Value::Array(view.audit.clone())),
    ])
}

fn text_or_null(e: &Eff<'_>, key: &str) -> Value {
    match e.get(key) {
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

fn keep(e: &Eff<'_>, key: &str, name: &'static str) -> Option<(&'static str, Value)> {
    e.get(key).map(|v| (name, v.clone()))
}
fn present(e: &Eff<'_>, key: &str) -> bool {
    e.get(key).is_some_and(|value| *value != Value::Null)
}

pub(super) fn diagnostics(entries: &Entries, _p: CatalogPermit<'_, Admin>) -> Value {
    let e = Eff(entries);
    obj(vec![
        ("dataDir", s(&e.string("data_dir"))),
        ("modelFast", text_or_null(&e, "model_fast")),
        ("modelDeep", text_or_null(&e, "model_deep")),
    ])
}

pub(super) fn alerts(entries: &Entries, _p: CatalogPermit<'_, Admin>) -> Value {
    let e = Eff(entries);
    let dims = match e.get("embedding_dimensions") {
        Some(v) if *v != Value::Null => v.clone(),
        _ => Value::Null,
    };
    obj(vec![
        ("problems", log::recent_problems()),
        (
            "providers",
            obj(vec![
                (
                    "llm",
                    obj(vec![
                        keep(&e, "llm_base_url", "baseUrl"),
                        keep(&e, "model_fast", "modelFast"),
                        keep(&e, "model_deep", "modelDeep"),
                        Some(("keySet", Value::Bool(present(&e, "llm_api_key")))),
                        Some(("routes", routes(entries))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()),
                ),
                (
                    "embeddings",
                    obj(vec![
                        keep(&e, "embedding_base_url", "baseUrl"),
                        keep(&e, "embedding_model", "model"),
                        Some(("dimensions", dims)),
                        Some(("keySet", Value::Bool(present(&e, "embedding_api_key")))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()),
                ),
            ]),
        ),
    ])
}

fn routes(entries: &Entries) -> Value {
    obj(["extraction", "judge"]
        .into_iter()
        .map(|job| {
            let v = obj(vec![
                ("provider", s("openai")),
                ("model", s(&model_for(entries, job))),
            ]);
            (job, v)
        })
        .collect())
}
