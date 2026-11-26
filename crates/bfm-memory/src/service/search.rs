//! Search: the memories a recall packs for a text, narrowed by subject and thread.

use bfm_core::access::AccessContext;
use bfm_service::fault::Fault;
use bfm_service::service::{MemoryService, require_text};
use bfm_store::port::StorageLike;
use serde_json::Value;

use super::recall::{RecallIn, recall};
use super::settings::RecallOverrides;

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub text: Value,
    pub limit: Option<f64>,
    pub subject: Option<Value>,
    pub thread_id: Option<Value>,
}

fn text_of(val: &Value) -> String {
    val.as_str().unwrap_or_default().to_owned()
}

pub async fn search<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    context: &AccessContext<'_>,
    req: &SearchRequest,
) -> Result<Vec<(String, String)>, Fault> {
    require_text("text", &req.text)?;
    if let Some(subject) = &req.subject {
        require_text("subject", subject)?;
    }
    if let Some(thread) = &req.thread_id {
        require_text("threadId", thread)?;
    }
    let mut recall_in = RecallIn::new(&text_of(&req.text));

    recall_in.overrides = RecallOverrides {
        limit: req.limit,
        ..RecallOverrides::default()
    };
    let result = Box::pin(recall(svc, context, &recall_in)).await?;
    let mut out = Vec::new();
    for included in &result.result.included_memories {
        let Some(file) = svc.storage().get_memory_by_id(&included.id, None).await? else {
            continue;
        };
        let fm = &file.frontmatter;
        if let Some(subject) = &req.subject
            && fm.get("subject") != Some(subject)
        {
            continue;
        }
        if let Some(thread) = &req.thread_id
            && fm.get("threadId") != Some(thread)
        {
            continue;
        }
        out.push((fm.id().unwrap_or_default().to_owned(), file.content.clone()));
    }
    Ok(out)
}
