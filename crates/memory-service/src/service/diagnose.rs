use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_store::port::StorageLike;

use crate::fault::Fault;

use super::recall::RecallIn;
use super::{MemoryService, require_text};

pub enum Diagnosis<'a> {
    Explain(JsonValue),
    Delegated {
        mode: &'static str,
        diagnostic: AccessContext<'a>,
    },
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn diagnose_recall<'a>(
        &self,
        access: &AccessContext<'a>,
        mode: Option<&JsonValue>,
        req: &RecallIn,
    ) -> Result<Diagnosis<'a>, Fault> {
        let mode = match mode {
            None => "explain".to_owned(),
            Some(m) => m.to_display_string(),
        };
        let mode: &'static str = match mode.as_str() {
            "explain" => "explain",
            "sweep" => "sweep",
            "probe" => "probe",
            other => return Err(Fault::bad_request(format!("unknown mode: {other}"))),
        };
        if mode != "explain" && !access.capabilities.admin {
            return Err(Fault::service(
                crate::fault::ServiceCode::Forbidden,
                format!("diagnose_recall.{mode} is not authorized"),
            ));
        }
        let diagnostic = *access;
        if mode == "probe" {
            return Ok(Diagnosis::Delegated { mode, diagnostic });
        }
        require_text("prompt", req.prompt.as_ref().unwrap_or(&JsonValue::Null))?;
        if mode == "sweep" {
            return Ok(Diagnosis::Delegated { mode, diagnostic });
        }
        let mut bound = req.clone();
        bound.overrides.bind = true;
        let out = Box::pin(self.recall(access, &bound)).await?;
        let bind = out
            .result
            .bind
            .as_ref()
            .and_then(|b| serde_json::to_string(b).ok())
            .and_then(|t| JsonValue::from_json_str(&t).ok())
            .unwrap_or(JsonValue::Null);
        Ok(Diagnosis::Explain(JsonValue::Object(vec![
            ("mode".to_owned(), JsonValue::String("explain".to_owned())),
            ("bind".to_owned(), bind),
            (
                "selected".to_owned(),
                JsonValue::Array(
                    out.result
                        .included_memories
                        .iter()
                        .map(|m| JsonValue::String(m.id.clone()))
                        .collect(),
                ),
            ),
            (
                "truncated".to_owned(),
                JsonValue::Bool(out.result.truncated),
            ),
        ])))
    }
}
