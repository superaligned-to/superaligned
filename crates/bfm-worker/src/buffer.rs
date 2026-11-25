//! The turn buffer: one observe call per turn; the caller never manages
//! extraction state. Flush fires on signal, turn count or elapsed time, all
//! decided here.
//!
//! Every buffer is keyed. A default-key fallback cleared the wrong
//! buffer on success, and a fingerprint over turn text alone let one session
//! suppress another's extraction, so the key participates in both — the
//! fingerprint hashes `"{key} {body}"`, and `should_queue`/`take` share the
//! `seen` set.
//!
//! The clock is injected (`now` returning epoch milliseconds), because the
//! timeout trigger is a tested boundary rather than a wall-clock accident.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use bfm_service::config::ingest::{BUFFER_MAX_MINUTES, BUFFER_MAX_TURNS, EXTRACTION_MIN_CHARS};
use bfm_service::service::IngestPolicy;

use crate::signal::{SignalLevel, SignalWords, scan_signals};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferError {
    message: String,
}

impl BufferError {
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for BufferError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for BufferError {}

/// Who said it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub role: Role,
    pub content: String,
    pub at: String,
    /// The submitting token, when the caller knew one. Turns from several
    /// tokens can share one keyed buffer, so attribution travels on the turn
    /// rather than being read from whoever happens to flush.
    pub token_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerDecision {
    ExtractNow,
    KeepBuffering,
}

/// Which rule decided. `KeepBuffering` alone cannot tell a turn too short to
/// extract from one waiting on its neighbours, and the caller has no way to
/// recover the difference without restating the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddReason {
    BelowMinChars,
    Held,
    Triggered,
}

/// Handed to every `add` rather than to the constructor: the policy is
/// runtime-editable and the buffer outlives any one edit.
#[derive(Clone, Debug)]
pub struct BufferPolicy {
    pub buffer_max_turns: u32,
    pub buffer_max_minutes: f64,
    pub extraction_min_chars: f64,
    /// `undefined` in Node means the built-in lists.
    pub signal_words: Option<SignalWords>,
}

