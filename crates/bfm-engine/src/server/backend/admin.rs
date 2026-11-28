use crate::service::settings::describe_settings;
use crate::store::port::StorageLike;

use super::ServiceBackend;
use super::admin_views::{diagnostics, settings_json};
use crate::server::seam::{Call, Fail, Out};

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    call: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let out: Result<Out, Fail> = match call.key {
        "GET /v1/diagnostics" => call
            .access
            .catalog_permit()
            .map(|p| Out::Json(diagnostics(&b.svc.settings().0, p)))
            .map_err(Fail::from),
        "GET /v1/settings" => {
            async {
                let view = describe_settings(call.access.catalog_permit()?, &b.cfg)
                    .await
                    .map_err(|e| Fail::other(e.to_string()))?;
                Ok(Out::Json(settings_json(&view)))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
