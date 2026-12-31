use aclp_hooks::cloud::{learning, learning_off, learning_settings_url};

use crate::Worker;
use crate::agent::{CHECK, called, extract_harness_output_hint, redact_secrets};
use crate::cloud::Cloud;
use crate::config::{HarnessKind, InferenceProvider, WorkerConfig};
use crate::mcp::{REQUIRED_TOOLS, SCHEMA_TOOLS};

#[must_use]
pub fn describe(provider: &InferenceProvider) -> String {
    match provider {
        InferenceProvider::Passthrough => {
            "passthrough (no model; turns are stored as written)".to_owned()
        }
        InferenceProvider::OpenAi {
            base_url, model, ..
        } => format!("openai-compatible at {base_url}, model {model}"),
        InferenceProvider::Anthropic {
            base_url, model, ..
        } => format!("anthropic at {base_url}, model {model}"),
        InferenceProvider::Harness { kind, model, .. } => match model {
            Some(m) => format!("{} CLI, model {m}", kind.as_str()),
            None => format!("{} CLI", kind.as_str()),
        },
        InferenceProvider::Cloud { .. } => {
            "cloud (Superaligned Cloud runs the model with the AI provider of your account)"
                .to_owned()
        }
    }
}

async fn verify_cloud(cfg: &WorkerConfig) -> Result<String, String> {
    let settings = learning_settings_url(&cfg.server_url);
    let Some(state) = learning(&cfg.server_url, &cfg.token).await? else {
        return Err(format!("{} does not offer cloud learning", cfg.server_url));
    };
    if state.state != "ready" {
        return Err(state.message.unwrap_or_else(|| {
            format!("learning in the cloud is {}; see {settings}", state.state)
        }));
    }
    Ok(format!(
        "{} learns with {}",
        cfg.server_url,
        state
            .provider
            .as_deref()
            .unwrap_or("the connected AI provider")
    ))
}

const AMP_WARNING: &str = "; it is not proven that Amp is limited to these tools: tools on Amp's own servers may still run and see the text of a session";

pub async fn probe(cfg: &WorkerConfig) -> Result<String, String> {
    let res = verify(cfg).await;
    res.map_err(|mut err| {
        match &cfg.provider {
            InferenceProvider::OpenAi {
                api_key: Some(key), ..
            }
            | InferenceProvider::Anthropic {
                api_key: Some(key), ..
            } => {
                err = redact_secrets(&err, Some(key.as_str()));
            }
            _ => {}
        }
        redact_secrets(&err, cfg.token.stored().as_deref())
    })
}

