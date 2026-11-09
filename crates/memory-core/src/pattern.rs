//! A small ECMAScript-flavoured matcher for operator-supplied patterns.
//!
//! The settings write path compiles `never_store_patterns` and `signal_words`
//! (Node's `CompiledSignalWords` / `neverStoreRule`), and the write path shares
//! the same matcher for `scanSignals` and `screenContent`. The workspace carries
//! no regex engine, and adding one would exceed the crate size budget, so the
//! matcher is here.
//!
//! The supported grammar is the one the shipped patterns use plus the common
//! things an operator writes:
//!
//! - literals, `.`, `^`, `$`, `\b`, `\B`;
//! - character classes `[...]`, `[^...]`, ranges, with `\w \W \d \D \s \S`;
//! - groups `(...)` and `(?:...)`, alternation `|`;
//! - quantifiers `* + ? {n} {n,} {n,m}`, greedy or lazy (`?` suffix);
//! - escapes: the punctuation set, `\n \r \t \f \v \0`, `\uXXXX`, `\u{…}`.
//!
//! What it deliberately does not implement: lookaround, backreferences,
//! named groups, unicode property escapes (`\p{…}`), inline flag groups and
//! character-class set operations (`&&`, `--`). Node's engine accepts those,
//! so a store that carries such a pattern is accepted by the Node engine and
//! refused by this one. That difference is intentional: `never_store_patterns`
//! and `signal_words` are operator-edited strings, and silently ignoring a rule
//! is the one failure this module exists to prevent.
//!
//! Matching is case-insensitive when asked (the `iu` flags of the Node call
//! sites) with simple case folding — the same approximation JS applies to
//! `\w`'s folding pairs (Kelvin sign, long s) is handled explicitly.
//!
//! Error messages keep Node's shape (`Invalid regular expression: /…/iu:
//! Unterminated group`), because the settings tests assert those strings
//! verbatim.

use std::fmt;

use crate::js_text::is_js_whitespace;

/// The flags a Node call site uses. Every shipped call site compiles with the
/// `u` flag; `i` is on for signal words and never-store rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flags {
    pub ignore_case: bool,
}

impl Flags {
    /// `new RegExp(source, "iu")`.
    #[must_use]
    pub fn iu() -> Self {
        Self { ignore_case: true }
    }

    /// `new RegExp(source, "u")`.
    #[must_use]
    pub fn u() -> Self {
        Self { ignore_case: false }
    }
}

/// A compile failure, carrying the exact message Node's engine would produce
/// for its shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError {
    /// The source string, as it appeared in the `new RegExp(source, …)` call.
    pub source: String,
    /// The engine's own detail (`Unterminated group`, …).
    pub detail: String,
}

impl PatternError {
    /// `Invalid regular expression: /{source}/iu: {detail}` — Node's message
    /// with the flags Node was called with. The caller passes the flags'
    /// rendering (`"iu"` here, because every ported call site uses `iu`).
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "Invalid regular expression: /{}/iu: {}",
            self.source, self.detail
        )
    }
}

impl fmt::Display for PatternError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PatternError {}

/// A compiled pattern. Matching is unanchored search, like `RegExp.test`.
#[derive(Clone, Debug)]
pub struct Pattern {
    flags: Flags,
    alternatives: Vec<Vec<Node>>,
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    AnyChar,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Word,
    NotWord,
    Digit,
    NotDigit,
    Space,
    NotSpace,
    WordBoundary(bool),
    TextStart,
    TextEnd,
    Group(Vec<Vec<Node>>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        lazy: bool,
    },
}

#[derive(Clone, Debug)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Word,
    Digit,
    Space,
}

/// The fields of one `Repeat` node, bundled so the matcher's argument list
/// stays inside the lint budget.
#[derive(Clone, Copy)]
struct Repeat<'a> {
    node: &'a Node,
    min: u32,
    max: Option<u32>,
    lazy: bool,
}

