//! Correction candidate types and target selection.

use crate::core::supersession::supersession_key;
use crate::core::types::MemoryFile;

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionCandidate {
    pub file: MemoryFile,
    pub score: f64,
}

/// A replacement narrows by supersession key. Without one, the top-scoring
/// candidate wins only when it is clearly ahead — a near tie means the user's
/// words did not identify a single memory, and retiring a guess is worse than
/// retiring nothing.
#[must_use]
pub fn pick_target<'a>(
    candidates: &'a [CorrectionCandidate],
    replacement: Option<&MemoryFile>,
) -> Option<&'a MemoryFile> {
    if let Some(replacement) = replacement
        && let Some(key) = supersession_key(&replacement.frontmatter, None)
    {
        let keyed: Vec<&CorrectionCandidate> = candidates
            .iter()
            .filter(|candidate| {
                supersession_key(&candidate.file.frontmatter, None).as_deref() == Some(key.as_str())
            })
            .collect();
        match keyed.as_slice() {
            [single] => return Some(&single.file),
            [] => {}
            _ => return None,
        }
    }
    let mut sorted: Vec<&CorrectionCandidate> = candidates.iter().collect();
    sorted.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let top = sorted.first()?;
    let next = sorted.get(1);
    if next.is_some_and(|next| next.score >= top.score * 0.9) {
        return None;
    }
    Some(&top.file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::MemoryFrontmatter;
    use serde_json::Value;

    fn memory(id: &str, over: &[(&str, Value)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            "fact",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "team",
        );
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("/{id}.md"),
            content: id.to_owned(),
            frontmatter,
        }
    }

    fn candidate(id: &str, score: f64, over: &[(&str, Value)]) -> CorrectionCandidate {
        CorrectionCandidate {
            file: memory(id, over),
            score,
        }
    }

    fn keyed(id: &str, score: f64, field: &str) -> CorrectionCandidate {
        candidate(
            id,
            score,
            &[
                ("entityRef", "svc".into()),
                (
                    "structuredAttributes",
                    serde_json::from_str::<Value>(&format!("{{\"field\":\"{field}\"}}"))
                        .unwrap_or(Value::Null),
                ),
            ],
        )
    }

    #[test]
    fn a_replacement_narrows_by_supersession_key_and_an_ambiguous_key_resolves_nothing() {
        let replacement = memory(
            "mem-new",
            &[
                ("entityRef", "svc".into()),
                (
                    "structuredAttributes",
                    serde_json::from_str::<Value>("{\"field\":\"port\"}").unwrap_or(Value::Null),
                ),
            ],
        );
        let candidates = vec![keyed("a", 1.0, "port"), keyed("b", 0.2, "owner")];
        assert_eq!(
            pick_target(&candidates, Some(&replacement)).and_then(|file| file.frontmatter.id()),
            Some("a"),
            "the keyed candidate wins over the higher-scoring other"
        );

        let ambiguous = vec![keyed("a", 1.0, "port"), keyed("b", 0.9, "port")];
        assert_eq!(
            pick_target(&ambiguous, Some(&replacement)),
            None,
            "two keyed candidates are ambiguous, not a race to the top score"
        );
    }

    #[test]
    fn without_a_replacement_the_top_score_wins_only_when_it_is_clearly_ahead() {
        let clear = vec![candidate("a", 1.0, &[]), candidate("b", 0.5, &[])];
        assert_eq!(
            pick_target(&clear, None).and_then(|file| file.frontmatter.id()),
            Some("a")
        );
        let near_tie = vec![candidate("a", 1.0, &[]), candidate("b", 0.9, &[])];
        assert_eq!(
            pick_target(&near_tie, None),
            None,
            "a near tie retires nothing"
        );
        assert_eq!(pick_target(&[], None), None);
    }
}
