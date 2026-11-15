use bfm_core::access::AccessContext;
use bfm_core::json::num;
use bfm_service::admin::connection_test::{ConnectionTarget, ConnectionTestDeps, test_connections};
use bfm_service::admin::eff::Eff;
use bfm_service::import_sources::IMPORT_SOURCE_KINDS;
use bfm_service::settings::describe_settings;
use bfm_store::port::StorageLike;
use serde_json::Value;

use super::ServiceBackend;
use super::admin_views::{diagnostics, settings_json};
use crate::seam::{Call, Fail, Out};
use bfm_core::log;

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

/// What this server serves, generated from the route table and the MCP tool list
/// so it cannot drift from them.
pub fn capabilities(edition: &str, routes: &[&str], tools: &[Value]) -> Value {
    let names = tools
        .iter()
        .filter_map(|t| t.get("name").cloned())
        .collect();
    Value::Object(
        vec![
            ("edition".to_owned(), s(edition)),
            ("version".to_owned(), s(env!("CARGO_PKG_VERSION"))),
            ("apiVersion".to_owned(), num(1.0)),
            (
                "routes".to_owned(),
                Value::Array(routes.iter().map(|r| s(r)).collect()),
            ),
            ("mcpTools".to_owned(), Value::Array(names)),
            (
                "importSources".to_owned(),
                Value::Array(IMPORT_SOURCE_KINDS.iter().map(|k| s(k)).collect()),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

fn admin_of(access: &AccessContext<'_>, op: &str) -> Result<(), Fail> {
    if access.capabilities.admin {
        Ok(())
    } else {
        Err(Fail::new(403, format!("{op} is not authorized")))
    }
}

fn target_of(raw: Option<&Value>) -> Result<ConnectionTarget, Fail> {
    match raw {
        None | Some(Value::Null) => Ok(ConnectionTarget::All),
        Some(Value::String(t)) => match t.as_str() {
            "" | "all" => Ok(ConnectionTarget::All),
            "provider" => Ok(ConnectionTarget::Provider),
            "embeddings" => Ok(ConnectionTarget::Embeddings),
            _ => Err(Fail::range(
                "target takes one of: provider, embeddings, all",
            )),
        },
        Some(_) => Err(Fail::range(
            "target takes one of: provider, embeddings, all",
        )),
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    call: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let access = call.access;
    let json = |r: Result<Value, Fail>| Some(r.map(Out::Json));
    match call.key {
        "GET /v1/capabilities" => json(Ok(capabilities(
            "oss",
            &crate::routes::ROUTES,
            crate::mcp::tools(),
        ))),
        "GET /v1/diagnostics" => {
            let eff = b.svc.settings().read().await;
            json(diagnostics(&eff.0, access))
        }
        "GET /v1/settings" => {
            if let Err(f) = admin_of(access, "settings") {
                return Some(Err(f));
            }
            let view = match describe_settings(&b.cfg, &b.env).await {
                Ok(v) => v,
                Err(e) => return Some(Err(Fail::other(e.text().to_owned()))),
            };
            json(Ok(settings_json(&view)))
        }
        "PATCH /v1/settings" => {
            if let Err(f) = admin_of(access, "settings") {
                return Some(Err(f));
            }
            let out = match b
                .svc
                .settings()
                .write(call.body, access.token_id, &(b.clock.now)())
                .await
            {
                Ok(o) => o,
                Err(e) => return Some(Err(Fail::new(400, e.text().to_owned()))),
            };
            let changed = Value::Array(out.changed.iter().map(|c| s(c)).collect());
            log::info(
                "server",
                "settings updated",
                &[
                    ("tokenId", s(access.token_id)),
                    ("changed", changed.clone()),
                ],
            );
            let view = match describe_settings(&b.cfg, &b.env).await {
                Ok(v) => v,
                Err(e) => return Some(Err(Fail::other(e.text().to_owned()))),
            };
            let mut body = settings_json(&view);
            body["changed"] = changed;
            json(Ok(body))
        }
        "POST /v1/settings/connection-tests" => {
            if let Err(f) = admin_of(access, "settings") {
                return Some(Err(f));
            }
            let target = match target_of(call.body.get("target")) {
                Ok(t) => t,
                Err(f) => return Some(Err(f)),
            };
            let eff = b.svc.settings().read().await;
            let e = Eff(&eff.0);
            let now_ms = || (b.clock.wall_ms)();
            let deps = ConnectionTestDeps {
                client: &b.client,
                embeddings: b.embeddings.as_deref(),
                provider: e.string("llm_provider"),
                model_fast: e.string("model_fast"),
                model_deep: e.string("model_deep"),
                now_ms: &now_ms,
            };
            json(Ok(test_connections(&deps, target).await))
        }
        _ => None,
    }
}
