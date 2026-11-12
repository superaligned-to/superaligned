//! The correction detector and its target resolution (ported from
//! `apps/server/src/correction.ts`).
//!
//! The detector decides whether a correction happened; the model only supplies
//! the corrected text. Moving the destroy decision onto a model output field
//! would keep the confidence floor while removing the guards that floor
//! assumes, and this path retires stored data.
//!
//! Target resolution is two-stage: search by hint, then pick by supersession key
//! when a replacement exists, or by score when it does not. Key-only resolution
//! cannot resolve a retraction — there is no replacement fact to derive a key
//! from — which is the case key-based targeting exists to trade away.
//!
//! What is ported here is the *decision*: the detector and the two pickers. The
//! search, the storage read and the ledger write around them are I/O and stay
//! with the service.
//!
//! The detector's patterns are Node regular expressions with the `i` and `u`
//! flags. `regex` is not in the workspace's dependency table (its transitive
//! closure would raise the lock ceiling for one module), so the six patterns are
//! matched by hand against the lowercased text, with ECMAScript's ASCII word
//! boundary rule (`\b` is defined by `[A-Za-z0-9_]` even under `u`) written
//! next to each one. The recorded vectors in the lane are the spec.

use crate::js_json::JsonValue;
use crate::js_text::{js_to_lowercase, js_trim, js_utf16_slice};
use crate::supersession::supersession_key;
use crate::types::{MemoryFile, MemoryFrontmatter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    Update,
    Retract,
}

impl Polarity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Polarity::Update => "update",
            Polarity::Retract => "retract",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DetectedCorrection {
    pub target_hint: String,
    pub polarity: Polarity,
    pub confidence: f64,
    pub trigger: String,
}

/// The longest hint the detector keeps: `slice(0, 120)` counts UTF-16 code
/// units.
const HINT_LIMIT: usize = 120;

/// Deliberately conservative: it prefers a missed correction to a false one,
/// because a false positive retires data the user never asked to lose.
#[must_use]
pub fn detect_correction(text: &str) -> Option<DetectedCorrection> {
    let lowered = js_to_lowercase(text);
    for reject in REJECTS {
        if (reject.matches)(&lowered) {
            return None;
        }
    }
    for &(trigger, matches, polarity, confidence) in SIGNALS {
        if !matches(&lowered) {
            continue;
        }
        let hint = js_trim(&js_utf16_slice(strip_leading_non_word(text), 0, HINT_LIMIT)).to_owned();
        if hint.is_empty() {
            return None;
        }
        return Some(DetectedCorrection {
            target_hint: hint,
            polarity,
            confidence,
            trigger: trigger.to_owned(),
        });
    }
    None
}

struct Pattern {
    matches: fn(&str) -> bool,
}

const REJECTS: &[Pattern] = &[
    // /\b(if|suppose|imagine|what if|hypothetically|would be|were to)\b/iu
    Pattern {
        matches: |text| {
            phrase(text, "if")
                || phrase(text, "suppose")
                || phrase(text, "imagine")
                || phrase(text, "what if")
                || phrase(text, "hypothetically")
                || phrase(text, "would be")
                || phrase(text, "were to")
        },
    },
    // /\b(they said|he said|she said|someone said|the docs say|according to)\b/iu
    Pattern {
        matches: |text| {
            phrase(text, "they said")
                || phrase(text, "he said")
                || phrase(text, "she said")
                || phrase(text, "someone said")
                || phrase(text, "the docs say")
                || phrase(text, "according to")
        },
    },
    // /["“][^"”]{8,}["”]/u
    Pattern {
        matches: quoted_run_of_eight,
    },
    // /\b(never ?mind|ignore that|scratch that|my mistake, it is)\b/iu
    Pattern {
        matches: |text| {
            phrase(text, "never mind")
                || phrase(text, "nevermind")
                || phrase(text, "ignore that")
                || phrase(text, "scratch that")
                || phrase(text, "my mistake, it is")
        },
    },
];

