#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provisioner {
    Ollama,
    DockerTei,
    None,
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub model: &'static str,
    pub dimensions: u32,
    pub base_url: &'static str,
    pub provisioner: Provisioner,
    pub pull: Option<&'static [&'static str]>,
    pub serve: Option<&'static [&'static str]>,
    pub note: &'static str,
    pub url: Option<&'static str>,
}

const TEI_IMAGE: &str = "ghcr.io/huggingface/text-embeddings-inference:cpu-1.8";

pub const EMBEDDING_CATALOG: [CatalogEntry; 6] = [
    CatalogEntry {
        id: "embeddinggemma-300m",
        label: "EmbeddingGemma 300M",
        model: "google/embeddinggemma-300m",
        dimensions: 768,
        base_url: "http://127.0.0.1:8080/v1",
        provisioner: Provisioner::DockerTei,
        pull: None,
        serve: Some(&[
            "docker",
            "run",
            "-d",
            "--name",
            "memory-embeddings",
            "-p",
            "8080:80",
            "-v",
            "hf-cache:/data",
            TEI_IMAGE,
            "--model-id",
            "google/embeddinggemma-300m",
        ]),
        note: "runs locally behind Text Embeddings Inference, 768 dimensions",
        url: Some("https://huggingface.co/google/embeddinggemma-300m"),
    },
    CatalogEntry {
        id: "qwen3-embedding-0.6b",
        label: "Qwen3 Embedding 0.6B",
        model: "Qwen/Qwen3-Embedding-0.6B",
        dimensions: 1024,
        base_url: "http://127.0.0.1:8080/v1",
        provisioner: Provisioner::DockerTei,
        pull: None,
        serve: Some(&[
            "docker",
            "run",
            "-d",
            "--name",
            "memory-embeddings",
            "-p",
            "8080:80",
            "-v",
            "hf-cache:/data",
            TEI_IMAGE,
            "--model-id",
            "Qwen/Qwen3-Embedding-0.6B",
        ]),
        note: "runs locally behind Text Embeddings Inference, 1024 dimensions",
        url: Some("https://huggingface.co/Qwen/Qwen3-Embedding-0.6B"),
    },
    CatalogEntry {
        id: "nomic-embed-text",
        label: "Nomic Embed Text",
        model: "nomic-embed-text",
        dimensions: 768,
        base_url: "http://127.0.0.1:11434/v1",
        provisioner: Provisioner::Ollama,
        pull: Some(&["ollama", "pull", "nomic-embed-text"]),
        serve: None,
        note: "downloaded and served by Ollama, 768 dimensions",
        url: Some("https://ollama.com/library/nomic-embed-text"),
    },
    CatalogEntry {
        id: "mxbai-embed-large",
        label: "mxbai Embed Large",
        model: "mxbai-embed-large",
        dimensions: 1024,
        base_url: "http://127.0.0.1:11434/v1",
        provisioner: Provisioner::Ollama,
        pull: Some(&["ollama", "pull", "mxbai-embed-large"]),
        serve: None,
        note: "downloaded and served by Ollama, 1024 dimensions",
        url: Some("https://ollama.com/library/mxbai-embed-large"),
    },
    CatalogEntry {
        id: "openai-3-small",
        label: "OpenAI text-embedding-3-small",
        model: "text-embedding-3-small",
        dimensions: 1536,
        base_url: "https://api.openai.com/v1",
        provisioner: Provisioner::None,
        pull: None,
        serve: None,
        note: "hosted, needs an API key, 1536 dimensions",
        url: None,
    },
    CatalogEntry {
        id: "openai-3-large",
        label: "OpenAI text-embedding-3-large",
        model: "text-embedding-3-large",
        dimensions: 3072,
        base_url: "https://api.openai.com/v1",
        provisioner: Provisioner::None,
        pull: None,
        serve: None,
        note: "hosted, needs an API key, 3072 dimensions",
        url: None,
    },
];

pub fn find_entry(id: &str) -> Option<&'static CatalogEntry> {
    EMBEDDING_CATALOG.iter().find(|e| e.id == id)
}

pub fn required_tool(entry: &CatalogEntry) -> Option<&'static str> {
    match entry.provisioner {
        Provisioner::Ollama => Some("ollama"),
        Provisioner::DockerTei => Some("docker"),
        Provisioner::None => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProvisionPlan {
    NothingToDo {
        reason: String,
    },
    Run {
        command: Vec<String>,
        what: String,
    },
    Manual {
        command: Vec<String>,
        missing: String,
    },
}

fn owned(cmd: &[&str]) -> Vec<String> {
    cmd.iter().map(|s| (*s).to_owned()).collect()
}

pub fn plan_provision(entry: &CatalogEntry, has_tool: &dyn Fn(&str) -> bool) -> ProvisionPlan {
    let Some(tool) = required_tool(entry) else {
        return ProvisionPlan::NothingToDo {
            reason: format!("{} is hosted, so there is nothing to fetch", entry.label),
        };
    };
    let Some(command) = entry.pull.or(entry.serve) else {
        return ProvisionPlan::NothingToDo {
            reason: format!("{} needs no fetch step", entry.label),
        };
    };
    if !has_tool(tool) {
        return ProvisionPlan::Manual {
            command: owned(command),
            missing: tool.to_owned(),
        };
    }
    let what = if entry.pull.is_some() {
        format!("download {}", entry.model)
    } else {
        format!("start a server for {}", entry.model)
    };
    ProvisionPlan::Run {
        command: owned(command),
        what,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_found() {
        for e in &EMBEDDING_CATALOG {
            assert_eq!(find_entry(e.id).map(|f| f.id), Some(e.id));
        }
        assert!(find_entry("nope").is_none());
    }

    #[test]
    fn plans_follow_the_installed_tools() {
        let Some(hosted) = find_entry("openai-3-small") else {
            panic!("missing openai-3-small");
        };
        assert!(matches!(
            plan_provision(hosted, &|_| true),
            ProvisionPlan::NothingToDo { .. }
        ));
        let Some(ollama) = find_entry("nomic-embed-text") else {
            panic!("missing nomic-embed-text");
        };
        match plan_provision(ollama, &|t| t == "ollama") {
            ProvisionPlan::Run { command, what } => {
                assert_eq!(command, vec!["ollama", "pull", "nomic-embed-text"]);
                assert_eq!(what, "download nomic-embed-text");
            }
            other => panic!("{other:?}"),
        }
        let Some(tei) = find_entry("embeddinggemma-300m") else {
            panic!("missing embeddinggemma-300m");
        };
        match plan_provision(tei, &|_| false) {
            ProvisionPlan::Manual { missing, .. } => assert_eq!(missing, "docker"),
            other => panic!("{other:?}"),
        }
        match plan_provision(tei, &|_| true) {
            ProvisionPlan::Run { what, .. } => {
                assert_eq!(what, "start a server for google/embeddinggemma-300m");
            }
            other => panic!("{other:?}"),
        }
    }
}
