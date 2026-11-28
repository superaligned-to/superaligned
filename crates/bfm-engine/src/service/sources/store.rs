//! The per-namespace turn file that memories cite as their sources.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::core::namespaces::encode_namespace;
use crate::core::search::bm25::tokenize;
use crate::core::source_turn::{SourceTurn, TURN_PREFIX};
use crate::store::ledger::{append_line, read_jsonl};
use crate::store::port::StoreError;
use crate::store::registry::{vector_store_at, with_state_lock_result, write_state_file};
use crate::store::vectors::Owner;

use crate::core::scrub::scrub_text;
use crate::service::embeddings::vector_store::vector_store_for;
use crate::service::embeddings::{EmbedOpts, Embeddings};
use crate::service::sanitize::{NeverStoreRule, screen_content};

pub const FILE: &str = "source-turns.jsonl";
pub const MAX_TURN_CHARS: usize = 8000;

#[must_use]
pub fn path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir.join(encode_namespace(namespace)).join(FILE)
}

#[must_use]
pub fn turn_id(observation_id: &str) -> String {
    format!("{TURN_PREFIX}{observation_id}")
}

#[must_use]
pub fn clean(text: &str, never_store: &[NeverStoreRule]) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && screen_content(text, never_store).store)
        .then(|| scrub_text(&text.chars().take(MAX_TURN_CHARS).collect::<String>()))
}

pub async fn read(data_dir: &Path, namespace: &str) -> Result<Vec<SourceTurn>, StoreError> {
    read_jsonl(&path_for(data_dir, namespace)).await
}

pub async fn append(
    data_dir: &Path,
    namespace: &str,
    turns: &[SourceTurn],
) -> Result<(), StoreError> {
    let mut body = String::new();
    for t in turns {
        if let Ok(line) = serde_json::to_string(t) {
            body.push_str(&line);
            body.push('\n');
        }
    }
    if body.is_empty() {
        return Ok(());
    }
    append_line(&path_for(data_dir, namespace), &body).await
}

#[derive(Clone, Debug, Default)]
pub struct RemovedTurns {
    pub texts: Vec<String>,
    pub sessions: Vec<String>,
}

pub async fn remove(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    namespace: &str,
    ids: &HashSet<String>,
) -> Result<usize, StoreError> {
    let (removed, _) = remove_collecting_texts(data_dir, embeddings, namespace, ids).await?;
    Ok(removed)
}

pub async fn remove_collecting_texts(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    namespace: &str,
    ids: &HashSet<String>,
) -> Result<(usize, RemovedTurns), StoreError> {
    let _ = embeddings;
    let path = path_for(data_dir, namespace);
    let (removed, details) = with_state_lock_result(&path, || async {
        let turns: Vec<SourceTurn> = read_jsonl(&path).await?;
        let mut kept: Vec<&SourceTurn> = Vec::with_capacity(turns.len());
        let mut details = RemovedTurns::default();
        for t in &turns {
            if ids.contains(&t.id) {
                details.texts.push(t.text.clone());
                let sess = t.session_key.trim();
                if !sess.is_empty()
                    && sess != "direct"
                    && !details.sessions.iter().any(|s| s == sess)
                {
                    details.sessions.push(sess.to_owned());
                }
            } else {
                kept.push(t);
            }
        }
        let removed = turns.len() - kept.len();
        if removed > 0 {
            let mut body = String::new();
            for t in kept {
                if let Ok(line) = serde_json::to_string(t) {
                    body.push_str(&line);
                    body.push('\n');
                }
            }
            write_state_file(&path, &body).await?;
        }
        Ok((removed, details))
    })
    .await?;
    if let Some(db) = vector_store_at(data_dir) {
        for id in ids {
            let _ = db.forget(Owner::Turn, id).await;
        }
    }
    Ok((removed, details))
}

pub async fn embed(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    items: &[(String, String)],
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let texts: Vec<String> = items.iter().map(|(_, t)| t.clone()).collect();
    let vectors = embeddings
        .embed(&texts, EmbedOpts::default())
        .await
        .map_err(|e| e.to_string())?;
    if vectors.len() != items.len() {
        return Err(format!(
            "asked for {} vectors, got {}",
            items.len(),
            vectors.len()
        ));
    }
    let space = embeddings.space().map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, Vec<f64>)> = items
        .iter()
        .zip(vectors)
        .map(|((id, text), v)| (id.clone(), text.clone(), v))
        .collect();
    vector_store_for(data_dir, Owner::Turn, &space)
        .upsert(&rows)
        .await
        .map_err(|e| e.message)
}

