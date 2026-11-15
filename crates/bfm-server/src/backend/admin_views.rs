use bfm_core::access::AccessContext;
use bfm_core::json::num;
use bfm_service::admin::eff::Eff;
use bfm_service::llm::Job;
use bfm_service::llm::select::route;
use bfm_service::settings::{SettingsView, StoreEntries};
use serde_json::Value;

use crate::seam::Fail;
use bfm_core::log;

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}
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

pub(super) fn diagnostics(
    entries: &StoreEntries,
    access: &AccessContext<'_>,
) -> Result<Value, Fail> {
    if !access.capabilities.admin {
        return Err(Fail::new(403, "diagnostics is not authorized"));
    }
    let e = Eff(entries);
    Ok(obj(vec![
        ("dataDir", s(&e.string("data_dir"))),
        ("namespaces", num(access.read_namespaces.len() as f64)),
        ("modelFast", text_or_null(&e, "model_fast")),
        ("modelDeep", text_or_null(&e, "model_deep")),
    ]))
}

pub(super) fn alerts(entries: &StoreEntries, access: &AccessContext<'_>) -> Result<Value, Fail> {
    if !access.capabilities.admin {
        return Err(Fail::new(403, "alerts is not authorized"));
    }
    let e = Eff(entries);
    let dims = match e.get("embedding_dimensions") {
        Some(v) if *v != Value::Null => v.clone(),
        _ => Value::Null,
    };
    Ok(obj(vec![
        ("problems", log::recent_problems()),
        (
            "providers",
            obj(vec![
                (
                    "llm",
                    obj(vec![
                        keep(&e, "llm_provider", "provider"),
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
    ]))
}

fn routes(entries: &StoreEntries) -> Value {
    obj([Job::Extraction, Job::Judge]
        .into_iter()
        .map(|j| {
            let v = match route(entries, j) {
                Ok(r) => obj(vec![
                    ("provider", s(r.provider.as_str())),
                    ("model", s(&r.model)),
                ]),
                Err(err) => obj(vec![("error", s(&err.message))]),
            };
            (j.as_str(), v)
        })
        .collect())
}
