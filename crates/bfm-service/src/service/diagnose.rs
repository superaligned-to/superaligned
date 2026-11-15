use bfm_core::access::AccessContext;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::fault::Fault;

use super::recall::RecallIn;
use super::{MemoryService, require_text};

pub enum Diagnosis<'a> {
    Explain(Value),
    Delegated {
        mode: &'static str,
        diagnostic: AccessContext<'a>,
    },
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn diagnose_recall<'a>(
        &self,
        access: &AccessContext<'a>,
        mode: Option<&Value>,
        req: &RecallIn,
    ) -> Result<Diagnosis<'a>, Fault> {
        let mode = match mode {
            None => "explain".to_owned(),
            Some(Value::String(s)) => s.clone(),
            Some(m) => m.to_string(),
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
        require_text("prompt", req.prompt.as_ref().unwrap_or(&Value::Null))?;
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
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or(Value::Null);
        Ok(Diagnosis::Explain(Value::Object(
            vec![
                ("mode".to_owned(), Value::String("explain".to_owned())),
                ("bind".to_owned(), bind),
                (
                    "selected".to_owned(),
                    Value::Array(
                        out.result
                            .included_memories
                            .iter()
                            .map(|m| Value::String(m.id.clone()))
                            .collect(),
                    ),
                ),
                ("truncated".to_owned(), Value::Bool(out.result.truncated)),
            ]
            .into_iter()
            .collect(),
        )))
    }
}
