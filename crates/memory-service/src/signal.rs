//! The signal scanner: the built-in lists, their bounds, the levels, and the
//! `iu`-flag compilation the settings write validates against.
//!
//! Ported from `apps/server/src/signal.ts`. The scanner and the compilation
//! live here because both share the workspace's operator-pattern matcher —
//! `crate::pattern`. Node's memo is reproduced
//! keyed by the JSON of the word lists: the store re-reads its file per
//! request, so the lists arrive as fresh values each time and only content
//! says whether anything changed.
//!
//! Each entry is a word or phrase; `\w*` and `(a|b)` are allowed. Patterns are
//! morphology-aware — decide / decided / deciding — because a base-form-only
//! matcher misses the way people actually write.

use std::sync::{Arc, Mutex, OnceLock};

use memory_core::js_json::JsonValue;

use memory_core::pattern::{Flags, Pattern};

/// The closed set of signal levels, strongest first.
pub const LEVELS: [&str; 3] = ["high", "medium", "low"];

pub const SIGNAL_WORDS_MAX: usize = 64;
pub const SIGNAL_WORD_LEN_MAX: usize = 128;

/// The built-in lists, exactly as the TypeScript object freezes them.
#[must_use]
pub fn default_signal_words() -> [(&'static str, Vec<&'static str>); 3] {
    [
        (
            "high",
            vec![
                "decid\\w*",
                "decision\\w*",
                "settled on",
                "chose",
                "choosing",
                "picked",
                "going with",
                "i will",
                "we will",
                "i'll",
                "we'll",
                "promis\\w*",
                "by (monday|tuesday|wednesday|thursday|friday|next week|tomorrow)",
                "actually",
                "that's wrong",
                "thats wrong",
                "no longer",
                "not anymore",
                "i was wrong",
                "correction",
                "always",
                "never",
                "rule of thumb",
                "as a rule",
            ],
        ),
        (
            "medium",
            vec![
                "prefer\\w*",
                "rather",
                "favourite",
                "favorite",
                "hate",
                "dislik\\w*",
                "my name is",
                "i work (at|on)",
                "i'm the",
                "i am the",
                "our team",
                "works? with",
                "reports? to",
                "manages?",
                "collaborat\\w*",
                "i know",
                "familiar with",
                "experienced (in|with)",
                "learning",
            ],
        ),
        (
            "low",
            vec![
                "remember",
                "note that",
                "keep in mind",
                "for the record",
                "(is|are|was|were) (a|an|the|our|my)",
            ],
        ),
    ]
}

/// The word lists as a value; `DEFAULT` is [`default_signal_words`] flattened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalWords {
    pub high: Vec<String>,
    pub medium: Vec<String>,
    pub low: Vec<String>,
}

impl Default for SignalWords {
    fn default() -> Self {
        Self::builtin()
    }
}

impl SignalWords {
    /// The built-in lists as owned strings.
    #[must_use]
    pub fn builtin() -> Self {
        let mut words = Self {
            high: Vec::new(),
            medium: Vec::new(),
            low: Vec::new(),
        };
        for (level, list) in default_signal_words() {
            let slot = match level {
                "high" => &mut words.high,
                "medium" => &mut words.medium,
                _ => &mut words.low,
            };
            *slot = list.into_iter().map(str::to_owned).collect();
        }
        words
    }

    /// The level lists in evaluation order, with their names.
    #[must_use]
    pub fn by_level(&self) -> [(&'static str, &[String]); 3] {
        [
            ("high", &self.high),
            ("medium", &self.medium),
            ("low", &self.low),
        ]
    }

    /// Read the lists off a resolved settings value. Missing levels read as
    /// empty, mirroring a store written before the field existed.
    #[must_use]
    pub fn from_json(value: &JsonValue) -> Self {
        let list = |level: &str| -> Vec<String> {
            value
                .get(level)
                .and_then(JsonValue::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            high: list("high"),
            medium: list("medium"),
            low: list("low"),
        }
    }
}

/// The four levels, in match order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalLevel {
    High,
    Medium,
    Low,
    None,
}

impl SignalLevel {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::None => "none",
        }
    }
}

/// One scan's answer: the strongest level with a hit, and every word it saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalScan {
    pub level: SignalLevel,
    pub matched: Vec<String>,
}

/// The compiled tables: one pattern per word, in list order. The memo key
/// lives in the memo cell, not here.
#[derive(Debug)]
pub struct CompiledSignals {
    high: Vec<(String, Pattern)>,
    medium: Vec<(String, Pattern)>,
    low: Vec<(String, Pattern)>,
}

/// The word's compiled source: `\b(?:{word})\b`, exactly as Node's
/// `signalPattern` wraps it. Exposed because the refusal message quotes it.
#[must_use]
pub fn signal_pattern_source(word: &str) -> String {
    format!("\\b(?:{word})\\b")
}

/// A refused word, naming the level and index the way the settings write
/// reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalWordsError {
    message: String,
}

impl SignalWordsError {
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for SignalWordsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SignalWordsError {}

impl CompiledSignals {
    /// Compile every word; the first refusal names its level and index:
    /// `signal_words.high[0] is not a valid pattern: {engine message}`.
    pub fn compile(words: &SignalWords) -> Result<Self, SignalWordsError> {
        let compile_level =
            |level: &str, list: &[String]| -> Result<Vec<(String, Pattern)>, SignalWordsError> {
                list.iter()
                    .enumerate()
                    .map(|(index, word)| {
                        Pattern::compile(&signal_pattern_source(word), Flags::iu())
                            .map(|pattern| (word.clone(), pattern))
                            .map_err(|error| SignalWordsError {
                                message: format!(
                                    "signal_words.{level}[{index}] is not a valid pattern: {}",
                                    error.message()
                                ),
                            })
                    })
                    .collect()
            };
        Ok(Self {
            high: compile_level("high", &words.high)?,
            medium: compile_level("medium", &words.medium)?,
            low: compile_level("low", &words.low)?,
        })
    }

