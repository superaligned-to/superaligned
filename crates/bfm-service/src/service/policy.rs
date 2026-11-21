use std::sync::Mutex;

use bfm_core::category_vocab::{CategoryDef, CategoryVocab};
use serde_json::Value;

use crate::buffer::{BUFFER_MAX_MINUTES, BUFFER_MAX_TURNS, BufferPolicy, EXTRACTION_MIN_CHARS};
use crate::config::Config;
use crate::extraction::{extraction_guidance, extraction_instruction};
use crate::profile::{DEFAULT_RESERVED, PRESETS, Vocabulary, resolve};
use crate::sanitize::{NeverStoreRule, compile_never_store};
use crate::signal::SignalWords;

use super::settings::Eff;

pub const SEMANTIC_DEDUP_THRESHOLD: f64 = 0.92;

#[derive(Clone, Debug)]
pub struct IngestPolicy {
    pub buffer: BufferPolicy,
    pub extraction_instruction: String,
    pub guidance: Option<String>,
    pub judge_enabled: bool,
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub extraction_model: String,
    pub categories: CategoryVocab,
    pub judge_fragment: Option<String>,
}

pub struct PolicyReader {
    file_rules: Vec<NeverStoreRule>,
    memo: Mutex<Option<(String, Vec<NeverStoreRule>)>>,
}

impl PolicyReader {
    #[must_use]
    pub fn new(file_rules: Vec<NeverStoreRule>) -> Self {
        Self {
            file_rules,
            memo: Mutex::new(None),
        }
    }

    pub fn read(&self, eff: &Eff) -> Result<IngestPolicy, String> {
        let patterns = eff
            .get("never_store_patterns")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        let key = patterns.to_string();
        let mut memo = self.memo.lock().map_err(|e| e.to_string())?;
        let rules = match memo.as_ref() {
            Some((held, rules)) if *held == key => rules.clone(),
            _ => {
                let all = never_store_rules(&self.file_rules, Some(&patterns))?;
                *memo = Some((key, all.clone()));
                all
            }
        };
        Ok(ingest_policy_from(eff, rules))
    }
}

pub fn never_store_rules(
    file: &[NeverStoreRule],
    patterns: Option<&Value>,
) -> Result<Vec<NeverStoreRule>, String> {
    let list: Vec<String> = patterns
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|p| p.as_str().map(str::to_owned))
        .collect();
    let compiled = compile_never_store(&list).map_err(|e| e.message().to_owned())?;
    let mut all = file.to_vec();
    all.extend(compiled);
    Ok(all)
}

pub fn vocabulary_for(cfg: &Config) -> Result<Vocabulary, String> {
    if cfg.profiles.is_empty() {
        return Ok(Vocabulary::default());
    }

    let dir = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .map(|h| std::path::PathBuf::from(bfm_core::compat::state_dir(&h)).join("profiles"));

    resolve(&cfg.profiles, &DEFAULT_RESERVED, PRESETS, dir.as_deref())
        .map_err(|e| format!("profiles: {}", e.text()))
}

pub fn categories_of(v: &Vocabulary) -> Result<CategoryVocab, String> {
    CategoryVocab::extended(
        v.categories
            .iter()
            .map(|c| CategoryDef {
                name: c.name.clone(),
                desc: c.desc.clone(),
                base_importance: c.base_importance,
            })
            .collect(),
    )
}

#[must_use]
pub fn ingest_policy_from(eff: &Eff, never_store: Vec<NeverStoreRule>) -> IngestPolicy {
    IngestPolicy {
        buffer: BufferPolicy {
            buffer_max_turns: BUFFER_MAX_TURNS,
            buffer_max_minutes: BUFFER_MAX_MINUTES,
            extraction_min_chars: EXTRACTION_MIN_CHARS,
            signal_words: eff.get("signal_words").map(SignalWords::from_json),
        },
        extraction_instruction: eff
            .str("extraction_instruction")
            .unwrap_or_default()
            .to_owned(),
        guidance: eff
            .str("extraction_instruction")
            .map(str::trim)
            .filter(|t| {
                !t.is_empty()
                    && *t != extraction_instruction().trim()
                    && *t != extraction_guidance().trim()
            })
            .map(str::to_owned),
        judge_enabled: eff.flag("judge_enabled"),
        never_store,
        semantic_dedup_threshold: SEMANTIC_DEDUP_THRESHOLD,
        extraction_model: crate::llm::select::model_for(&eff.0, crate::llm::Job::Extraction),
        categories: CategoryVocab::builtin(),
        judge_fragment: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pats(list: &[&str]) -> Value {
        Value::Array(
            list.iter()
                .map(|p| Value::String((*p).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn file_rules_come_first_then_runtime_patterns() {
        let file = compile_never_store(&["alpha".to_owned()]).unwrap_or_else(|err| panic!("{err}"));
        let res =
            never_store_rules(&file, Some(&pats(&["beta"]))).unwrap_or_else(|err| panic!("{err}"));
        let srcs: Vec<&str> = res.iter().map(|r| r.source.as_str()).collect();
        assert_eq!(srcs, ["alpha", "beta"]);
    }

    #[test]
    fn absent_patterns_keep_file_rules() {
        let file = compile_never_store(&["alpha".to_owned()]).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            never_store_rules(&file, None)
                .unwrap_or_else(|err| panic!("{err}"))
                .len(),
            1
        );
    }

    #[test]
    fn an_invalid_runtime_pattern_errors() {
        assert!(never_store_rules(&[], Some(&pats(&["("]))).is_err());
    }
}