/// One signal: its trigger name, its matcher, its polarity and its confidence.
type Signal = (&'static str, fn(&str) -> bool, Polarity, f64);

/// The six signals in the recorded order: the first one that fires wins.
const SIGNALS: &[Signal] = &[
    // /\b(that's|thats|that is) (wrong|incorrect|not right)\b/iu
    (
        "explicit-wrong",
        |text| {
            ["that's", "thats", "that is"].iter().any(|prefix| {
                ["wrong", "incorrect", "not right"]
                    .iter()
                    .any(|suffix| phrase(text, &format!("{prefix} {suffix}")))
            })
        },
        Polarity::Update,
        0.9,
    ),
    // /\bactually,?\s+(it|we|they|the)\b/iu
    (
        "explicit-correction",
        |text| {
            any_at(text, "actually", |text, at| {
                let before_ok = text[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|character| !is_word(character));
                if !before_ok {
                    return false;
                }
                let after = &text[at + "actually".len()..];
                let after = after.strip_prefix(',').unwrap_or(after);
                let trimmed = after.trim_start_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
                trimmed.len() != after.len()
                    && ["it", "we", "they", "the"]
                        .iter()
                        .any(|word| word_bounded_at(trimmed, word))
            })
        },
        Polarity::Update,
        0.85,
    ),
    // /\b(no longer|not any ?more|used to but)\b/iu
    (
        "no-longer",
        |text| {
            phrase(text, "no longer")
                || phrase(text, "not anymore")
                || phrase(text, "not any more")
                || phrase(text, "used to but")
        },
        Polarity::Retract,
        0.85,
    ),
    // /\bi was wrong\b/iu
    (
        "was-wrong",
        |text| phrase(text, "i was wrong"),
        Polarity::Update,
        0.9,
    ),
    // /\b(forget|stop (storing|remembering)|remove) that\b/iu
    (
        "stop-storing",
        |text| {
            phrase(text, "forget that")
                || phrase(text, "stop storing that")
                || phrase(text, "stop remembering that")
                || phrase(text, "remove that")
        },
        Polarity::Retract,
        0.8,
    ),
    // /\bcorrection:/iu
    (
        "correction-word",
        |text| {
            any_at(text, "correction:", |text, at| {
                text[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|character| !is_word(character))
            })
        },
        Polarity::Update,
        0.85,
    ),
];

/// ECMAScript's `\w`: ASCII, even under the `u` flag.
fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// `\bphrase\b` over text that has already been lowercased.
fn phrase(text: &str, phrase_text: &str) -> bool {
    any_at(text, phrase_text, |text, at| {
        let before_ok = text[..at].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = text[at + phrase_text.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_word(c));
        before_ok && after_ok
    })
}

/// A word appearing immediately at the start of `text` (used with the
/// whitespace run the pattern allows).
fn word_bounded_at(text: &str, word: &str) -> bool {
    text.starts_with(word)
        && text[word.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_word(c))
}

/// Every occurrence of `needle`, with its byte offset, that the visitor
/// accepts.
fn any_at(text: &str, needle: &str, visitor: impl Fn(&str, usize) -> bool) -> bool {
    let mut rest = text;
    let mut base = 0usize;
    while let Some(at) = rest.find(needle) {
        let absolute = base + at;
        if visitor(text, absolute) {
            return true;
        }
        base = absolute + needle.len();
        rest = &text[base..];
    }
    false
}

/// `/["“][^"”]{8,}["”]/u`: an opening straight or curly quote, at least eight
/// characters that are neither, and a closing one.
fn quoted_run_of_eight(text: &str) -> bool {
    let characters: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    while index < characters.len() {
        if characters[index] == '"' || characters[index] == '“' {
            let mut length = 0usize;
            let mut cursor = index + 1;
            while cursor < characters.len()
                && characters[cursor] != '"'
                && characters[cursor] != '”'
            {
                length += 1;
                cursor += 1;
            }
            if cursor < characters.len() && length >= 8 {
                return true;
            }
            index = cursor;
        }
        index += 1;
    }
    false
}

/// `text.replace(/^\W+/u, "")`: leading characters that are not ECMAScript
/// word characters — which, under `u`, includes every non-ASCII letter.
fn strip_leading_non_word(text: &str) -> &str {
    let mut start = 0usize;
    for character in text.chars() {
        if is_word(character) {
            break;
        }
        start += character.len_utf8();
    }
    &text[start..]
}

/// The lifecycle fields a patch replaced, so undo can put exactly these back.
/// An object with only the keys the record carried, in the Node key order.
#[must_use]
pub fn correction_snapshot(fm: &MemoryFrontmatter) -> Option<JsonValue> {
    let mut out = JsonValue::Object(Vec::new());
    for key in [
        "status",
        "supersededBy",
        "supersededAt",
        "invalid_at",
        "supersessionCause",
    ] {
        if let Some(value) = fm.get(key) {
            out.object_insert(key, value.clone());
        }
    }
    match out.as_object() {
        Some(&[]) => None,
        _ => Some(out),
    }
}

/// A required successor narrows by key and nothing else: exactly one current
/// candidate must share the replacement's key. No key means no resolution — the
/// score fallback exists for retractions, and an update must not use it.
#[must_use]
pub fn pick_keyed_target<'a>(
    candidates: &'a [CorrectionCandidate],
    replacement: Option<&MemoryFile>,
) -> Option<&'a MemoryFile> {
    let key =
        replacement.and_then(|replacement| supersession_key(&replacement.frontmatter, None))?;
    let keyed: Vec<&CorrectionCandidate> = candidates
        .iter()
        .filter(|candidate| {
            supersession_key(&candidate.file.frontmatter, None).as_deref() == Some(key.as_str())
        })
        .collect();
    match keyed.as_slice() {
        [single] => Some(&single.file),
        _ => None,
    }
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

