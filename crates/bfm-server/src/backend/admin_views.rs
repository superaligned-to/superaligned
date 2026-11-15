use bfm_core::access::AccessContext;
use bfm_core::js_json::JsonValue;
use bfm_service::admin::eff::Eff;
use bfm_service::llm::Job;
use bfm_service::llm::select::route;
use bfm_service::settings::{SettingsView, StoreEntries};

use crate::seam::Fail;
use bfm_core::log;

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}
pub(super) fn settings_json(view: &SettingsView) -> JsonValue {
    let sources: Vec<(String, JsonValue)> = view
        .sources
        .iter()
        .map(|(k, v)| (k.clone(), s(v)))
        .collect();
    obj(vec![
        ("values", JsonValue::Object(view.values.clone())),
        ("sources", JsonValue::Object(sources)),
        ("readOnly", JsonValue::Object(view.read_only.clone())),
        (
            "secrets",
            JsonValue::Object(
                view.secrets
                    .iter()
                    .map(|(k, v)| (k.clone(), s(v)))
                    .collect(),
            ),
        ),
        (
            "narrative",
            JsonValue::Array(view.narrative.iter().map(|n| s(n)).collect()),
        ),
        ("audit", JsonValue::Array(view.audit.clone())),
    ])
}

fn text_or_null(e: &Eff<'_>, key: &str) -> JsonValue {
    match e.get(key) {
        Some(v) => v.clone(),
        None => JsonValue::Null,
    }
}

fn keep(e: &Eff<'_>, key: &str, name: &'static str) -> Option<(&'static str, JsonValue)> {
    e.get(key).map(|v| (name, v.clone()))
}
fn present(e: &Eff<'_>, key: &str) -> bool {
    e.get(key).is_some_and(|value| *value != JsonValue::Null)
}

pub(super) fn diagnostics(
    entries: &StoreEntries,
    access: &AccessContext<'_>,
) -> Result<JsonValue, Fail> {
    if !access.capabilities.admin {
        return Err(Fail::new(403, "diagnostics is not authorized"));
    }
    let e = Eff(entries);
    Ok(obj(vec![
        ("dataDir", s(&e.string("data_dir"))),
        (
            "namespaces",
            JsonValue::Number(access.read_namespaces.len() as f64),
        ),
        ("modelFast", text_or_null(&e, "model_fast")),
        ("modelDeep", text_or_null(&e, "model_deep")),
    ]))
}

pub(super) fn alerts(
    entries: &StoreEntries,
    access: &AccessContext<'_>,
) -> Result<JsonValue, Fail> {
    if !access.capabilities.admin {
        return Err(Fail::new(403, "alerts is not authorized"));
    }
    let e = Eff(entries);
    let dims = match e.get("embedding_dimensions") {
        Some(v) if *v != JsonValue::Null => v.clone(),
        _ => JsonValue::Null,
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
                        Some(("keySet", JsonValue::Bool(present(&e, "llm_api_key")))),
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
                        Some(("keySet", JsonValue::Bool(present(&e, "embedding_api_key")))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()),
                ),
            ]),
        ),
    ]))
}

fn routes(entries: &StoreEntries) -> JsonValue {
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
