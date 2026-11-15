use std::time::Duration;

use bfm_core::compat::{Env, env_value};
use bfm_service::config::secret_env_value;
use bfm_service::llm::cli::{ContainedRunner, Readiness, contained_env, discover};
use bfm_service::llm::codex::{LoginStatus, ProbeLoginOptions, ProcessSpawner, probe_login};
use bfm_service::llm::{claude, opencode};
use serde_json::Value;

use super::init_plan::{CliBackend, schema_defaults};
use crate::http::{client, failure_text};

const OLLAMA_DEFAULT: &str = "http://127.0.0.1:11434";
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(2);
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(5);
const SHOW_CAP: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    Installed,
    Authenticated,
    Reachable,
    Unreachable,
    Unknown,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Installed => "installed",
            Self::Authenticated => "signed in",
            Self::Reachable => "reachable",
            Self::Unreachable => "unreachable",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Embedding,
    Text,
    Unknown,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Embedding => "embedding",
            Self::Text => "text",
            Self::Unknown => "unclassified",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub label: String,
    pub state: State,
    pub reason: String,
    pub models: Option<Vec<Model>>,
}

fn found(id: &str, label: &str, state: State, reason: impl Into<String>) -> Found {
    Found {
        id: id.to_owned(),
        label: label.to_owned(),
        state,
        reason: reason.into(),
        models: None,
    }
}

fn sign_in(id: &str) -> &'static str {
    match id {
        "codex" => "codex login",
        "claude" => "claude auth login",
        _ => "opencode auth login",
    }
}

fn hints(id: &str) -> Option<Vec<Model>> {
    let b = CliBackend::ALL.into_iter().find(|b| b.provider() == id)?;
    let (fast, deep) = b.models()?;
    Some(
        [fast, deep]
            .into_iter()
            .map(|name| Model {
                name,
                kind: Kind::Text,
            })
            .collect(),
    )
}

pub fn harness_found(
    id: &str,
    discovered: Result<String, String>,
    probed: Option<Result<Readiness, String>>,
) -> Found {
    let label = id;
    if let Err(e) = discovered {
        return found(id, label, State::Missing, e);
    }
    let mut f = match probed {
        Some(Ok(r)) if r.ready() => found(id, label, State::Authenticated, r.login.detail),
        Some(Ok(r)) => {
            let cmd = sign_in(id);
            let reason = if r.login.detail.contains(cmd) {
                r.login.detail
            } else {
                format!("{}; run `{cmd}`", r.login.detail)
            };
            found(id, label, State::Installed, reason)
        }
        _ => found(id, label, State::Installed, "unsupported"),
    };
    f.models = hints(id);
    f
}

pub fn ollama_base(env: &Env) -> String {
    let Some(raw) = env_value(env, "OLLAMA_HOST") else {
        return OLLAMA_DEFAULT.to_owned();
    };
    let raw = raw.trim();
    let bare = !raw.contains("://");
    let with = if bare {
        format!("http://{raw}")
    } else {
        raw.to_owned()
    };
    let Ok(mut u) = url::Url::parse(&with) else {
        return OLLAMA_DEFAULT.to_owned();
    };
    if u.host_str() == Some("0.0.0.0") && u.set_host(Some("127.0.0.1")).is_err() {
        return OLLAMA_DEFAULT.to_owned();
    }
    if bare && u.port().is_none() && u.set_port(Some(11434)).is_err() {
        return OLLAMA_DEFAULT.to_owned();
    }
    if u.set_username("").is_err() || u.set_password(None).is_err() {
        return OLLAMA_DEFAULT.to_owned();
    }
    u.set_path("");
    u.set_query(None);
    u.set_fragment(None);
    u.to_string().trim_end_matches('/').to_owned()
}

fn names(body: &Value, key: &str) -> Option<Vec<String>> {
    Some(
        body.get(key)?
            .as_array()?
            .iter()
            .filter_map(|m| m.get("name").or_else(|| m.get("id"))?.as_str())
            .map(str::to_owned)
            .collect(),
    )
}

