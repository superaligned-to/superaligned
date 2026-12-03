use std::collections::BTreeMap;

pub const SEPARATOR: &str = "\n\n---\n\n";

const MARKER: &str = "\n\n...(trimmed)";

pub trait Estimator {
    fn estimate(&self, text: &str) -> usize;
}

impl<F: Fn(&str) -> usize> Estimator for F {
    fn estimate(&self, text: &str) -> usize {
        self(text)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Heuristic;

impl Estimator for Heuristic {
    fn estimate(&self, text: &str) -> usize {
        estimate_tokens(text)
    }
}

#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    let wide = text.chars().filter(|c| is_wide(*c)).count();
    (text.chars().count() - wide).div_ceil(4) + wide
}

fn is_wide(c: char) -> bool {
    matches!(
        c,
        '\u{3000}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{ff00}'..='\u{ffef}'
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub chars: usize,
    pub tokens: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Atomic,
    Truncate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: String,
    pub label: String,
}

impl Group {
    #[must_use]
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub group: Option<Group>,
}

impl Item {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            group: None,
        }
    }

    #[must_use]
    pub fn grouped(mut self, group: Group) -> Self {
        self.group = Some(group);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section<K> {
    pub key: K,
    pub title: String,
    pub fill: Fill,
    pub cap: Option<usize>,
    pub reserve: bool,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packed<K> {
    pub text: String,
    pub truncated: bool,
    pub included: Vec<(K, usize)>,
    pub omitted: Vec<K>,
}

struct Body {
    text: String,
    truncated: bool,
}

#[derive(Clone, Copy)]
struct Cost {
    chars: usize,
    tokens: usize,
}

#[must_use]
pub fn pack<K: Clone, E: Estimator + ?Sized>(
    sections: &[Section<K>],
    budget: Budget,
    est: &E,
) -> Packed<K> {
    let live: Vec<&Section<K>> = sections.iter().filter(|s| !s.items.is_empty()).collect();
    if budget.chars == 0 || budget.tokens == 0 {
        return Packed {
            text: String::new(),
            truncated: true,
            included: Vec::new(),
            omitted: live.iter().map(|s| s.key.clone()).collect(),
        };
    }

    let sep = Cost {
        chars: SEPARATOR.chars().count(),
        tokens: est.estimate(SEPARATOR),
    };
    let reserve_at = live.iter().position(|s| s.reserve);
    let held = reserve_at.and_then(|i| {
        let s = live[i];
        let heading = heading(s);
        let grouped = s.items.iter().any(|it| it.group.is_some());
        s.items.iter().find_map(|it| {
            let group_head = it.group.as_ref().map(|g| format!("### {}", g.label));
            let item_chars = it.text.chars().count()
                + if grouped { 2 } else { 0 }
                + group_head.as_ref().map_or(0, |h| h.chars().count() + 2);
            let item_tokens =
                est.estimate(&it.text) + group_head.as_ref().map_or(0, |h| est.estimate(h));
            (item_chars <= budget.chars && item_tokens <= budget.tokens).then(|| Cost {
                chars: item_chars + sep.chars + heading.chars().count(),
                tokens: item_tokens + sep.tokens + est.estimate(&heading),
            })
        })
    });

    let mut blocks: Vec<String> = Vec::new();
    let mut included: Vec<(K, usize)> = Vec::new();
    let mut omitted: Vec<K> = Vec::new();
    let mut used = Cost {
        chars: 0,
        tokens: 0,
    };
    let mut truncated = false;

    for (i, s) in live.iter().enumerate() {
        let gap = if blocks.is_empty() {
            Cost {
                chars: 0,
                tokens: 0,
            }
        } else {
            sep
        };
        let hold = match held {
            Some(h) if reserve_at.is_some_and(|r| i < r) => h,
            _ => Cost {
                chars: 0,
                tokens: 0,
            },
        };
        let head = heading(s);
        let avail_chars = budget
            .chars
            .saturating_sub(used.chars + gap.chars + hold.chars + head.chars().count())
            .min(s.cap.unwrap_or(usize::MAX));
        let avail_tokens = budget
            .tokens
            .saturating_sub(used.tokens + gap.tokens + hold.tokens + est.estimate(&head));
        if avail_chars == 0 || avail_tokens == 0 {
            truncated = true;
            omitted.push(s.key.clone());
            continue;
        }

        let mut taken: Vec<usize> = Vec::new();
        let body = match s.fill {
            Fill::Atomic => fill_atomic(s, avail_chars, avail_tokens, est, &mut taken),
            Fill::Truncate => fill_truncate(s, avail_chars, avail_tokens, est),
        };
        truncated |= body.truncated;
        if body.text.is_empty() {
            omitted.push(s.key.clone());
            continue;
        }
        included.extend(taken.into_iter().map(|n| (s.key.clone(), n)));

        let block = format!("{head}{}", body.text);
        used.chars += block.chars().count() + gap.chars;
        used.tokens += est.estimate(&block) + gap.tokens;
        blocks.push(block);
    }

    Packed {
        text: blocks.join(SEPARATOR),
        truncated,
        included,
        omitted,
    }
}

fn heading<K>(s: &Section<K>) -> String {
    format!("## {}\n\n", s.title)
}

fn fill_atomic<K, E: Estimator + ?Sized>(
    s: &Section<K>,
    max_chars: usize,
    max_tokens: usize,
    est: &E,
    taken: &mut Vec<usize>,
) -> Body {
    let grouped = s.items.iter().any(|it| it.group.is_some());
    let mut groups: BTreeMap<&str, (String, Vec<&str>)> = BTreeMap::new();
    let mut parts: Vec<&str> = Vec::new();
    let mut chars = 0;
    let mut tokens = 0;
    let mut truncated = false;
    for (n, it) in s.items.iter().enumerate() {
        let new_group = it
            .group
            .as_ref()
            .is_some_and(|g| !groups.contains_key(g.key.as_str()));
        let head = it.group.as_ref().map(|g| format!("### {}", g.label));
        let mut cost = it.text.chars().count() + 2;
        let mut cost_tokens = est.estimate(&it.text);
        if !grouped && parts.is_empty() {
            cost -= 2;
        }
        if new_group && let Some(h) = &head {
            cost += h.chars().count() + 2;
            cost_tokens += est.estimate(h);
        }
        if chars + cost > max_chars || tokens + cost_tokens > max_tokens {
            truncated = true;
            continue;
        }
        chars += cost;
        tokens += cost_tokens;
        taken.push(n);
        match (&it.group, head) {
            (Some(g), Some(h)) => groups
                .entry(g.key.as_str())
                .or_insert_with(|| (h, Vec::new()))
                .1
                .push(&it.text),
            _ => parts.push(&it.text),
        }
    }
    let mut blocks: Vec<String> = groups
        .into_values()
        .map(|(h, lines)| format!("{h}\n\n{}", lines.join("\n\n")))
        .collect();
    if !parts.is_empty() {
        blocks.push(parts.join("\n\n"));
    }
    Body {
        text: blocks.join("\n\n"),
        truncated,
    }
}

fn fill_truncate<K, E: Estimator + ?Sized>(
    s: &Section<K>,
    max_chars: usize,
    max_tokens: usize,
    est: &E,
) -> Body {
    let joined = s
        .items
        .iter()
        .map(|it| it.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if joined.chars().count() <= max_chars && est.estimate(&joined) <= max_tokens {
        return Body {
            text: joined,
            truncated: false,
        };
    }
    let mut cut = max_chars.saturating_sub(MARKER.chars().count());
    let mut text: String = joined.chars().take(cut).collect();
    while !text.is_empty() && est.estimate(&text) + est.estimate(MARKER) > max_tokens {
        cut = cut * 9 / 10;
        text = joined.chars().take(cut).collect();
    }
    if text.trim().is_empty() {
        return Body {
            text: String::new(),
            truncated: true,
        };
    }
    Body {
        text: format!("{text}{MARKER}"),
        truncated: true,
    }
}

#[cfg(test)]
mod tests;