    /// `scanSignals`: the strongest level with any hit, and the hit words.
    #[must_use]
    pub fn scan(&self, text: &str) -> SignalScan {
        let high = first_matches(text, &self.high);
        if !high.is_empty() {
            return SignalScan {
                level: SignalLevel::High,
                matched: high,
            };
        }
        let medium = first_matches(text, &self.medium);
        if !medium.is_empty() {
            return SignalScan {
                level: SignalLevel::Medium,
                matched: medium,
            };
        }
        let low = first_matches(text, &self.low);
        if !low.is_empty() {
            return SignalScan {
                level: SignalLevel::Low,
                matched: low,
            };
        }
        SignalScan {
            level: SignalLevel::None,
            matched: Vec::new(),
        }
    }
}

fn first_matches(text: &str, table: &[(String, Pattern)]) -> Vec<String> {
    table
        .iter()
        .filter(|(_, pattern)| pattern.test(text))
        .map(|(word, _)| word.clone())
        .collect()
}

/// The memo key: `JSON.stringify(words)` over the three lists in order.
#[must_use]
pub fn memo_key(words: &SignalWords) -> String {
    let render = |list: &[String]| {
        let body: Vec<String> = list
            .iter()
            .map(|word| JsonValue::String(word.clone()).to_json_string())
            .collect();
        format!("[{}]", body.join(","))
    };
    format!(
        "{{\"high\":{},\"medium\":{},\"low\":{}}}",
        render(&words.high),
        render(&words.medium),
        render(&words.low)
    )
}

/// The memo cell: the last compiled list, keyed by its content JSON.
type Memo = OnceLock<Mutex<Option<(String, Arc<CompiledSignals>)>>>;

static MEMO: Memo = OnceLock::new();

/// `scanSignals(text, words)`: the module-level memo of `signal.ts`, keyed by
/// content. A store whose words are refused (unreachable through the settings
/// write, which validates them) scans as no signal rather than failing every
/// observe call.
#[must_use]
pub fn scan_signals(text: &str, words: &SignalWords) -> SignalScan {
    let key = memo_key(words);
    let memo = MEMO.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = memo.lock()
        && let Some((held_key, compiled)) = guard.as_ref()
        && *held_key == key
    {
        return compiled.scan(text);
    }
    match CompiledSignals::compile(words) {
        Ok(compiled) => {
            let compiled = Arc::new(compiled);
            if let Ok(mut guard) = memo.lock() {
                *guard = Some((key, Arc::clone(&compiled)));
            }
            compiled.scan(text)
        }
        Err(_) => SignalScan {
            level: SignalLevel::None,
            matched: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_are_within_the_bounds_they_are_held_to() {
        for (level, words) in default_signal_words() {
            assert!(words.len() <= SIGNAL_WORDS_MAX, "{level}");
            for word in words {
                assert!(
                    !word.is_empty() && word.len() <= SIGNAL_WORD_LEN_MAX,
                    "{word}"
                );
            }
        }
    }

    #[test]
    fn scanning_returns_the_strongest_level_and_every_hit() {
        let Ok(compiled) = CompiledSignals::compile(&SignalWords::builtin()) else {
            panic!("built-ins compile");
        };
        let scan = compiled.scan("I decided we will use Postgres; prefer it");
        assert_eq!(scan.level, SignalLevel::High);
        assert!(scan.matched.contains(&"decid\\w*".to_owned()));
        assert!(scan.matched.contains(&"we will".to_owned()));
        // Only the level that decided is reported, not weaker hits.
        assert!(!scan.matched.contains(&"prefer\\w*".to_owned()));

        let scan = compiled.scan("my name is Rob");
        assert_eq!(scan.level, SignalLevel::Medium);
        assert_eq!(scan.matched, vec!["my name is".to_owned()]);

        let scan = compiled.scan("remember the milk");
        assert_eq!(scan.level, SignalLevel::Low);
        assert_eq!(scan.matched, vec!["remember".to_owned()]);

        let scan = compiled.scan("the weather is fine");
        assert_eq!(scan.level, SignalLevel::None);
        assert!(scan.matched.is_empty());
    }

    #[test]
    fn the_recorded_refusal_keeps_nodes_message() {
        let words = SignalWords {
            high: vec!["(".to_owned()],
            medium: Vec::new(),
            low: Vec::new(),
        };
        let error = match CompiledSignals::compile(&words) {
            Err(error) => error,
            Ok(_) => panic!("refused"),
        };
        assert_eq!(
            error.message(),
            "signal_words.high[0] is not a valid pattern: Invalid regular expression: /\\b(?:()\\b/iu: Unterminated group"
        );
    }

    #[test]
    fn the_memo_key_is_content_addressed() {
        let words = SignalWords::builtin();
        assert_eq!(memo_key(&words), memo_key(&SignalWords::builtin()));
        let mut other = SignalWords::builtin();
        other.high.push("extra".to_owned());
        assert_ne!(memo_key(&words), memo_key(&other));
    }
}