fn ollama_kind(caps: &[String]) -> Kind {
    if caps.iter().any(|c| c == "embedding") {
        return Kind::Embedding;
    }
    if caps.iter().any(|c| c == "completion") {
        return Kind::Text;
    }
    Kind::Unknown
}

pub async fn discover_ollama(base: &str) -> Found {
    let label = "Ollama";
    let shown = origin(base).unwrap_or_else(|| "the configured host".to_owned());
    let Ok(c) = client() else {
        return found("ollama", label, State::Unknown, "no HTTP client");
    };
    let res = match c
        .get(format!("{base}/api/tags"))
        .timeout(OLLAMA_TIMEOUT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) if e.is_connect() || e.is_timeout() => {
            return found(
                "ollama",
                label,
                State::Unreachable,
                format!("nothing answered at {shown}; start Ollama or set OLLAMA_HOST"),
            );
        }
        Err(e) => return found("ollama", label, State::Unknown, failure_text(&e)),
    };
    if !res.status().is_success() {
        return found(
            "ollama",
            label,
            State::Unknown,
            format!("{shown}/api/tags answered {}", res.status().as_u16()),
        );
    }
    let body: Value = res.json().await.unwrap_or(Value::Null);
    let Some(list) = names(&body, "models") else {
        return found(
            "ollama",
            label,
            State::Unknown,
            "no model list in the answer",
        );
    };
    let mut models = Vec::new();
    for (i, name) in list.into_iter().enumerate() {
        let kind = if i < SHOW_CAP {
            let shown = c
                .post(format!("{base}/api/show"))
                .timeout(OLLAMA_TIMEOUT)
                .json(&serde_json::json!({ "model": name }))
                .send()
                .await;
            match shown {
                Ok(r) if r.status().is_success() => {
                    let b: Value = r.json().await.unwrap_or(Value::Null);
                    let caps = b
                        .get("capabilities")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    ollama_kind(&caps)
                }
                _ => Kind::Unknown,
            }
        } else {
            Kind::Unknown
        };
        models.push(Model { name, kind });
    }
    let mut f = found(
        "ollama",
        label,
        State::Reachable,
        format!("{} model(s) at {shown}", models.len()),
    );
    f.models = Some(models);
    f
}

async fn discover_endpoint(id: &str, label: &str, base: &str, key: Option<String>) -> Found {
    let Ok(c) = client() else {
        return found(id, label, State::Unknown, "no HTTP client");
    };
    let shown = origin(base).unwrap_or_else(|| "the configured host".to_owned());
    let keyed = key.is_some();
    let mut req = c
        .get(format!("{}/models", base.trim_end_matches('/')))
        .timeout(ENDPOINT_TIMEOUT);
    if let Some(k) = key {
        req = req.bearer_auth(k);
    }
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) if e.is_connect() || e.is_timeout() => {
            return found(
                id,
                label,
                State::Unreachable,
                format!("nothing answered at {shown}"),
            );
        }
        Err(_) => return found(id, label, State::Unknown, "enter the model name"),
    };
    let code = res.status().as_u16();
    if matches!(code, 401 | 403) {
        let why = if keyed {
            "rejected the API key"
        } else {
            "needs an API key to list models; enter the model name"
        };
        return found(id, label, State::Unknown, why);
    }
    if !res.status().is_success() {
        return found(id, label, State::Unknown, "enter the model name");
    }
    let body: Value = res.json().await.unwrap_or(Value::Null);
    let Some(list) = names(&body, "data") else {
        return found(id, label, State::Unknown, "enter the model name");
    };
    let mut f = found(
        id,
        label,
        State::Reachable,
        format!("{} model(s) at {shown}", list.len()),
    );
    f.models = Some(
        list.into_iter()
            .map(|name| Model {
                name,
                kind: Kind::Unknown,
            })
            .collect(),
    );
    f
}