/// How many matcher steps one `test` may take before it gives up and reports
/// no match. Operator patterns are short by construction (`SIGNAL_WORD_LEN_MAX`,
/// `NEVER_STORE_PATTERN_MAX`), and the default lists are a few words; a
/// catastrophic backtracking pattern is therefore a hand-written store file,
/// and refusing to hang is worth more than matching it. Node's engine has its
/// own fallback for the same reason; this is that idea, with a smaller budget.
const STEP_BUDGET: u32 = 250_000;

impl Pattern {
    /// Compile `source`. `Flags::iu()` for the signal and never-store call
    /// sites; the credential shapes compile with `Flags::u()`.
    pub fn compile(source: &str, flags: Flags) -> Result<Self, PatternError> {
        let mut parser = Parser {
            chars: source.chars().collect(),
            position: 0,
            source: source.to_owned(),
        };
        let alternatives = parser.parse_alternation()?;
        if parser.position < parser.chars.len() {
            // parse_alternation stops at an unmatched `)`.
            return Err(PatternError {
                source: source.to_owned(),
                detail: "Unmatched ')'".to_owned(),
            });
        }
        Ok(Self {
            flags,
            alternatives,
        })
    }

    /// `RegExp.prototype.test`: does the pattern match anywhere in `text`?
    #[must_use]
    pub fn test(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// The first match's text, mirroring `RegExp.prototype.exec`'s `m[0]`.
    #[must_use]
    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        self.find_from(text, 0)
    }

