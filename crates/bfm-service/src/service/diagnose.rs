//! Diagnosing one recall: the same pipeline with the trace returned.

use bfm_core::access::AccessContext;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::fault::Fault;

use super::recall::RecallIn;
use super::{MemoryService, require_text};

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn diagnose_recall(
        &self,
        access: &AccessContext<'_>,
        req: &RecallIn,
    ) -> Result<Value, Fault> {
        require_text("prompt", req.prompt.as_ref().unwrap_or(&Value::Null))?;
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
}