fn find_quote(text: &str, quote: &str) -> bool {
    let q = quote.trim();
    !q.is_empty() && (text.contains(q) || text.to_lowercase().contains(&q.to_lowercase()))
}

#[must_use]
pub fn link_turns(content: &str, quote: Option<&str>, turns: &[(String, String)]) -> Vec<String> {
    if let Some(found) = quote.and_then(|q| turns.iter().find(|(_, text)| find_quote(text, q))) {
        return vec![found.0.clone()];
    }
    let want: HashSet<String> = tokenize(content).into_iter().collect();
    if want.is_empty() {
        return Vec::new();
    }
    let mut best: Option<(usize, &str)> = None;
    for (id, text) in turns {
        let have: HashSet<String> = tokenize(text).into_iter().collect();
        let hits = want.iter().filter(|t| have.contains(*t)).count();
        if hits > best.map_or(0, |(n, _)| n) {
            best = Some((hits, id));
        }
    }
    best.map(|(_, id)| vec![id.to_owned()]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::sanitize::never_store_rule;

    fn turns() -> Vec<(String, String)> {
        vec![
            (
                "turn-a".to_owned(),
                "Caroline: Hey Mel! How was the weekend?".to_owned(),
            ),
            (
                "turn-b".to_owned(),
                "Melanie: We went camping in the mountains and saw the Perseid meteor shower."
                    .to_owned(),
            ),
        ]
    }

    #[test]
    fn a_quote_finds_its_turn_whatever_the_case() {
        let got = link_turns("x", Some("PERSEID meteor shower"), &turns());
        assert_eq!(got, ["turn-b"]);
    }

    #[test]
    fn without_a_quote_the_turn_sharing_most_words_wins() {
        let got = link_turns(
            "Melanie went camping and watched the meteor shower",
            None,
            &turns(),
        );
        assert_eq!(got, ["turn-b"]);
        assert!(link_turns("quantum", None, &turns()).is_empty());
    }

    #[test]
    fn a_turn_a_never_store_rule_refuses_is_not_kept() {
        let rules = [never_store_rule("secret plan").unwrap_or_else(|e| panic!("{e}"))];
        assert_eq!(clean(" hello ", &rules).as_deref(), Some("hello"));
        assert!(clean("the secret plan is", &rules).is_none());
        assert!(clean("   ", &rules).is_none());
        let long = "a ".repeat(MAX_TURN_CHARS);
        assert_eq!(
            clean(&long, &rules).map(|t| t.chars().count()),
            Some(MAX_TURN_CHARS)
        );
    }

    #[tokio::test]
    async fn removed_turns_leave_the_file_and_the_rest_stay_in_order() {
        let dir = crate::service::test_support::temp_dir("memory-sources-rm-");
        let mk = |n: u32| SourceTurn {
            id: turn_id(&format!("o{n}")),
            namespace: "ns".to_owned(),
            session_key: "s".to_owned(),
            pos: n,
            role: "user".to_owned(),
            at: "2023-05-08T00:00:00.000Z".to_owned(),
            text: format!("t{n}"),
        };
        append(dir.path(), "ns", &[mk(0), mk(1), mk(2)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let gone: HashSet<String> = [mk(1).id].into_iter().collect();
        let n = remove(dir.path(), None, "ns", &gone)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(n, 1);
        let got = read(dir.path(), "ns")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got, [mk(0), mk(2)]);
        let none = remove(dir.path(), None, "ns", &gone)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(none, 0);
    }

    #[tokio::test]
    async fn turns_append_and_read_back_in_order() {
        let dir = crate::service::test_support::temp_dir("memory-sources-");
        let mk = |n: u32| SourceTurn {
            id: turn_id(&format!("o{n}")),
            namespace: "ns".to_owned(),
            session_key: "s".to_owned(),
            pos: n,
            role: "user".to_owned(),
            at: "2023-05-08T00:00:00.000Z".to_owned(),
            text: format!("t{n}"),
        };
        append(dir.path(), "ns", &[mk(0), mk(1)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        append(dir.path(), "ns", &[mk(2)])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let got = read(dir.path(), "ns")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got, [mk(0), mk(1), mk(2)]);
        assert!(
            read(dir.path(), "other")
                .await
                .unwrap_or_default()
                .is_empty()
        );
    }
}
