use std::sync::Arc;

use memory_core::js_text::js_trim;

use super::chat::{self, ChatDecisions};
use super::jev::{self, Jev};
use super::openai::{self, OpenAiDecisions};
use super::{DEFAULT_TIMEOUT_MS, DecideError, DecisionCaps, DecisionModel};
use crate::admin::eff::Eff;
use crate::config::Config;
pub use crate::config::DecisionProvider;
use crate::env_compat::{Env, env_value};
use crate::llm::LlmClient;
use crate::llm::openai::http_client;
use crate::settings::StoreEntries;

pub const PROVIDER_ENV: &str = "MEMORY_DECISION_PROVIDER";
pub const BASE_URL_ENV: &str = "MEMORY_DECISION_BASE_URL";
pub const MODEL_ENV: &str = "MEMORY_DECISION_MODEL";
pub const API_KEY_ENV: &str = "MEMORY_DECISION_API_KEY";
pub const TIMEOUT_ENV: &str = "MEMORY_DECISION_TIMEOUT_MS";
pub const TIMEOUT_RANGE: (u64, u64) = (100, 600_000);

impl DecisionProvider {
    #[must_use]
    pub fn needs_key(self) -> bool {
        matches!(self, Self::Jev | Self::OpenAi)
    }

    #[must_use]
    pub fn defaults(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Jev => Some((jev::DEFAULT_BASE, jev::DEFAULT_MODEL)),
            Self::OpenAi => Some((openai::DEFAULT_BASE, openai::DEFAULT_MODEL)),
            Self::None | Self::Chat => None,
        }
    }

    #[must_use]
    pub fn caps(self) -> DecisionCaps {
        match self {
            Self::None => DecisionCaps {
                max_options: 0,
                max_questions: 0,
                distributions: false,
                batch: false,
            },
            Self::Jev => jev::CAPS,
            Self::OpenAi => openai::CAPS,
            Self::Chat => chat::CAPS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionConfig {
    pub provider: DecisionProvider,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub timeout_ms: u64,
}

impl Default for DecisionConfig {
    fn default() -> Self {
        Self {
            provider: DecisionProvider::None,
            base_url: None,
            model: None,
            api_key: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

fn var(env: &Env, name: &str) -> Option<String> {
    env_value(env, name)
        .map(|v| js_trim(&v).to_owned())
        .filter(|v| !v.is_empty())
}

impl DecisionConfig {
    #[must_use]
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            provider: cfg.decision_provider,
            base_url: cfg.decision_base_url.clone(),
            model: cfg.decision_model.clone(),
            api_key: cfg.decision_api_key.clone(),
            timeout_ms: u64::from(cfg.decision_timeout_ms),
        }
    }

    #[must_use]
    pub fn from_entries(entries: &StoreEntries) -> Self {
        let e = Eff(entries);
        let opt = |k: &str| e.str(k).filter(|v| !v.is_empty()).map(str::to_owned);
        let timeout = e.num("decision_timeout_ms");
        Self {
            provider: e
                .str("decision_provider")
                .and_then(DecisionProvider::parse)
                .unwrap_or_default(),
            base_url: opt("decision_base_url"),
            model: opt("decision_model"),
            api_key: opt("decision_api_key"),
            timeout_ms: if timeout >= 1.0 {
                timeout as u64
            } else {
                DEFAULT_TIMEOUT_MS
            },
        }
    }

    pub fn from_env(env: &Env) -> Result<Self, String> {
        let provider = match var(env, PROVIDER_ENV) {
            None => DecisionProvider::None,
            Some(v) => DecisionProvider::parse(&v).ok_or_else(|| {
                format!("{PROVIDER_ENV} must be one of none, jev, openai, chat, got '{v}'")
            })?,
        };
        let (lo, hi) = TIMEOUT_RANGE;
        let timeout_ms = match var(env, TIMEOUT_ENV) {
            None => DEFAULT_TIMEOUT_MS,
            Some(v) => v
                .parse::<u64>()
                .ok()
                .filter(|n| (lo..=hi).contains(n))
                .ok_or_else(|| {
                    format!("{TIMEOUT_ENV} must be an integer in [{lo}, {hi}], got '{v}'")
                })?,
        };
        Ok(Self {
            provider,
            base_url: var(env, BASE_URL_ENV),
            model: var(env, MODEL_ENV),
            api_key: var(env, API_KEY_ENV),
            timeout_ms,
        })
    }

    #[must_use]
    pub fn base(&self) -> Option<String> {
        self.base_url
            .clone()
            .or_else(|| self.provider.defaults().map(|(b, _)| b.to_owned()))
    }

    #[must_use]
    pub fn model_name(&self) -> Option<String> {
        self.model
            .clone()
            .or_else(|| self.provider.defaults().map(|(_, m)| m.to_owned()))
    }
}

pub fn select_decision_model(
    cfg: &DecisionConfig,
    chat: Option<(Arc<LlmClient>, String)>,
    client: Option<reqwest::Client>,
) -> Result<Option<Arc<dyn DecisionModel>>, DecideError> {
    let p = cfg.provider;
    if p == DecisionProvider::None {
        return Ok(None);
    }
    if p == DecisionProvider::Chat {
        let (c, fast) =
            chat.ok_or_else(|| DecideError::InvalidRequest("no chat model to decide with".into()))?;
        let model = cfg.model.clone().unwrap_or(fast);
        return Ok(Some(Arc::new(ChatDecisions::new(c, model, cfg.timeout_ms))));
    }
    let key = cfg.api_key.clone().ok_or_else(|| {
        DecideError::InvalidRequest(format!(
            "decision_api_key (or {API_KEY_ENV}) is required for decision provider {}",
            p.as_str()
        ))
    })?;
    let client = match client {
        Some(c) => c,
        None => http_client().map_err(|e| DecideError::Transport(e.message))?,
    };
    let base = cfg.base().unwrap_or_default();
    let model = cfg.model_name().unwrap_or_default();
    let m: Arc<dyn DecisionModel> = if p == DecisionProvider::Jev {
        Arc::new(Jev::new(&base, key, model, cfg.timeout_ms, client)?)
    } else {
        Arc::new(OpenAiDecisions::new(
            &base,
            key,
            model,
            cfg.timeout_ms,
            client,
        )?)
    };
    Ok(Some(m))
}

#[must_use]
pub fn describe_decision(cfg: &DecisionConfig) -> String {
    match (cfg.provider, cfg.base(), cfg.model_name()) {
        (DecisionProvider::None, _, _) => "none".to_owned(),
        (DecisionProvider::Chat, _, m) => format!(
            "chat model ({})",
            m.unwrap_or_else(|| "fast tier".to_owned())
        ),
        (p, b, m) => format!(
            "{} at {} ({})",
            p.as_str(),
            b.unwrap_or_default(),
            m.unwrap_or_default()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_compat::env_of;

    #[test]
    fn the_environment_configures_the_provider() {
        assert_eq!(
            DecisionConfig::from_env(&Env::new()),
            Ok(DecisionConfig::default())
        );
        let cfg = DecisionConfig::from_env(&env_of([
            (PROVIDER_ENV, "jev"),
            (API_KEY_ENV, " sk-j "),
            (TIMEOUT_ENV, "300"),
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg.provider, DecisionProvider::Jev);
        assert_eq!(cfg.api_key.as_deref(), Some("sk-j"));
        assert_eq!(cfg.timeout_ms, 300);
        assert_eq!(
            describe_decision(&cfg),
            "jev at https://api.typesafe.ai (jev-latest)"
        );
        let oa = DecisionConfig {
            provider: DecisionProvider::OpenAi,
            base_url: Some("http://gw:9/v1".to_owned()),
            ..DecisionConfig::default()
        };
        assert_eq!(
            describe_decision(&oa),
            "openai at http://gw:9/v1 (gpt-6-luna)"
        );
        assert!(
            DecisionConfig::from_env(&env_of([(PROVIDER_ENV, "claude")]))
                .is_err_and(|e| e.contains("got 'claude'"))
        );
        assert!(
            DecisionConfig::from_env(&env_of([(TIMEOUT_ENV, "5")]))
                .is_err_and(|e| e.contains("[100, 600000]"))
        );
    }

    fn parsed(raw: &str, env: &Env) -> Config {
        let v =
            memory_core::js_json::JsonValue::from_json_str(raw).unwrap_or_else(|e| panic!("{e}"));
        crate::config::parse_config(&v, env, "/home/x").unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[test]
    fn the_config_configures_the_provider_and_the_env_key_wins() {
        let off = parsed(r#"{"embedding_api_key":"e"}"#, &Env::new());
        assert_eq!(DecisionConfig::from_config(&off), DecisionConfig::default());
        let raw = r#"{"embedding_api_key":"e","decision_provider":"jev","decision_model":"jev-2","decision_base_url":"https://d.example","decision_api_key":"from-file","decision_timeout_ms":"250"}"#;
        let file = DecisionConfig::from_config(&parsed(raw, &Env::new()));
        assert_eq!(
            file,
            DecisionConfig {
                provider: DecisionProvider::Jev,
                base_url: Some("https://d.example".to_owned()),
                model: Some("jev-2".to_owned()),
                api_key: Some("from-file".to_owned()),
                timeout_ms: 250,
            }
        );
        let env = env_of([(API_KEY_ENV, "from-env"), (PROVIDER_ENV, "openai")]);
        let both = DecisionConfig::from_config(&parsed(raw, &env));
        assert_eq!(both.api_key.as_deref(), Some("from-env"));
        assert_eq!(both.provider, DecisionProvider::Jev);
        assert!(
            crate::config::parse_config(
                &memory_core::js_json::JsonValue::from_json_str(r#"{"decision_timeout_ms":99}"#)
                    .unwrap_or_else(|e| panic!("{e}")),
                &Env::new(),
                "/home/x"
            )
            .is_err_and(|e| e.text().contains("decision_timeout_ms"))
        );
    }

    #[test]
    fn resolved_settings_override_the_config() {
        let cfg = parsed(
            r#"{"embedding_api_key":"e","decision_provider":"jev","decision_api_key":"k"}"#,
            &Env::new(),
        );
        let base = crate::settings::resolve(&cfg, &Vec::new());
        assert_eq!(
            DecisionConfig::from_entries(&base),
            DecisionConfig::from_config(&cfg)
        );
        let store = vec![
            (
                "decision_provider".to_owned(),
                memory_core::js_json::JsonValue::String("openai".to_owned()),
            ),
            (
                "decision_api_key".to_owned(),
                memory_core::js_json::JsonValue::String(String::new()),
            ),
        ];
        let d = DecisionConfig::from_entries(&crate::settings::resolve(&cfg, &store));
        assert_eq!(d.provider, DecisionProvider::OpenAi);
        assert_eq!(d.api_key, None);
        assert_eq!(d.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(DecisionProvider::None.caps().max_questions, 0);
    }

    #[test]
    fn selection_needs_what_each_provider_needs() {
        let none = select_decision_model(&DecisionConfig::default(), None, None);
        assert!(matches!(none, Ok(None)));
        let jev = DecisionConfig {
            provider: DecisionProvider::Jev,
            ..DecisionConfig::default()
        };
        assert!(matches!(
            select_decision_model(&jev, None, Some(reqwest::Client::new())),
            Err(DecideError::InvalidRequest(m)) if m.contains("decision_api_key") && m.contains(API_KEY_ENV)
        ));
        let keyed = DecisionConfig {
            api_key: Some("k".to_owned()),
            ..jev
        };
        assert!(matches!(
            select_decision_model(&keyed, None, Some(reqwest::Client::new())),
            Ok(Some(_))
        ));
        let chat = DecisionConfig {
            provider: DecisionProvider::Chat,
            ..DecisionConfig::default()
        };
        assert!(select_decision_model(&chat, None, None).is_err());
    }
}