impl BufferPolicy {
    #[must_use]
    pub fn from_ingest(policy: &IngestPolicy) -> Self {
        Self {
            buffer_max_turns: BUFFER_MAX_TURNS,
            buffer_max_minutes: BUFFER_MAX_MINUTES,
            extraction_min_chars: EXTRACTION_MIN_CHARS,
            signal_words: policy.signal_words.as_ref().map(SignalWords::from_json),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddResult {
    pub decision: TriggerDecision,
    pub reason: AddReason,
    pub level: SignalLevel,
    pub buffered: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BufferEntry {
    pub turns: Vec<Turn>,
    pub observation_ids: Vec<String>,
    pub opened_at_ms: f64,
}

#[must_use]
pub fn normalize(text: &str) -> String {
    let trimmed = text.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut in_run = false;
    for character in trimmed.chars() {
        if character.is_whitespace() {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            in_run = false;
            out.push(character);
        }
    }
    out.to_lowercase()
}

/// `fingerprint`: SHA-256 over `"{key} {body}"`, body one `role:normalized`
/// line per turn. The key is inside the hash: two sessions saying the same
/// thing must both extract, and a success must clear the buffer it read.
#[must_use]
pub fn fingerprint(key: &str, turns: &[Turn]) -> String {
    let body: Vec<String> = turns
        .iter()
        .map(|turn| format!("{}:{}", turn.role.as_str(), normalize(&turn.content)))
        .collect();
    let digest = Sha256::digest(format!("{key} {}", body.join("\n")).as_bytes());
    const HEX: [u8; 16] = *b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

pub struct TurnBuffer {
    entries: BTreeMap<String, BufferEntry>,
    seen: BTreeSet<String>,
    now: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl TurnBuffer {
    #[must_use]
    pub fn new(now: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            entries: BTreeMap::new(),
            seen: BTreeSet::new(),
            now: Box::new(now),
        }
    }

    #[must_use]
    pub fn snapshot(&self, key: &str) -> Option<BufferEntry> {
        self.entries.get(key).cloned()
    }

    pub fn restore(&mut self, key: &str, entry: Option<BufferEntry>) {
        self.entries.remove(key);
        if let Some(entry) = entry {
            self.entries.insert(key.to_owned(), entry);
        }
    }

    pub fn add(
        &mut self,
        key: &str,
        turn: Turn,
        policy: &BufferPolicy,
        observation_id: Option<&str>,
    ) -> Result<AddResult, BufferError> {
        if key.trim().is_empty() {
            return Err(BufferError {
                message: "a buffer key is required".to_owned(),
            });
        }
        let now = (self.now)();
        let words = policy
            .signal_words
            .clone()
            .unwrap_or_else(SignalWords::builtin);
        // Node pushes the turn, then scans it; scanning first is the same
        // value and keeps the borrow checker out of the way.
        let scan = scan_signals(&turn.content, &words);
        let entry = self
            .entries
            .entry(key.to_owned())
            .or_insert_with(|| BufferEntry {
                turns: Vec::new(),
                observation_ids: Vec::new(),
                opened_at_ms: now,
            });
        entry.turns.push(turn);
        if let Some(id) = observation_id {
            entry.observation_ids.push(id.to_owned());
        }
        let chars: f64 = entry
            .turns
            .iter()
            .map(|turn| turn.content.trim().chars().count() as f64)
            .sum();
        let elapsed_min = (now - entry.opened_at_ms) / 60_000.0;

        let mut decision = TriggerDecision::KeepBuffering;
        let mut reason = AddReason::BelowMinChars;
        if chars >= policy.extraction_min_chars {
            reason = AddReason::Held;
            let triggered = scan.level == SignalLevel::High
                || entry.turns.len() as f64 >= f64::from(policy.buffer_max_turns)
                || elapsed_min >= policy.buffer_max_minutes;
            if triggered {
                decision = TriggerDecision::ExtractNow;
                reason = AddReason::Triggered;
            }
        }
        Ok(AddResult {
            decision,
            reason,
            level: scan.level,
            buffered: entry.turns.len(),
        })
    }

    #[must_use]
    pub fn peek(&self, key: &str) -> &[Turn] {
        self.entries
            .get(key)
            .map(|entry| entry.turns.as_slice())
            .unwrap_or(&[])
    }

    /// One batch drains turns from several observations; all of them are its.
    #[must_use]
    pub fn observation_ids(&self, key: &str) -> &[String] {
        self.entries
            .get(key)
            .map(|entry| entry.observation_ids.as_slice())
            .unwrap_or(&[])
    }

    /// `[...keys()].sort()` — UTF-16 code-unit order, which is what JS's
    /// default string sort compares.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.entries.keys().cloned().collect();
        keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        keys
    }

    /// An explicit flush bypasses the dedupe check. A prior attempt that
    /// failed after fingerprinting leaves the buffer intact, and suppressing
    /// the retry would strand those turns permanently.
    #[must_use]
    pub fn should_queue(&self, key: &str, explicit: bool) -> bool {
        let turns = self.peek(key);
        if turns.is_empty() {
            return false;
        }
        if explicit {
            return true;
        }
        !self.seen.contains(&fingerprint(key, turns))
    }

    /// Drains the keyed buffer and records its fingerprint.
    pub fn take(&mut self, key: &str) -> Vec<Turn> {
        let Some(entry) = self.entries.get(key) else {
            return Vec::new();
        };
        if entry.turns.is_empty() {
            return Vec::new();
        }
        self.seen.insert(fingerprint(key, &entry.turns));
        match self.entries.remove(key) {
            Some(entry) => entry.turns,
            None => Vec::new(),
        }
    }

    /// Drops the first `n` turns, the batch an extraction consumed, and records
    /// their fingerprint. Turns appended since stay buffered in order.
    pub fn consume(&mut self, key: &str, n: usize) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let n = n.min(entry.turns.len());
        if n == 0 {
            return;
        }
        self.seen.insert(fingerprint(key, &entry.turns[..n]));
        entry.turns.drain(..n);
        entry
            .observation_ids
            .drain(..n.min(entry.observation_ids.len()));
        if entry.turns.is_empty() {
            self.entries.remove(key);
        }
    }

    /// Drops the turn one observation added, so a client retry after a failed
    /// extraction does not buffer it twice.
    pub fn discard(&mut self, key: &str, observation_id: &str) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let Some(i) = entry
            .observation_ids
            .iter()
            .position(|id| id == observation_id)
        else {
            return;
        };
        entry.observation_ids.remove(i);
        if i < entry.turns.len() {
            entry.turns.remove(i);
        }
        if entry.turns.is_empty() {
            self.entries.remove(key);
        }
    }

    /// Returns turns without draining, so a failed extraction can be retried.
    #[must_use]
    pub fn borrow(&self, key: &str) -> Vec<Turn> {
        self.peek(key).to_vec()
    }

    #[must_use]
    pub fn size(&self, key: &str) -> usize {
        self.peek(key).len()
    }

    pub fn clear(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(max_turns: u32, max_minutes: f64, min_chars: f64) -> BufferPolicy {
        BufferPolicy {
            buffer_max_turns: max_turns,
            buffer_max_minutes: max_minutes,
            extraction_min_chars: min_chars,
            signal_words: None,
        }
    }

    fn turn(role: Role, content: &str) -> Turn {
        Turn {
            role,
            content: content.to_owned(),
            at: "2026-03-01T00:00:00.000Z".to_owned(),
            token_id: None,
        }
    }

    #[test]
    fn a_blank_key_is_refused() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let error = buffer
            .add("  ", turn(Role::User, "hi"), &policy(8, 15.0, 80.0), None)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message(), "a buffer key is required");
    }

    #[test]
    fn below_the_character_floor_nothing_is_extracted() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let result = buffer
            .add("k", turn(Role::User, "hello"), &policy(8, 15.0, 80.0), None)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.decision, TriggerDecision::KeepBuffering);
        assert_eq!(result.reason, AddReason::BelowMinChars);
        assert_eq!(result.level, SignalLevel::None);
        assert_eq!(result.buffered, 1);
    }

    #[test]
    fn a_high_signal_turn_triggers_once_past_the_floor() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let long = "x".repeat(80);
        let result = buffer
            .add(
                "k",
                turn(Role::User, &format!("{long} i will ship it")),
                &policy(8, 15.0, 80.0),
                None,
            )
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.decision, TriggerDecision::ExtractNow);
        assert_eq!(result.reason, AddReason::Triggered);
        assert_eq!(result.level, SignalLevel::High);
    }

    #[test]
    fn turn_count_and_elapsed_minutes_are_the_other_triggers() {
        let mut clock = 0.0;
        let mut buffer = TurnBuffer::new(move || clock);
        let muted = "x".repeat(40);
        let p = policy(2, 15.0, 80.0);
        let first = buffer
            .add("k", turn(Role::User, &muted), &p, None)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(first.decision, TriggerDecision::KeepBuffering);
        assert_eq!(first.reason, AddReason::BelowMinChars);
        // Two muted turns reach the floor and the turn cap in one step.
        let second = buffer
            .add("k", turn(Role::User, &muted), &p, None)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(second.decision, TriggerDecision::ExtractNow);
        assert_eq!(second.reason, AddReason::Triggered);
        assert_eq!(second.level, SignalLevel::None);

        clock = 900_000.0; // 15 minutes
        let mut buffer = TurnBuffer::new(move || clock);
        let mut p = policy(8, 15.0, 80.0);
        p.extraction_min_chars = 10.0;
        let held = buffer
            .add("k", turn(Role::User, "aaaaaaaaaa"), &p, None)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(held.reason, AddReason::Held);
        assert_eq!(held.decision, TriggerDecision::KeepBuffering);
    }

    #[test]
    fn fingerprints_are_keyed_and_normalized() {
        let turns = vec![turn(Role::User, "Hello   World\n\n")];
        let one = fingerprint("a", &turns);
        let two = fingerprint("b", &turns);
        assert_ne!(one, two, "the key participates in the hash");
        assert_eq!(
            fingerprint("a", &[turn(Role::User, " hello world ")]),
            one,
            "trim, whitespace collapse and lowercase"
        );
        assert_eq!(one.len(), 64);
    }

    #[test]
    fn dedupe_suppression_and_explicit_flush() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let p = policy(8, 15.0, 10.0);
        buffer
            .add(
                "k",
                turn(Role::User, "a turn worth extracting"),
                &p,
                Some("o1"),
            )
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(buffer.should_queue("k", false));
        let drained = buffer.take("k");
        assert_eq!(drained.len(), 1);
        assert_eq!(buffer.size("k"), 0);
        assert!(
            !buffer.should_queue("k", false),
            "drained, nothing to queue"
        );

        // Restored turns with the same content are suppressed unless explicit.
        buffer.restore(
            "k",
            Some(BufferEntry {
                turns: drained.clone(),
                observation_ids: vec!["o1".to_owned()],
                opened_at_ms: 0.0,
            }),
        );
        assert!(!buffer.should_queue("k", false));
        assert!(buffer.should_queue("k", true));
        let borrowed = buffer.borrow("k");
        assert_eq!(borrowed.len(), 1);
        assert_eq!(buffer.size("k"), 1, "borrow does not drain");
        buffer.clear("k");
        assert_eq!(buffer.size("k"), 0);
    }

    #[test]
    fn observation_ids_travel_with_the_keyed_buffer() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let p = policy(8, 15.0, 10.0);
        buffer
            .add("k", turn(Role::User, "one turn here"), &p, Some("o1"))
            .unwrap_or_else(|error| panic!("{error}"));
        buffer
            .add("k", turn(Role::Assistant, "another turn"), &p, Some("o2"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            buffer.observation_ids("k"),
            ["o1".to_owned(), "o2".to_owned()]
        );
    }

    #[test]
    fn keys_sort_in_utf16_order() {
        let mut buffer = TurnBuffer::new(|| 0.0);
        let p = policy(8, 15.0, 10.0);
        for key in ["b", "\u{10000}", "a"] {
            buffer
                .add(key, turn(Role::User, "content here"), &p, None)
                .unwrap_or_else(|error| panic!("{error}"));
        }
        assert_eq!(buffer.keys(), vec!["a", "b", "\u{10000}"]);
    }
}
