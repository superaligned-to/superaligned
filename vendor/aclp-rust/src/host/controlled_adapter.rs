use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;

use super::model_adapter::{
    AdapterError, DispatchDisposition, FrozenModelInput, Measurement, ModelAdapter, ModelTarget,
    ProviderBlock, RenderBlock, SubmissionTicket,
};
use crate::protocol::{Counter, Id, NonEmptyString, Residency, canonical_value};

const RENDERER_REVISION: &str = "controlled-json-1";
const TOKENIZER_ID: &str = "controlled-pairs";
const TOKENIZER_REVISION: &str = "1";

#[derive(Debug)]
pub struct ControlledAdapter {
    disposition: DispatchDisposition,
    exact_accounting: bool,
    residency: Residency,
    renderer_revision: NonEmptyString,
    captured: Mutex<Vec<Arc<FrozenModelInput>>>,
}

impl Default for ControlledAdapter {
    fn default() -> Self {
        Self::new(DispatchDisposition::Submitted {
            submission: "local".to_owned(),
        })
    }
}

impl ControlledAdapter {
    pub fn new(disposition: DispatchDisposition) -> Self {
        Self {
            disposition,
            exact_accounting: true,
            residency: Residency::Removable,
            renderer_revision: NonEmptyString::new(RENDERER_REVISION)
                .expect("renderer revision is not empty"),
            captured: Mutex::new(Vec::new()),
        }
    }

    pub fn inexact() -> Self {
        Self {
            exact_accounting: false,
            residency: Residency::Unknown,
            ..Self::default()
        }
    }

    pub fn captured(&self) -> Vec<Arc<FrozenModelInput>> {
        self.captured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn tokenize(&self, text: &str) -> u64 {
        text.len().div_ceil(2) as u64
    }

    fn tokens(&self, text: &str) -> Result<Counter, AdapterError> {
        Counter::new(self.tokenize(text)).map_err(|err| AdapterError(err.to_string()))
    }
}

impl ModelAdapter for ControlledAdapter {
    fn exact_accounting(&self) -> bool {
        self.exact_accounting
    }

    fn residency(&self) -> Residency {
        self.residency
    }

    fn renderer_revision(&self) -> &NonEmptyString {
        &self.renderer_revision
    }

    fn render(
        &self,
        request_id: &Id,
        target: &ModelTarget,
        baseline: &[String],
        blocks: &[RenderBlock],
    ) -> FrozenModelInput {
        let rendered: Vec<ProviderBlock> = blocks
            .iter()
            .map(|b| ProviderBlock {
                installation_id: b.installation_id.clone(),
                items: b.items.clone(),
                text: if b.items.is_empty() {
                    String::new()
                } else {
                    canonical_value(&json!({ "provider": b.installation_id, "items": b.items }))
                },
            })
            .collect();
        let texts: Vec<&str> = rendered
            .iter()
            .filter(|b| !b.items.is_empty())
            .map(|b| b.text.as_str())
            .collect();
        let context = canonical_value(&json!({ "external_context": texts }));
        let payload = canonical_value(&json!({
            "target": target,
            "baseline": baseline,
            "external_context": context,
        }));

        FrozenModelInput {
            request_id: request_id.clone(),
            target: target.clone(),
            renderer_revision: self.renderer_revision.clone(),
            baseline: baseline.to_vec(),
            blocks: rendered,
            context,
            payload,
        }
    }

    async fn count(&self, input: Arc<FrozenModelInput>) -> Result<Measurement, AdapterError> {
        let tokenizer = &input.target.tokenizer;
        if tokenizer.id != TOKENIZER_ID || tokenizer.revision != TOKENIZER_REVISION {
            return Err(AdapterError("unsupported_tokenizer".to_owned()));
        }

        let provider_block_tokens = input
            .blocks
            .iter()
            .map(|b| Ok((b.installation_id.clone(), self.tokens(&b.text)?)))
            .collect::<Result<_, AdapterError>>()?;

        Ok(Measurement {
            tokenizer: tokenizer.clone(),
            renderer_revision: input.renderer_revision.clone(),
            full_input_tokens: self.tokens(&input.payload)?,
            context_container_tokens: self.tokens(&input.context)?,
            provider_block_tokens,
            snapshot: input,
        })
    }

    fn handoff(&self, input: Arc<FrozenModelInput>) -> SubmissionTicket {
        self.captured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(input);
        let disposition = self.disposition.clone();
        Box::pin(async move { Ok(disposition) })
    }
}
