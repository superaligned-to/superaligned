use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_service::admin::eff::Eff;
use memory_service::settings::{SettingsView, StoreEntries};

use crate::log;
use crate::seam::Fail;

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
    let mut clock = vec![("timeZone", s(&view.janitor_clock.time_zone))];
    if let Some(at) = &view.janitor_clock.next_run_at {
        clock.push(("nextRunAt", s(at)));
    }
    if let Some(runs) = &view.janitor_clock.upcoming_runs {
        clock.push((
            "upcomingRuns",
            JsonValue::Array(runs.iter().map(|r| s(r)).collect()),
        ));
    }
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
        ("janitorClock", obj(clock)),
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
        ("dataDir", s(&e.string("dataDir"))),
        (
            "namespaces",
            JsonValue::Number(access.read_namespaces.len() as f64),
        ),
        ("modelFast", text_or_null(&e, "modelFast")),
        ("modelDeep", text_or_null(&e, "modelDeep")),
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
    let dims = match e.get("embeddingDimensions") {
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
                        keep(&e, "llmProvider", "provider"),
                        keep(&e, "llmBaseUrl", "baseUrl"),
                        keep(&e, "modelFast", "modelFast"),
                        keep(&e, "modelDeep", "modelDeep"),
                        Some(("keySet", JsonValue::Bool(present(&e, "llmApiKey")))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()),
                ),
                (
                    "embeddings",
                    obj(vec![
                        keep(&e, "embeddingBaseUrl", "baseUrl"),
                        keep(&e, "embeddingModel", "model"),
                        Some(("dimensions", dims)),
                        Some(("keySet", JsonValue::Bool(present(&e, "embeddingApiKey")))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()),
                ),
            ]),
        ),
    ]))
}