async fn verify(cfg: &WorkerConfig) -> Result<String, String> {
    if let Some(cloud) = Cloud::from_config(cfg)? {
        if cloud.is_off() {
            return Err(learning_off());
        }
        return verify_cloud(cfg).await;
    }
    let w = Worker::new(cfg)?;
    let graph = cfg.default_graph.as_str();
    let listed = w.agent.mcp.tools_for(graph).await?;
    let n = REQUIRED_TOOLS
        .iter()
        .filter(|names| {
            listed
                .iter()
                .any(|t| t["name"].as_str().is_some_and(|n| names.contains(&n)))
        })
        .count();
    if n < REQUIRED_TOOLS.len() {
        return Err(format!(
            "{} lists {n} of the {} graph tools the agent needs",
            w.agent.mcp.url,
            REQUIRED_TOOLS.len()
        ));
    }
    if w.agent.provider == InferenceProvider::Passthrough {
        return Ok(format!("graph tools reachable at {}", w.agent.mcp.url));
    }
    let (out, _) = w
        .agent
        .answer(graph, "This is a connectivity check.", CHECK)
        .await?;
    let Some(tool) = SCHEMA_TOOLS
        .iter()
        .find(|name| called(&w.agent.provider, &out, name))
    else {
        if matches!(w.agent.provider, InferenceProvider::Harness { .. })
            && let Some(detail) =
                extract_harness_output_hint(&out, w.agent.mcp.token.stored().as_deref())
        {
            return Err(format!(
                "the agent finished without calling schema_get: {detail}"
            ));
        }
        return Err("the agent finished without calling schema_get".to_owned());
    };
    let is_amp = matches!(
        w.agent.provider,
        InferenceProvider::Harness {
            kind: HarnessKind::Amp,
            ..
        }
    );
    let warning = if is_amp { AMP_WARNING } else { "" };
    Ok(format!(
        "the agent called {tool} at {}{warning}",
        w.agent.mcp.url
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::{DEFAULT_GRAPH, DEFAULT_LISTEN_ADDRESS};
    use crate::mcp::TOOLS;

    async fn mock_mcp_server() -> String {
        let router = Router::new().route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let id = req["id"].clone();
                let tools: Vec<Value> = TOOLS
                    .iter()
                    .map(
                        |n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}),
                    )
                    .collect();
                Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    fn harness_cfg(server_url: &str, bin: String, state_dir: std::path::PathBuf) -> WorkerConfig {
        WorkerConfig {
            server_url: server_url.to_owned(),
            token: aclp_hooks::cloud::Bearer::None,
            provider: InferenceProvider::Harness {
                kind: HarnessKind::OpenCode,
                model: Some("varco/deepseek-v4.1-flash".to_owned()),
                bin: Some(bin),
            },
            default_graph: DEFAULT_GRAPH.to_owned(),
            workspace_graphs: BTreeMap::new(),
            agent_graphs: BTreeMap::new(),
            graph_instructions: BTreeMap::new(),
            aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
            aclp_port: 0,
            aclp_token: None,
            allow_dm_in_groups: false,
            capture_tools: Vec::new(),
            state_dir,
            idle_flush: Duration::from_secs(1),
            max_concurrency: None,
            inject_max_items: crate::config::DEFAULT_INJECT_MAX_ITEMS,
            inject_max_tokens: crate::config::DEFAULT_INJECT_MAX_TOKENS,
            inject_min_score: crate::config::DEFAULT_INJECT_MIN_SCORE,
            inject_playbook_max_tokens: crate::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
            mid_turn_injection: true,
            session_dedup: true,
            session_dedup_turns: 0,
            session_instructions: true,
            session_rules: true,
            strict_workspace: true,
            include_playbooks: true,
            playbook_index: true,
            min_relevance: None,
            holdout_rate: 0.0,
            usefulness_signal: true,
            curator: crate::config::CuratorConfig::default(),
            learning: crate::config::LearningConfig::default(),
        }
    }

    #[tokio::test]
    async fn probe_surfaces_harness_stdout_json_and_plain_text_failures() {
        let url = mock_mcp_server().await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-check-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));

        let write_script = |name: &str, body: &str| -> String {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));
            p.to_string_lossy().into_owned()
        };

        let exit1 = write_script(
            "opencode-exit1.sh",
            "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"error\",\"error\":{\"type\":\"provider.no-route\",\"message\":\"Model unavailable: varco/deepseek-v4.1-flash\"}}'\nexit 1\n",
        );
        let err1 = probe(&harness_cfg(&url, exit1, dir.clone()))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected exit1 probe error"));
        assert!(
            err1.contains("provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"),
            "{err1}"
        );

        let exit0 = write_script(
            "opencode-exit0.sh",
            "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"error\",\"error\":{\"type\":\"provider.no-route\",\"message\":\"Model unavailable: varco/deepseek-v4.1-flash\"}}'\nexit 0\n",
        );
        let err0 = probe(&harness_cfg(&url, exit0, dir.clone()))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected exit0 probe error"));
        assert_eq!(
            err0,
            "opencode failed: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"
        );

        let plain = write_script(
            "opencode-plain.sh",
            "#!/bin/sh\nprintf '%s\\n' 'provider authentication required for cfg-secret-4242 (Authorization: Bearer live-tok-88)'\nexit 0\n",
        );
        let mut plain_cfg = harness_cfg(&url, plain, dir.clone());
        plain_cfg.token = aclp_hooks::cloud::Bearer::Key("cfg-secret-4242".to_owned());
        let err_plain = probe(&plain_cfg)
            .await
            .err()
            .unwrap_or_else(|| panic!("expected plain probe error"));
        assert!(
            err_plain.contains("without calling schema_get: provider authentication required"),
            "{err_plain}"
        );
        assert!(!err_plain.contains("cfg-secret-4242"), "{err_plain}");
        assert!(!err_plain.contains("live-tok-88"), "{err_plain}");
        assert!(
            err_plain.contains("Authorization: Bearer ***"),
            "{err_plain}"
        );

        let called = write_script(
            "called.sh",
            "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"tool_use\",\"tool\":\"superaligned_schema_get\",\"name\":\"mcp__superaligned__schema_get\"}'\n",
        );
        for kind in [HarnessKind::OpenCode, HarnessKind::Amp] {
            let mut cfg = harness_cfg(&url, called.clone(), dir.clone());
            cfg.provider = InferenceProvider::Harness {
                kind,
                model: Some("m".to_owned()),
                bin: Some(called.clone()),
            };
            let says = probe(&cfg).await.unwrap_or_else(|e| panic!("{e}"));
            let is_amp = kind == HarnessKind::Amp;
            assert_eq!(says.contains("not proven that Amp is limited"), is_amp);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