fn origin(u: &str) -> Option<String> {
    Some(url::Url::parse(u).ok()?.origin().ascii_serialization())
}

const KEYED: [(&str, &str); 2] = [
    ("BFM_LLM_BASE_URL", "llm_api_key"),
    ("BFM_EMBEDDING_BASE_URL", "embedding_api_key"),
];

pub fn keyed_origins(env: &Env) -> Vec<String> {
    let skip = origin(&ollama_base(env));
    let mut out: Vec<String> = KEYED
        .into_iter()
        .filter(|(_, k)| secret_env_value(env, k).is_some())
        .filter_map(|(u, _)| origin(&env_value(env, u)?))
        .filter(|o| Some(o) != skip.as_ref())
        .collect();
    out.dedup();
    out
}

pub async fn discover_net(env: &Env, send_keys: bool) -> Vec<Found> {
    let base = ollama_base(env);
    let skip = origin(&base);
    let ep = |name: &str| env_value(env, name).filter(|u| origin(u) != skip);
    let key = |name: &str| secret_env_value(env, name).filter(|_| send_keys);
    let llm = async {
        match ep("BFM_LLM_BASE_URL") {
            Some(u) => Some(
                discover_endpoint("llm-endpoint", "LLM endpoint", &u, key("llm_api_key")).await,
            ),
            None => None,
        }
    };
    let emb = async {
        match ep("BFM_EMBEDDING_BASE_URL") {
            Some(u) => Some(
                discover_endpoint(
                    "embedding-endpoint",
                    "Embedding endpoint",
                    &u,
                    key("embedding_api_key"),
                )
                .await,
            ),
            None => None,
        }
    };
    let (o, l, e) = tokio::join!(discover_ollama(&base), llm, emb);
    let mut out = vec![o];
    out.extend(l);
    out.extend(e);
    out
}

pub async fn harnesses() -> (Vec<Found>, Option<LoginStatus>) {
    let sd = schema_defaults();
    let env = contained_env(std::env::vars());
    let codex = async {
        let exe = discover(&sd.codex_executable, "codex_executable")
            .await
            .map_err(|e| e.to_string());
        let login = match &exe {
            Ok(x) => Some(
                probe_login(&ProbeLoginOptions {
                    executable: x.clone(),
                    codex_home: sd.codex_home.clone(),
                    spawner: std::sync::Arc::new(ProcessSpawner),
                })
                .await,
            ),
            Err(_) => None,
        };
        let probed = login.clone().zip(exe.clone().ok()).map(|(l, x)| {
            Ok(Readiness {
                executable: x,
                version: String::new(),
                login: l,
            })
        });
        (harness_found("codex", exe, probed), login)
    };
    let cl = async {
        let exe = discover(&sd.claude_executable, "claude_executable")
            .await
            .map_err(|e| e.to_string());
        let probed = match &exe {
            Ok(_) => Some(
                claude::readiness(
                    &ContainedRunner,
                    &sd.claude_executable,
                    sd.claude_home.as_deref(),
                    &env,
                )
                .await
                .map_err(|e| e.to_string()),
            ),
            Err(_) => None,
        };
        harness_found("claude", exe, probed)
    };
    let oc = async {
        let exe = discover(&sd.opencode_executable, "opencode_executable")
            .await
            .map_err(|e| e.to_string());
        let probed = match &exe {
            Ok(_) => Some(
                opencode::readiness(
                    &ContainedRunner,
                    &sd.opencode_executable,
                    &sd.opencode_home,
                    &env,
                )
                .await
                .map_err(|e| e.to_string()),
            ),
            Err(_) => None,
        };
        harness_found("opencode", exe, probed)
    };
    let ((c, login), cl, oc) = tokio::join!(codex, cl, oc);
    (vec![c, cl, oc], login)
}

pub fn probe_note(harnesses: bool) -> Option<&'static str> {
    harnesses.then_some("checking which agent CLIs are signed in on this machine")
}

