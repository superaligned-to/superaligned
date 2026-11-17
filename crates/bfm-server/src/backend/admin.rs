use bfm_core::access::AccessContext;
use bfm_service::settings::describe_settings;
use bfm_store::port::StorageLike;
use serde_json::Value;

use super::ServiceBackend;
use super::admin_views::{diagnostics, settings_json};
use crate::seam::{Call, Fail, Out};

fn admin_of(access: &AccessContext<'_>, op: &str) -> Result<(), Fail> {
    if access.capabilities.admin {
        Ok(())
    } else {
        Err(Fail::new(403, format!("{op} is not authorized")))
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    call: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let access = call.access;
    let json = |r: Result<Value, Fail>| Some(r.map(Out::Json));
    match call.key {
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
        _ => None,
    }
}
