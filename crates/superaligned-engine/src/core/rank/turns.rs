use std::hash::{DefaultHasher, Hash, Hasher};

use super::admission::name;
use crate::core::search::bm25::words;
use crate::core::types::MemoryFile;

pub const SAVED_TURN: &str = "saved_turn";

const NOT_WRITTEN_BY_THE_WORKER: [&str; 5] =
    ["origin", "entityRef", "tags", "sources", "derivedFrom"];
const ENDS: [char; 9] = ['.', '!', '?', '\n', '。', '！', '？', '؟', '…'];
const ASKS: [char; 3] = ['?', '？', '؟'];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SavedTurns {
    #[default]
    Keep,
    HideQuestions,
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedTurn {
    asks: bool,
    words: u64,
}

#[must_use]
pub fn saved_turn(file: &MemoryFile) -> Option<SavedTurn> {
    let fm = &file.frontmatter;
    let said = name(fm, "observedAt")?;
    let as_written = fm.category_name() == Some("fact")
        && name(fm, "agent").is_some()
        && name(fm, "threadId").is_some_and(|thread| thread != "direct")
        && fm.created().is_some_and(|created| created != said)
        && NOT_WRITTEN_BY_THE_WORKER
            .iter()
            .all(|key| fm.get(key).is_none());
    as_written.then(|| SavedTurn {
        asks: only_asks(&file.content),
        words: words_key(&file.content),
    })
}

fn words_key(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    words(&text.to_lowercase()).hash(&mut hasher);
    hasher.finish()
}

fn only_asks(text: &str) -> bool {
    let mut asked = false;
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest
            .char_indices()
            .find(|&(at, c)| {
                let next = rest[at + c.len_utf8()..].chars().next();
                ENDS.contains(&c) && (!c.is_ascii() || next.is_none_or(|n| !n.is_alphanumeric()))
            })
            .map_or(rest.len(), |(at, c)| at + c.len_utf8());
        let (sentence, after) = rest.split_at(end);
        rest = after;
        if sentence.chars().any(char::is_alphanumeric) {
            if !sentence.ends_with(ASKS) {
                return false;
            }
            asked = true;
        }
    }
    asked
}

impl SavedTurns {
    #[must_use]
    pub fn hides(self, turn: Option<SavedTurn>, prompt: u64) -> bool {
        match self {
            Self::Keep => false,
            Self::HideQuestions => turn.is_some_and(|t| t.asks || t.words == prompt),
            Self::Hide => turn.is_some(),
        }
    }

    #[must_use]
    pub fn prompt_key(self, prompt: &str) -> u64 {
        if self == Self::HideQuestions {
            words_key(prompt)
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::MemoryFrontmatter;

    fn turn(content: &str) -> MemoryFile {
        let at = "2026-03-01T00:00:02.000Z";
        let mut frontmatter = MemoryFrontmatter::new("m", "fact", at, at, "s1", "team");
        frontmatter.set("agent", "codex");
        frontmatter.set("threadId", "s1");
        frontmatter.set("observedAt", "2026-03-01T00:00:00.000Z");
        MemoryFile {
            locator: "team/m.md".to_owned(),
            frontmatter,
            content: content.to_owned(),
        }
    }

    #[test]
    fn a_turn_only_asks_when_every_sentence_is_a_question() {
        for asks in [
            "it's 2pm, can I run the migration now?",
            "is v1.2 out? and in foo.rs?!",
            "posso fare le migrazioni adesso?",
            "¿podemos hacer deploy?",
            "今デプロイできますか？",
            "هل يمكنني النشر الآن؟",
            "ready (or not)?)",
        ] {
            assert!(only_asks(asks), "{asks}");
        }
        for states in [
            "we never deploy on Fridays",
            "Postgres is on 18 in production. Can you update the docs?",
            "don't touch the billing table, finance reads it. ok?",
            "Can you update the docs?\nWe moved to Postgres 18",
            "本番は18です。更新できますか？",
            "the pattern is a?b",
            "???",
            "",
        ] {
            assert!(!only_asks(states), "{states}");
        }
    }

    #[test]
    fn only_a_turn_saved_as_written_is_a_saved_turn() {
        assert!(saved_turn(&turn("we use pnpm")).is_some());
        for (key, value) in [
            ("observedAt", "2026-03-01T00:00:02.000Z"),
            ("category", "principle"),
            ("threadId", "direct"),
            ("agent", ""),
            ("origin", "explicit"),
            ("entityRef", "tool:pnpm"),
        ] {
            let mut file = turn("do we use pnpm?");
            file.frontmatter.set(key, value);
            assert_eq!(saved_turn(&file), None, "{key}");
        }
    }

    #[test]
    fn a_repeated_prompt_is_hidden_without_a_question_mark_and_a_statement_is_not() {
        let hide = SavedTurns::HideQuestions;
        let prompt = hide.prompt_key("Sono le 14, posso fare le migrazioni adesso");
        for (content, hidden) in [
            ("sono le 14 posso fare le migrazioni adesso!", true),
            ("posso fare le migrazioni?", true),
            ("le migrazioni si fanno dopo le 18", false),
        ] {
            assert_eq!(
                hide.hides(saved_turn(&turn(content)), prompt),
                hidden,
                "{content}"
            );
        }
        assert!(SavedTurns::Hide.hides(saved_turn(&turn("we use pnpm")), 0));
        assert!(!SavedTurns::Hide.hides(None, 0));
        assert!(!SavedTurns::Keep.hides(saved_turn(&turn("ok?")), 0));
    }
}