pub fn render(items: &[Found]) -> Vec<String> {
    let mut out = Vec::new();
    for f in items {
        out.push(format!("  {}: {}  {}", f.label, f.state.word(), f.reason));
        match &f.models {
            None if f.state != State::Missing => out.push("    models: enter by hand".to_owned()),
            None => {}
            Some(ms) => {
                for k in [Kind::Embedding, Kind::Text, Kind::Unknown] {
                    let ns: Vec<&str> = ms
                        .iter()
                        .filter(|m| m.kind == k)
                        .map(|m| m.name.as_str())
                        .collect();
                    if !ns.is_empty() {
                        out.push(format!("    {}: {}", k.word(), ns.join(", ")));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_http::serve;
    use bfm_core::compat::env_of;

    fn ready(authenticated: bool) -> Readiness {
        Readiness {
            executable: "/x/claude".to_owned(),
            version: "1".to_owned(),
            login: LoginStatus {
                authenticated,
                subscription: false,
                detail: "not logged in".to_owned(),
            },
        }
    }

    #[test]
    fn harness_states() {
        let f = harness_found("claude", Ok("/x".into()), Some(Ok(ready(false))));
        assert_eq!(f.state, State::Installed);
        assert!(f.reason.contains("claude auth login"));
        let mut signed_out = ready(false);
        signed_out.login.detail = "not signed in; run `codex login`".to_owned();
        let f = harness_found("codex", Ok("/x".into()), Some(Ok(signed_out)));
        assert_eq!(f.reason.matches("codex login").count(), 1);
        assert_eq!(probe_note(false), None);
        assert!(probe_note(true).is_some());
        let f = harness_found("claude", Ok("/x".into()), Some(Ok(ready(true))));
        assert_eq!(f.state, State::Authenticated);
        assert_eq!(f.models.map(|m| m[0].kind), Some(Kind::Text));
        let f = harness_found("codex", Err("not found".into()), None);
        assert_eq!(f.state, State::Missing);
        let f = harness_found("opencode", Ok("/x".into()), Some(Err("flags".into())));
        assert_eq!(
            (f.state, f.reason.as_str()),
            (State::Installed, "unsupported")
        );
        assert!(f.models.is_none());
    }

    #[test]
    fn ollama_base_parsing() {
        assert_eq!(ollama_base(&env_of([])), "http://127.0.0.1:11434");
        assert_eq!(
            ollama_base(&env_of([("OLLAMA_HOST", "0.0.0.0")])),
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            ollama_base(&env_of([("OLLAMA_HOST", "box:9000")])),
            "http://box:9000"
        );
        assert_eq!(
            ollama_base(&env_of([("OLLAMA_HOST", "https://h.test:1/")])),
            "https://h.test:1"
        );
    }

    #[tokio::test]
    async fn ollama_unreachable() {
        let f = discover_ollama("http://127.0.0.1:1").await;
        assert_eq!(f.state, State::Unreachable);
        assert!(f.reason.contains("OLLAMA_HOST"));
    }

    #[tokio::test]
    async fn ollama_models_are_classified_by_capability() {
        let stub = serve(|req| {
            if req.starts_with("GET /api/tags") {
                let b = r#"{"models":[{"name":"emb"},{"name":"embed-chat"},{"name":"bare"}]}"#;
                return (200, b.to_owned());
            }
            let caps = if req.contains("\"emb\"") {
                r#"["embedding"]"#
            } else if req.contains("embed-chat") {
                r#"["completion"]"#
            } else {
                "[]"
            };
            (200, format!("{{\"capabilities\":{caps}}}"))
        })
        .await;
        let f = discover_ollama(&stub.url).await;
        assert_eq!(f.state, State::Reachable);
        let kinds: Vec<Kind> = f
            .models
            .unwrap_or_default()
            .iter()
            .map(|m| m.kind)
            .collect();
        assert_eq!(kinds, [Kind::Embedding, Kind::Text, Kind::Unknown]);
    }

    #[tokio::test]
    async fn ollama_without_model_list_is_unknown() {
        let stub = serve(|_| (200, "{}".to_owned())).await;
        assert_eq!(discover_ollama(&stub.url).await.state, State::Unknown);
    }

    #[tokio::test]
    async fn endpoint_answers() {
        let key = "sk-secret-value";
        let ok = serve(|_| (200, r#"{"data":[{"id":"m1"}]}"#.to_owned())).await;
        let f = discover_endpoint("e", "E", &ok.url, Some(key.to_owned())).await;
        assert_eq!(f.state, State::Reachable);
        assert_eq!(f.models.map(|m| m[0].kind), Some(Kind::Unknown));
        assert!(ok.requests()[0].contains(&format!("Bearer {key}")));

        let denied = serve(|_| (401, "{}".to_owned())).await;
        let f = discover_endpoint("e", "E", &denied.url, Some(key.to_owned())).await;
        assert_eq!(
            (f.state, f.reason.as_str()),
            (State::Unknown, "rejected the API key")
        );
        assert!(f.models.is_none());
        assert!(!render(&[f]).join("\n").contains(key));

        let f = discover_endpoint("e", "E", &denied.url, None).await;
        assert!(f.reason.starts_with("needs an API key"));
        assert!(!f.reason.contains("rejected"));

        let nf = serve(|_| (404, "{}".to_owned())).await;
        let f = discover_endpoint("e", "E", &nf.url, None).await;
        assert_eq!(
            (f.state, f.reason.as_str()),
            (State::Unknown, "enter the model name")
        );
    }

    #[test]
    fn ollama_base_drops_credentials() {
        let b = ollama_base(&env_of([("OLLAMA_HOST", "http://u:p@h.test:5/x?t=tok#f")]));
        assert_eq!(b, "http://h.test:5");
    }

    #[tokio::test]
    async fn reasons_hide_endpoint_credentials() {
        let f = discover_endpoint("e", "E", "http://u:pw@127.0.0.1:1/v1?t=tok", None).await;
        assert!(!f.reason.contains("pw") && !f.reason.contains("tok"));
        assert!(f.reason.contains("http://127.0.0.1:1"));
    }

    #[tokio::test]
    async fn net_withholds_keys_without_consent() {
        let stub = serve(|_| (200, r#"{"data":[]}"#.to_owned())).await;
        let env = env_of([
            ("BFM_LLM_BASE_URL", stub.url.as_str()),
            ("BFM_LLM_API_KEY", "sk-secret-value"),
            ("OLLAMA_HOST", "127.0.0.1:1"),
        ]);
        assert_eq!(keyed_origins(&env), vec![stub.url.clone()]);
        discover_net(&env, false).await;
        assert!(!stub.requests().join("").contains("sk-secret-value"));
        discover_net(&env, true).await;
        assert!(stub.requests().join("").contains("Bearer sk-secret-value"));
    }

    #[tokio::test]
    async fn net_skips_unset_endpoints_and_ollama_origin() {
        let stub = serve(|_| (200, r#"{"models":[]}"#.to_owned())).await;
        let env = env_of([
            ("OLLAMA_HOST", stub.url.as_str()),
            ("BFM_LLM_BASE_URL", &format!("{}/v1", stub.url)),
        ]);
        let out = discover_net(&env, true).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "ollama");
    }

    #[test]
    fn render_groups_models() {
        let mut f = found("ollama", "Ollama", State::Reachable, "ok");
        f.models = Some(vec![
            Model {
                name: "a".into(),
                kind: Kind::Embedding,
            },
            Model {
                name: "b".into(),
                kind: Kind::Text,
            },
        ]);
        let g = found("opencode", "opencode", State::Installed, "unsupported");
        let lines = render(&[f, g]);
        assert!(lines.contains(&"    embedding: a".to_owned()));
        assert!(lines.contains(&"    text: b".to_owned()));
        assert!(lines.contains(&"    models: enter by hand".to_owned()));
    }
}
