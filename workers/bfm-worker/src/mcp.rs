use std::time::Duration;

use serde_json::{Value, json};

pub const SERVER: &str = "bfm";

pub const TOOLS: [&str; 8] = [
    "graph_ontology_get",
    "graph_search_lexical",
    "graph_query",
    "graph_node_get",
    "graph_nodes_list",
    "graph_edges_list",
    "graph_traverse",
    "graph_apply",
];

#[derive(Clone, Debug)]
pub struct Mcp {
    http: reqwest::Client,
    pub url: String,
    pub token: Option<String>,
}

impl Mcp {
    pub fn new(server_url: &str, token: Option<String>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(crate::tls_config())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("build mcp http client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{}/mcp", server_url.trim_end_matches('/')),
            token,
        })
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Result<Value, String>, String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut req = self.http.post(&self.url).json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let res = req.send().await.map_err(|e| format!("mcp {method}: {e}"))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let doc: Value = serde_json::from_str(&text)
            .map_err(|_| format!("mcp {method}: HTTP {status}: {text}"))?;
        match (doc.get("result"), doc.pointer("/error/message")) {
            (Some(r), _) => Ok(Ok(r.clone())),
            (None, Some(Value::String(m))) => Ok(Err(m.clone())),
            _ => Err(format!("mcp {method}: HTTP {status}: {text}")),
        }
    }

    pub async fn tools_for(&self, graph: &str) -> Result<Vec<Value>, String> {
        let res = self.rpc("tools/list", json!({"graph": graph})).await??;
        Ok(res
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|t| t["name"].as_str().is_some_and(|n| TOOLS.contains(&n)))
            .cloned()
            .collect())
    }

    pub async fn tools(&self) -> Result<Vec<Value>, String> {
        self.tools_for(crate::config::DEFAULT_GRAPH).await
    }

    pub async fn call(&self, name: &str, args: Value) -> Result<String, String> {
        if !TOOLS.contains(&name) {
            return Ok(format!("error: {name} is not available"));
        }
        let params = json!({"name": name, "arguments": args});
        let res = match self.rpc("tools/call", params).await? {
            Ok(r) => r,
            Err(e) => return Ok(format!("error: {e}")),
        };
        let text = res
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(if res["isError"] == true {
            format!("error: {text}")
        } else {
            text.to_owned()
        })
    }
}
