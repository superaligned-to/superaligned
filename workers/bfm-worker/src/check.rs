use crate::Worker;
use crate::agent::{CHECK, called};
use crate::config::{InferenceProvider, WorkerConfig};
use crate::mcp::TOOLS;

#[must_use]
pub fn describe(provider: &InferenceProvider) -> String {
    match provider {
        InferenceProvider::Passthrough => {
            "passthrough (no model; turns are stored as written)".to_owned()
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

pub async fn probe(cfg: &WorkerConfig) -> Result<String, String> {
    let res = verify(cfg).await;
    match &cfg.provider {
        InferenceProvider::OpenAi {
            api_key: Some(key), ..
        } if !key.is_empty() => res.map_err(|e| e.replace(key.as_str(), "***")),
        _ => res,
    }
}

async fn verify(cfg: &WorkerConfig) -> Result<String, String> {
    let w = Worker::new(cfg)?;
    let graph = cfg.default_graph.as_str();
    let n = w.agent.mcp.tools_for(graph).await?.len();
    if n < TOOLS.len() {
        return Err(format!(
            "{} lists {n} of the {} graph tools the agent needs",
            w.agent.mcp.url,
            TOOLS.len()
        ));
    }
    if w.agent.provider == InferenceProvider::Passthrough {
        return Ok(format!("graph tools reachable at {}", w.agent.mcp.url));
    }
    let out = w
        .agent
        .run(graph, "This is a connectivity check.", CHECK)
        .await?;
    if !called(&w.agent.provider, &out, "graph_ontology_get") {
        return Err("the agent finished without calling graph_ontology_get".to_owned());
    }
    Ok(format!(
        "the agent called graph_ontology_get at {}",
        w.agent.mcp.url
    ))
}
