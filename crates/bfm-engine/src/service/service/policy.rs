//! The ingest policy and the vocabulary and never-store rules it reads.

use std::sync::{Arc, Mutex};

use crate::core::vocab::Vocabulary as Compiled;
use serde_json::Value;

use crate::service::sanitize::{NeverStoreRule, compile_never_store};

use super::settings::Eff;

pub(crate) const SEMANTIC_DEDUP_THRESHOLD: f64 = 0.92;

#[derive(Clone, Debug)]
pub struct IngestPolicy {
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub vocab: Arc<Compiled>,
}

pub(crate) struct PolicyReader {
    file_rules: Vec<NeverStoreRule>,
    vocab: Arc<Compiled>,
    memo: Mutex<Option<(String, Vec<NeverStoreRule>)>>,
}

impl PolicyReader {
    #[must_use]
    pub(crate) fn new(file_rules: Vec<NeverStoreRule>, vocab: Arc<Compiled>) -> Self {
        Self {
            file_rules,
            vocab,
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
        Ok(ingest_policy_from(rules, Arc::clone(&self.vocab)))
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
fn ingest_policy_from(never_store: Vec<NeverStoreRule>, vocab: Arc<Compiled>) -> IngestPolicy {
    IngestPolicy {
        never_store,
        semantic_dedup_threshold: SEMANTIC_DEDUP_THRESHOLD,
        vocab,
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
