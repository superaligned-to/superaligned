//! The ingest policy and the vocabulary and never-store rules it reads.

use std::sync::{Arc, Mutex};

use crate::core::vocab::Vocabulary as Compiled;
use serde_json::Value;

use crate::service::config::ingest::{extraction_guidance, extraction_instruction, model_for};
use crate::service::sanitize::{NeverStoreRule, compile_never_store};

use super::settings::Eff;

pub(crate) const SEMANTIC_DEDUP_THRESHOLD: f64 = 0.92;

#[derive(Clone, Debug)]
pub struct IngestPolicy {
    pub signal_words: Option<Value>,
    pub extraction_instruction: String,
    pub guidance: Option<String>,
    pub judge_enabled: bool,
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub extraction_model: String,
    pub vocab: Arc<Compiled>,
    pub judge_fragment: Option<String>,
}

pub(crate) struct PolicyReader {
    file_rules: Vec<NeverStoreRule>,
    vocab: Arc<Compiled>,
    judge_fragment: Option<String>,
    memo: Mutex<Option<(String, Vec<NeverStoreRule>)>>,
}

impl PolicyReader {
    #[must_use]
    pub(crate) fn new(
        file_rules: Vec<NeverStoreRule>,
        vocab: Arc<Compiled>,
        judge_fragment: Option<String>,
    ) -> Self {
        Self {
            file_rules,
            vocab,
            judge_fragment,
            memo: Mutex::new(None),
        }
    }

    pub(crate) fn read(&self, eff: &Eff) -> Result<IngestPolicy, String> {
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
        Ok(ingest_policy_from(
            eff,
            rules,
            Arc::clone(&self.vocab),
            self.judge_fragment.clone(),
        ))
    }
}

pub(crate) fn never_store_rules(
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

#[must_use]
fn ingest_policy_from(
    eff: &Eff,
    never_store: Vec<NeverStoreRule>,
    vocab: Arc<Compiled>,
    judge_fragment: Option<String>,
) -> IngestPolicy {
    IngestPolicy {
        signal_words: eff.get("signal_words").cloned(),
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
        extraction_model: model_for(&eff.0, "extraction"),
        vocab,
        judge_fragment,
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
