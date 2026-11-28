//! Diagnosing one recall: the same pipeline with the trace returned.

use crate::core::access::{Permit, Read};
use crate::service::fault::Fault;
use crate::service::service::{MemoryService, require_text};
use crate::store::port::StorageLike;
use serde_json::Value;

use super::recall::{RecallIn, recall};

pub async fn diagnose_recall<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    req: &RecallIn,
) -> Result<Value, Fault> {
    require_text("prompt", req.prompt.as_ref().unwrap_or(&Value::Null))?;
    let mut bound = req.clone();
    bound.overrides.bind = true;
    let out = Box::pin(recall(svc, p, &bound)).await?;
    let bind = out
        .result
        .bind
        .as_ref()
        .and_then(|b| serde_json::to_string(b).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    Ok(Value::Object(
        vec![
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
    ))
}