#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionCandidate {
    pub file: MemoryFile,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CorrectionOutcome {
    Applied {
        superseded_id: String,
        reason: String,
    },
    Refused {
        reason: String,
        candidates: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryStatus};

    fn memory(id: &str, over: &[(&str, JsonValue)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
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

    fn candidate(id: &str, score: f64, over: &[(&str, JsonValue)]) -> CorrectionCandidate {
        CorrectionCandidate {
            file: memory(id, over),
            score,
        }
    }

    #[test]
    fn a_direct_correction_is_detected_with_a_polarity_and_a_confidence() {
        let detected = detect_correction("actually, it moved to Friday");
        let detected = match detected {
            Some(detected) => detected,
            None => panic!("the recorded vector was not detected"),
        };
        assert_eq!(detected.polarity, Polarity::Update);
        assert!(detected.confidence >= 0.75);
        assert_eq!(detected.trigger, "explicit-correction");
        assert_eq!(detected.target_hint, "actually, it moved to Friday");
    }

    #[test]
    fn a_retraction_is_detected_as_such() {
        assert_eq!(
            detect_correction("we no longer use Redis").map(|detected| detected.polarity),
            Some(Polarity::Retract)
        );
        assert_eq!(
            detect_correction("forget that, please").map(|detected| detected.trigger),
            Some("stop-storing".to_owned())
        );
    }

    #[test]
    fn a_hypothetical_corrects_nothing() {
        for text in [
            "if that's wrong we should check",
            "suppose actually, it were different",
            "what if we no longer used Redis",
        ] {
            assert_eq!(detect_correction(text), None, "false positive: {text}");
        }
    }

    #[test]
    fn a_third_party_statement_corrects_nothing() {
        assert_eq!(detect_correction("they said that's wrong"), None);
        assert_eq!(
            detect_correction("according to the runbook we no longer use it"),
            None
        );
    }

    #[test]
    fn a_quoted_correction_corrects_nothing() {
        assert_eq!(
            detect_correction("the ticket says \"that is wrong, it moved\""),
            None
        );
    }

    #[test]
    fn a_self_resolving_statement_corrects_nothing() {
        assert_eq!(detect_correction("never mind, that's wrong anyway"), None);
    }

    #[test]
    fn ordinary_prose_corrects_nothing() {
        for text in [
            "the deploy went fine",
            "we shipped on Tuesday",
            "port 3000 is open",
        ] {
            assert_eq!(detect_correction(text), None, "false positive: {text}");
        }
    }

    #[test]
    fn the_six_signals_carry_their_recorded_triggers_and_confidences() {
        let cases = [
            (
                "that's wrong, it moved",
                "explicit-wrong",
                Polarity::Update,
                0.9,
            ),
            ("thats incorrect", "explicit-wrong", Polarity::Update, 0.9),
            ("that is not right", "explicit-wrong", Polarity::Update, 0.9),
            (
                "actually we moved it",
                "explicit-correction",
                Polarity::Update,
                0.85,
            ),
            (
                "actually, they moved it",
                "explicit-correction",
                Polarity::Update,
                0.85,
            ),
            (
                "i was wrong about the port",
                "was-wrong",
                Polarity::Update,
                0.9,
            ),
            (
                "correction: the port is 4000",
                "correction-word",
                Polarity::Update,
                0.85,
            ),
            (
                "remove that from the store",
                "stop-storing",
                Polarity::Retract,
                0.8,
            ),
            ("not any more", "no-longer", Polarity::Retract, 0.85),
            ("not anymore", "no-longer", Polarity::Retract, 0.85),
            (
                "used to but we do now",
                "no-longer",
                Polarity::Retract,
                0.85,
            ),
        ];
        for (text, trigger, polarity, confidence) in cases {
            let detected = detect_correction(text);
            let detected = match detected {
                Some(detected) => detected,
                None => panic!("not detected: {text}"),
            };
            assert_eq!(detected.trigger, trigger, "{text}");
            assert_eq!(detected.polarity, polarity, "{text}");
            assert_eq!(detected.confidence, confidence, "{text}");
        }
    }

    #[test]
    fn the_first_signal_in_the_recorded_order_wins() {
        // "that's wrong" is explicit-wrong and comes first; the correction
        // word later in the text does not displace it.
        let detected = detect_correction("that's wrong. correction: it is 4000");
        assert_eq!(
            detected.map(|detected| detected.trigger),
            Some("explicit-wrong".to_owned())
        );
        // "correction:" with no word boundary after the colon matches.
        assert!(detect_correction("correction:4000").is_some());
    }

    #[test]
    fn the_hint_strips_leading_punctuation_and_caps_at_120_code_units() {
        let detected = match detect_correction("!!!actually, it moved") {
            Some(detected) => detected,
            None => panic!("the recorded vector was not detected"),
        };
        assert_eq!(detected.target_hint, "actually, it moved");

        let long = format!("correction: {}", "x".repeat(200));
        let detected = match detect_correction(&long) {
            Some(detected) => detected,
            None => panic!("the recorded vector was not detected"),
        };
        assert_eq!(
            crate::js_text::js_length(&detected.target_hint),
            120,
            "the hint is cut to 120 UTF-16 code units"
        );
        assert!(detected.target_hint.starts_with("correction: x"));
    }

    #[test]
    fn an_ascii_word_boundary_is_what_bounds_the_patterns() {
        assert!(detect_correction("that's wrong").is_some());
        // `\b` is ASCII-defined: "élan" is not a word character for the
        // boundary test, so a phrase right after it still starts at a
        // boundary, exactly as V8's regex engine reads it.
        assert!(detect_correction("élan. that's wrong").is_some());
        // A phrase glued to a word character does not match.
        assert_eq!(detect_correction("locorrection: x"), None);
        assert_eq!(detect_correction("theremind me"), None);
    }

    #[test]
    fn a_quote_needs_eight_characters_between_the_marks() {
        assert_eq!(detect_correction("said \"short\" and no more"), None);
        // Eight characters between the quotes trips the reject.
        assert_eq!(
            detect_correction("said \"eightchr\" then, correction: x"),
            None
        );
        assert!(detect_correction("correction: fine").is_some());
    }

    #[test]
    fn the_snapshot_carries_only_the_lifecycle_keys_the_record_had() {
        let mut plain = memory("m", &[]);
        assert_eq!(correction_snapshot(&plain.frontmatter), None);

        plain.frontmatter.set("status", "superseded");
        let snapshot = match correction_snapshot(&plain.frontmatter) {
            Some(snapshot) => snapshot,
            None => panic!("the snapshot is missing"),
        };
        assert_eq!(snapshot.to_json_string(), "{\"status\":\"superseded\"}");

        plain.frontmatter.set("supersededBy", "mem-2");
        plain
            .frontmatter
            .set("supersededAt", "2026-06-01T00:00:00.000Z");
        plain
            .frontmatter
            .set("invalid_at", "2026-06-01T00:00:00.000Z");
        plain.frontmatter.set("supersessionCause", "direct");
        assert_eq!(
            correction_snapshot(&plain.frontmatter).map(|snapshot| snapshot.to_json_string()),
            Some(
                "{\"status\":\"superseded\",\"supersededBy\":\"mem-2\",\"supersededAt\":\"2026-06-01T00:00:00.000Z\",\"invalid_at\":\"2026-06-01T00:00:00.000Z\",\"supersessionCause\":\"direct\"}"
                    .to_owned()
            )
        );
        assert_eq!(plain.frontmatter.status(), Some(MemoryStatus::Superseded));
    }

    fn keyed(id: &str, score: f64, field: &str) -> CorrectionCandidate {
        candidate(
            id,
            score,
            &[
                ("entityRef", "svc".into()),
                (
                    "structuredAttributes",
                    JsonValue::from_json_str(&format!("{{\"field\":\"{field}\"}}"))
                        .unwrap_or(JsonValue::Null),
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
                    JsonValue::from_json_str("{\"field\":\"port\"}").unwrap_or(JsonValue::Null),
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

    #[test]
    fn a_required_successor_never_falls_back_to_the_top_score() {
        let candidates = vec![candidate("a", 1.0, &[]), candidate("b", 0.2, &[])];
        assert_eq!(
            pick_keyed_target(&candidates, None),
            None,
            "no key means no resolution"
        );
        let replacement = memory("mem-new", &[]);
        assert_eq!(pick_keyed_target(&candidates, Some(&replacement)), None);
        let keyed_replacement = memory(
            "mem-new",
            &[
                ("entityRef", "svc".into()),
                (
                    "structuredAttributes",
                    JsonValue::from_json_str("{\"field\":\"port\"}").unwrap_or(JsonValue::Null),
                ),
            ],
        );
        let matches = vec![keyed("a", 0.1, "port")];
        assert_eq!(
            pick_keyed_target(&matches, Some(&keyed_replacement))
                .and_then(|file| file.frontmatter.id()),
            Some("a")
        );
    }
}
