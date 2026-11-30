use crate::config::InferenceProvider;
use crate::llm::{ExtractionInput, build_extractor};
use crate::ontology::OntologySpec;

const NOTE: &str = "The team standup moved to 10am on Tuesdays.";

#[must_use]
pub fn describe(provider: &InferenceProvider) -> String {
    match provider {
        InferenceProvider::Passthrough => {
            "passthrough (no model; items are stored as written)".to_owned()
        }
        InferenceProvider::OpenAi {
            base_url, model, ..
        } => format!("openai-compatible at {base_url}, model {model}"),
        InferenceProvider::Harness { kind, model, .. } => match model {
            Some(m) => format!("{} CLI, model {m}", kind.as_str()),
            None => format!("{} CLI", kind.as_str()),
        },
    }
}

pub async fn probe(provider: &InferenceProvider) -> Result<(), String> {
    let res = extract_note(provider).await;
    match provider {
        InferenceProvider::OpenAi {
            api_key: Some(key), ..
        } if !key.is_empty() => res.map_err(|e| e.replace(key.as_str(), "***")),
        _ => res,
    }
}

async fn extract_note(provider: &InferenceProvider) -> Result<(), String> {
    let at = chrono::Utc::now();
    let input = ExtractionInput {
        graph: "check".to_owned(),
        source: "check".to_owned(),
        session_key: "check".to_owned(),
        role: "user".to_owned(),
        content: NOTE.to_owned(),
        at: at.to_rfc3339(),
        document_ref: None,
        ontology: OntologySpec::default(),
        instructions: None,
        related: Vec::new(),
    };
    let plan = build_extractor(provider)?.extract(&input).await?;
    if plan.memories.is_empty() && plan.nodes.is_empty() {
        return Err("the model returned no memory or node for the synthetic note".to_owned());
    }
    Ok(())
}