    /// `RegExp.prototype.exec` with `lastIndex = start` (character index): the
    /// next match at or after `start`. The global replace in
    /// `memory_service::log_scrub::scrub_text` uses this scan via
    /// [`Pattern::find_in_chars`].
    #[must_use]
    pub fn find_from(&self, text: &str, start: usize) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        self.find_in_chars(&chars, start)
    }

    /// [`Pattern::find_from`] over a pre-collected char slice.
    #[must_use]
    pub fn find_in_chars(&self, chars: &[char], start: usize) -> Option<(usize, usize)> {
        if start > chars.len() {
            return None;
        }
        let mut budget = STEP_BUDGET;
        for position in start..=chars.len() {
            let ends = self.seq_ends(&self.alternatives, chars, position, &mut budget);
            if let Some(end) = ends.first() {
                return Some((position, *end));
            }
            if budget == 0 {
                return None;
            }
        }
        None
    }

    fn seq_ends(
        &self,
        alternatives: &[Vec<Node>],
        text: &[char],
        start: usize,
        budget: &mut u32,
    ) -> Vec<usize> {
        let mut all = Vec::new();
        for sequence in alternatives {
            all.extend(self.sequence_ends(sequence, text, start, budget));
            if *budget == 0 {
                break;
            }
        }
        all
    }

    fn sequence_ends(
        &self,
        sequence: &[Node],
        text: &[char],
        start: usize,
        budget: &mut u32,
    ) -> Vec<usize> {
        let mut positions = vec![start];
        for node in sequence {
            let mut next: Vec<usize> = Vec::new();
            for position in &positions {
                for end in self.node_ends(node, text, *position, budget) {
                    if !next.contains(&end) {
                        next.push(end);
                    }
                }
                if *budget == 0 {
                    break;
                }
            }
            positions = next;
            if positions.is_empty() {
                break;
            }
        }
        positions
    }

    fn node_ends(
        &self,
        node: &Node,
        text: &[char],
        position: usize,
        budget: &mut u32,
    ) -> Vec<usize> {
        if *budget == 0 {
            return Vec::new();
        }
        *budget -= 1;
        match node {
            Node::Char(expected) => text
                .get(position)
                .filter(|actual| self.char_equals(**actual, *expected))
                .map(|_| vec![position + 1])
                .unwrap_or_default(),
            Node::AnyChar => text
                .get(position)
                .filter(|actual| !is_line_terminator(**actual))
                .map(|_| vec![position + 1])
                .unwrap_or_default(),
            Node::Class { negated, items } => match text.get(position) {
                Some(actual) => {
                    let inside = items.iter().any(|item| self.class_matches(*actual, item));
                    if inside != *negated {
                        vec![position + 1]
                    } else {
                        Vec::new()
                    }
                }
                None => Vec::new(),
            },
            Node::Word => self.predicate(text, position, is_word_char),
            Node::NotWord => self.predicate(text, position, |c| !is_word_char(c)),
            Node::Digit => self.predicate(text, position, |c| c.is_ascii_digit()),
            Node::NotDigit => self.predicate(text, position, |c| !c.is_ascii_digit()),
            Node::Space => self.predicate(text, position, is_js_whitespace),
            Node::NotSpace => self.predicate(text, position, |c| !is_js_whitespace(c)),
            Node::WordBoundary(want) => {
                let before = position
                    .checked_sub(1)
                    .and_then(|at| text.get(at))
                    .is_some_and(|c| self.is_word_char(*c));
                let after = text.get(position).is_some_and(|c| self.is_word_char(*c));
                if (before != after) == *want {
                    vec![position]
                } else {
                    Vec::new()
                }
            }
            Node::TextStart => {
                if position == 0 {
                    vec![position]
                } else {
                    Vec::new()
                }
            }
            Node::TextEnd => {
                if position == text.len() {
                    vec![position]
                } else {
                    Vec::new()
                }
            }
            Node::Group(alternatives) => self.seq_ends(alternatives, text, position, budget),
            Node::Repeat {
                node,
                min,
                max,
                lazy,
            } => self.repeat_ends(
                Repeat {
                    node,
                    min: *min,
                    max: *max,
                    lazy: *lazy,
                },
                text,
                position,
                budget,
            ),
        }
    }

    fn predicate<F: Fn(char) -> bool>(
        &self,
        text: &[char],
        position: usize,
        predicate: F,
    ) -> Vec<usize> {
        match text.get(position) {
            Some(character) if predicate(*character) => vec![position + 1],
            _ => Vec::new(),
        }
    }

    /// Greedy repetition: try the longest run first, then shorter ones down to
    /// `min`. Lazy flips the order. `max: None` means unbounded, bounded by the
    /// text itself and by the frontier stabilizing (an empty-matching body).
    fn repeat_ends(
        &self,
        repeat: Repeat<'_>,
        text: &[char],
        start: usize,
        budget: &mut u32,
    ) -> Vec<usize> {
        let Repeat {
            node,
            min,
            max,
            lazy,
        } = repeat;
        let mut frontier: Vec<usize> = vec![start];
        let mut level: Vec<Vec<usize>> = vec![frontier.clone()];
        let limit = max.unwrap_or(u32::MAX);
        while (level.len() as u32 - 1) < limit && *budget > 0 {
            let mut next: Vec<usize> = Vec::new();
            for position in &frontier {
                for end in self.node_ends(node, text, *position, budget) {
                    if !next.contains(&end) {
                        next.push(end);
                    }
                }
            }
            if next.is_empty() || next == frontier {
                break;
            }
            frontier = next;
            level.push(frontier.clone());
        }
        let mut out: Vec<usize> = Vec::new();
        let order: Vec<usize> = if lazy {
            (0..level.len()).collect()
        } else {
            (0..level.len()).rev().collect()
        };
        for index in order {
            if (index as u32) < min {
                continue;
            }
            for end in &level[index] {
                if !out.contains(end) {
                    out.push(*end);
                }
            }
        }
        out
    }

    fn char_equals(&self, actual: char, expected: char) -> bool {
        if actual == expected {
            return true;
        }
        if !self.flags.ignore_case {
            return false;
        }
        fold(actual) == fold(expected)
    }

    fn class_matches(&self, actual: char, item: &ClassItem) -> bool {
        match item {
            ClassItem::Char(expected) => self.char_equals(actual, *expected),
            ClassItem::Range(low, high) => {
                if !self.flags.ignore_case {
                    return *low <= actual && actual <= *high;
                }
                let folded = fold(actual);
                let folded_low = fold(*low);
                let folded_high = fold(*high);
                (folded_low <= folded && folded <= folded_high)
                    || (*low <= actual && actual <= *high)
                    || (*low <= folded && folded <= *high)
            }
            ClassItem::Word => self.is_word_char(actual),
            ClassItem::Digit => actual.is_ascii_digit(),
            ClassItem::Space => is_js_whitespace(actual),
        }
    }

    /// `\w` under `iu`: ASCII word characters plus the two canonical folding
    /// pairs the Unicode `i` flag adds (U+212A KELVIN SIGN for k, U+017F LATIN
    /// SMALL LETTER LONG S for s).
    fn is_word_char(&self, character: char) -> bool {
        if is_word_char(character) {
            return true;
        }
        self.flags.ignore_case && matches!(character, '\u{212a}' | '\u{017f}')
    }
}

fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Simple case folding: one character to one lowercase character where that
/// exists, plus the two canonical folding pairs Unicode adds on top of
/// lowercasing (U+017F LATIN SMALL LETTER LONG S folds to s, U+212A KELVIN
/// SIGN folds to k — JS's `iu` flag matches both).
fn fold(character: char) -> char {
    match character {
        '\u{017f}' => 's',
        '\u{212a}' => 'k',
        other => {
            let mut lower = other.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(single), None) => single,
                _ => other,
            }
        }
    }
}

struct Parser {
    chars: Vec<char>,
    position: usize,
    source: String,
}

impl Parser {
    fn error(&self, detail: impl Into<String>) -> PatternError {
        PatternError {
            source: self.source.clone(),
            detail: detail.into(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek();
        if character.is_some() {
            self.position += 1;
        }
        character
    }

    fn parse_alternation(&mut self) -> Result<Vec<Vec<Node>>, PatternError> {
        let mut alternatives = vec![self.parse_sequence()?];
        while self.peek() == Some('|') {
            self.position += 1;
            alternatives.push(self.parse_sequence()?);
        }
        Ok(alternatives)
    }

    fn parse_sequence(&mut self) -> Result<Vec<Node>, PatternError> {
        let mut nodes = Vec::new();
        while let Some(character) = self.peek() {
            if character == '|' || character == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            nodes.push(self.parse_quantifier(atom)?);
        }
        Ok(nodes)
    }

    fn parse_atom(&mut self) -> Result<Node, PatternError> {
        let character = self.bump().unwrap_or(' ');
        match character {
            '(' => {
                let capturing = self.peek() == Some('?');
                if capturing {
                    self.position += 1;
                    match self.bump() {
                        Some(':') => {}
                        Some(other) => {
                            return Err(
                                self.error(format!("Invalid group: (?{other} is not supported"))
                            );
                        }
                        None => return Err(self.error("Unterminated group")),
                    }
                }
                let alternatives = self.parse_alternation()?;
                if self.bump() != Some(')') {
                    return Err(self.error("Unterminated group"));
                }
                Ok(Node::Group(alternatives))
            }
            '[' => self.parse_class(),
            '.' => Ok(Node::AnyChar),
            '^' => Ok(Node::TextStart),
            '$' => Ok(Node::TextEnd),
            '\\' => self.parse_escape(false),
            '*' | '+' | '?' => Err(self.error("Nothing to repeat")),
            // A `{` that is not a quantifier is a literal in JS only when it
            // cannot be parsed as one; this port refuses rather than guesses.
            '{' => Err(self.error("Invalid quantifier")),
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_quantifier(&mut self, atom: Node) -> Result<Node, PatternError> {
        let Some(character) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match character {
            '*' => {
                self.position += 1;
                (0, None)
            }
            '+' => {
                self.position += 1;
                (1, None)
            }
            '?' => {
                self.position += 1;
                (0, Some(1))
            }
            '{' => {
                let saved = self.position;
                self.position += 1;
                match self.parse_range()? {
                    Some(range) => range,
                    None => {
                        self.position = saved;
                        return Ok(atom);
                    }
                }
            }
            _ => return Ok(atom),
        };
        let lazy = self.peek() == Some('?');
        if lazy {
            self.position += 1;
        }
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            lazy,
        })
    }

    /// Parses `n}`, `n,}` or `n,m}` after a consumed `{`. `None` means the
    /// braces do not form a quantifier and are read as literal text (which the
    /// atom parser then refuses, keeping every accepted pattern unambiguous).
    fn parse_range(&mut self) -> Result<Option<(u32, Option<u32>)>, PatternError> {
        let mut low_text = String::new();
        while let Some(character) = self.peek() {
            if character.is_ascii_digit() {
                low_text.push(character);
                self.position += 1;
            } else {
                break;
            }
        }
        if low_text.is_empty() {
            return Ok(None);
        }
        let Some(low) = low_text.parse::<u32>().ok() else {
            return Ok(None);
        };
        match self.bump() {
            Some('}') => Ok(Some((low, Some(low)))),
            Some(',') => {
                let mut high_text = String::new();
                while let Some(character) = self.peek() {
                    if character.is_ascii_digit() {
                        high_text.push(character);
                        self.position += 1;
                    } else {
                        break;
                    }
                }
                if self.bump() != Some('}') {
                    return Ok(None);
                }
                if high_text.is_empty() {
                    Ok(Some((low, None)))
                } else {
                    let Some(high) = high_text.parse::<u32>().ok() else {
                        return Ok(None);
                    };
                    if high < low {
                        return Err(self.error("numbers out of order in {} quantifier"));
                    }
                    Ok(Some((low, Some(high))))
                }
            }
            _ => Ok(None),
        }
    }

    fn parse_class(&mut self) -> Result<Node, PatternError> {
        let negated = self.peek() == Some('^');
        if negated {
            self.position += 1;
        }
        let mut items = Vec::new();
        loop {
            match self.bump() {
                None => return Err(self.error("Unterminated character class")),
                Some(']') if !items.is_empty() => break,
                Some(']') => {
                    // `[]` is an empty class in JS (matches nothing) only when
                    // not the first character; a leading `]` is a literal.
                    items.push(ClassItem::Char(']'));
                }
                Some(character) => {
                    let low = self.class_atom(character)?;
                    if self.peek() == Some('-') && self.chars.get(self.position + 1) != Some(&']') {
                        self.position += 1;
                        let next = self.bump().unwrap_or(' ');
                        let high = self.class_atom(next)?;
                        match (low, high) {
                            (ClassAtom::Char(low), ClassAtom::Char(high)) => {
                                if low > high {
                                    return Err(self.error("Range out of order in character class"));
                                }
                                items.push(ClassItem::Range(low, high));
                            }
                            _ => {
                                // `\w-x` and friends: JS treats the `-` as a
                                // literal; refusing is clearer than guessing.
                                return Err(self.error(
                                    "Invalid range in character class: a shorthand cannot end a range",
                                ));
                            }
                        }
                    } else {
                        items.push(low.into_class_item());
                    }
                }
            }
        }
        Ok(Node::Class { negated, items })
    }

    fn class_atom(&mut self, character: char) -> Result<ClassAtom, PatternError> {
        if character != '\\' {
            return Ok(ClassAtom::Char(character));
        }
        let escaped = self.bump().unwrap_or(' ');
        match escaped {
            'w' => Ok(ClassAtom::Shorthand(ClassItemShell::Word)),
            'd' => Ok(ClassAtom::Shorthand(ClassItemShell::Digit)),
            's' => Ok(ClassAtom::Shorthand(ClassItemShell::Space)),
            _ => Ok(ClassAtom::Char(escaped_char(escaped))),
        }
    }

    /// An escape outside a character class.
    fn parse_escape(&mut self, _in_class: bool) -> Result<Node, PatternError> {
        let escaped = self.bump().unwrap_or(' ');
        Ok(match escaped {
            'w' => Node::Word,
            'W' => Node::NotWord,
            'd' => Node::Digit,
            'D' => Node::NotDigit,
            's' => Node::Space,
            'S' => Node::NotSpace,
            'b' => Node::WordBoundary(true),
            'B' => Node::WordBoundary(false),
            'u' => {
                let character = self.parse_unicode_escape()?;
                Node::Char(character)
            }
            'p' | 'P' | 'k' | 'q' => {
                return Err(self.error(format!("Unsupported escape: \\{escaped}")));
            }
            // Backreferences are not in the supported subset.
            '1'..='9' => {
                return Err(self.error(format!("Invalid escape: \\{escaped}")));
            }
            other => Node::Char(escaped_char(other)),
        })
    }

    fn parse_unicode_escape(&mut self) -> Result<char, PatternError> {
        if self.peek() == Some('{') {
            self.position += 1;
            let mut hex = String::new();
            while let Some(character) = self.peek() {
                if character == '}' {
                    break;
                }
                hex.push(character);
                self.position += 1;
            }
            if self.bump() != Some('}') {
                return Err(self.error("Invalid Unicode escape"));
            }
            return u32::from_str_radix(&hex, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| self.error("Invalid Unicode escape"));
        }
        let mut hex = String::new();
        for _ in 0..4 {
            match self.bump() {
                Some(character) if character.is_ascii_hexdigit() => hex.push(character),
                _ => return Err(self.error("Invalid Unicode escape")),
            }
        }
        u32::from_str_radix(&hex, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| self.error("Invalid Unicode escape"))
    }
}

#[derive(Clone, Debug)]
enum ClassAtom {
    Char(char),
    Shorthand(ClassItemShell),
}

#[derive(Clone, Debug)]
enum ClassItemShell {
    Word,
    Digit,
    Space,
}

impl ClassAtom {
    fn into_class_item(self) -> ClassItem {
        match self {
            ClassAtom::Char(character) => ClassItem::Char(character),
            ClassAtom::Shorthand(ClassItemShell::Word) => ClassItem::Word,
            ClassAtom::Shorthand(ClassItemShell::Digit) => ClassItem::Digit,
            ClassAtom::Shorthand(ClassItemShell::Space) => ClassItem::Space,
        }
    }
}

/// The escape set shared by `/`-style patterns: punctuation escapes are the
/// literal character, `\n`-style escapes are their control characters.
fn escaped_char(escaped: char) -> char {
    match escaped {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'f' => '\u{000c}',
        'v' => '\u{000b}',
        '0' => '\0',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(source: &str, text: &str) -> bool {
        Pattern::compile(source, Flags::iu())
            .unwrap_or_else(|error| panic!("{source}: {error}"))
            .test(text)
    }

    #[test]
    fn literals_and_word_boundaries_match_the_default_signal_list() {
        assert!(matches("decid\\w*", "We decided to ship it"));
        assert!(matches("decision\\w*", "decisions were made"));
        assert!(matches("settled on", "we settled on Postgres"));
        assert!(!matches("decid\\w*", "the décidé"));
        assert!(matches(
            "by (monday|tuesday|wednesday|thursday|friday|next week|tomorrow)",
            "I will do it by next week"
        ));
        assert!(!matches(
            "by (monday|tuesday|wednesday|thursday|friday|next week|tomorrow)",
            "by next month"
        ));
    }

    #[test]
    fn optional_question_marks_and_classes_match() {
        assert!(matches("works? with", "it work with the old one"));
        assert!(matches("works? with", "works with the new one"));
        assert!(matches("reports? to", "report to the lead"));
        assert!(matches(
            "(is|are|was|were) (a|an|the|our|my)",
            "this is a test"
        ));
        assert!(!matches(
            "(is|are|was|were) (a|an|the|our|my)",
            "this was only a test"
        ));
    }

    #[test]
    fn case_insensitive_matching_folds_like_the_iu_flag() {
        assert!(matches("Chose", "we CHOSE postgres"));
        assert!(matches("\\w+", "ABC"));
        // Kelvin sign folds to k under `iu`.
        assert!(matches("k", "\u{212a}"));
        assert!(matches("s", "\u{017f}"));
    }

    #[test]
    fn anchor_and_boundary_semantics() {
        assert!(matches("^abc", "abc def"));
        assert!(!matches("^abc", "xabc"));
        assert!(matches("def$", "abc def"));
        assert!(!matches("def$", "def x"));
        assert!(matches("\\bword\\b", "a word here"));
        assert!(!matches("\\bword\\b", "password"));
    }

    #[test]
    fn quantifiers_ranges_and_classes() {
        assert!(matches("^a{2,3}b$", "aab"));
        assert!(matches("^a{2,3}b$", "aaab"));
        assert!(!matches("^a{2,3}b$", "aaaab"));
        assert!(matches("[A-Z ]*PRIVATE", "-----BEGIN EC PRIVATE"));
        assert!(matches("[0-9a-f]{40,}", &"a".repeat(40)));
        assert!(!matches("[0-9a-f]{40,}", &"a".repeat(39)));
        assert!(matches("[^\\s:@/]+", "user"));
        assert!(!matches("[^\\s:@/]+", " "));
    }

    #[test]
    fn the_credential_shapes_all_compile_and_match_their_example() {
        let examples: [(&str, &str); 12] = [
            (
                "-----BEGIN [A-Z ]*PRIVATE KEY-----",
                "-----BEGIN RSA PRIVATE KEY-----",
            ),
            ("\\bsk-[A-Za-z0-9_-]{20,}\\b", "sk-abcdefghij0123456789xy"),
            (
                "\\bsk-ant-[A-Za-z0-9_-]{20,}\\b",
                "sk-ant-abcdefghij0123456789xy",
            ),
            (
                "\\b(ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\\b",
                "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            (
                "\\bgithub_pat_[A-Za-z0-9_]{30,}\\b",
                "github_pat_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            ("\\b(AKIA|ASIA)[0-9A-Z]{16}\\b", "AKIAIOSFODNN7EXAMPLE"),
            ("\\bxox[abprs]-[A-Za-z0-9-]{10,}\\b", "xoxb-1234567890"),
            (
                "\\bAIza[0-9A-Za-z_-]{35}\\b",
                "AIzaSyA1234567890abcdefghijklmnopqrstuv",
            ),
            (
                "\\beyJ[A-Za-z0-9_-]{10,}\\.eyJ[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{10,}\\b",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghij",
            ),
            (
                "\\bAuthorization:\\s*Bearer\\s+\\S{16,}",
                "Authorization: Bearer abcdefghijklmnop",
            ),
            (
                "\\b(?:mn|nr)_[0-9a-f]{40,}\\b",
                "mn_0123456789abcdef0123456789abcdef01234567",
            ),
            (
                "\\b[a-z][a-z0-9+.-]*:\\/\\/[^\\s:@/]+:[^\\s@/]{4,}@",
                "postgres://user:hunter2@host/db",
            ),
        ];
        for (source, text) in examples {
            let pattern = Pattern::compile(source, Flags::u())
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            assert!(pattern.test(text), "{source} should match {text}");
        }
    }

    #[test]
    fn the_recorded_refusals_keep_nodes_message_shape() {
        let error = match Pattern::compile("(", Flags::iu()) {
            Err(error) => error,
            Ok(_) => panic!("refused"),
        };
        assert_eq!(
            error.message(),
            "Invalid regular expression: /(/iu: Unterminated group"
        );
        let error = match Pattern::compile("\\b(?:()\\b", Flags::iu()) {
            Err(error) => error,
            Ok(_) => panic!("refused"),
        };
        assert_eq!(
            error.message(),
            "Invalid regular expression: /\\b(?:()\\b/iu: Unterminated group"
        );
    }

    #[test]
    fn unsupported_constructs_are_refused_rather_than_ignored() {
        for source in [
            "(?=x)",
            "(?<=x)",
            "(?<name>x)",
            "\\p{L}",
            "(a)\\1",
            "a{2,1}",
        ] {
            assert!(
                Pattern::compile(source, Flags::iu()).is_err(),
                "{source} must be refused"
            );
        }
    }

    #[test]
    fn matching_terminates_on_a_pathological_pattern() {
        // `(a*)*b` against a long run of `a`s is the classic blow-up; the step
        // budget turns a hang into a (correct) no-match.
        let Ok(pattern) = Pattern::compile("(a*)*b", Flags::iu()) else {
            panic!("compiles");
        };
        assert!(!pattern.test(&"a".repeat(200)));
    }
}
