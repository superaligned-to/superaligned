//! Ingest-side config keys and their bounds.

use super::Entries;

/// The closed set of signal levels, strongest first.
pub const LEVELS: [&str; 3] = ["high", "medium", "low"];

pub const SIGNAL_WORDS_MAX: usize = 64;
pub const SIGNAL_WORD_LEN_MAX: usize = 128;

/// The built-in lists.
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

pub const BUFFER_MAX_TURNS: u32 = 8;
pub const BUFFER_MAX_MINUTES: f64 = 15.0;
pub const EXTRACTION_MIN_CHARS: f64 = 80.0;

/// The nine categories an extracted fact can carry, in the order the
/// instruction names them.
pub const CATEGORY: [&str; 9] = [
    "fact",
    "decision",
    "preference",
    "commitment",
    "relationship",
    "principle",
    "moment",
    "skill",
    "procedure",
];

/// The kinds an entity node can be, in tie-break order.
pub const ENTITY_SUBTYPES: [&str; 3] = ["person", "project", "company"];

#[must_use]
pub fn extraction_guidance() -> String {
    [
        "You extract durable memories from a conversation between a user and an agent.",
        "Record them by calling tools. Do not answer in text. When everything worth keeping is recorded, stop calling tools.",
        "",
        "Tools:",
        "recall looks up what is already stored. It returns structure first: ask for note text only when you need to read a note.",
        "add_note records one note and returns its handle (n1, n2, ...).",
        "link draws an edge: a supports, contradicts, elaborates or corrects link between a new note and a stored note, or a relation between two entities.",
        "correct fixes a stored note the user says is wrong.",
        "alias records that a name is another name for an entity that already exists.",
        "",
        "Call recall before you write when the turn is about something that may already be stored. Reuse the entity slug it shows, and link to or correct the stored notes it returns.",
        "",
        "kind is the category of the note.",
        "said_by is who asserted it: \"user\" for a USER: turn, \"agent\" for an ASSISTANT: turn, and \"world\" for a fact about a system, tool or the world. Omit it when the turn does not make the asserter clear.",
        "confidence is a number between 0 and 1.",
        "about is a stable slug for the person, project, company or system the note is about.",
        &format!(
            "  When the kind is one of {}, prefix the slug with it ({}); otherwise use the plain name.",
            ENTITY_SUBTYPES.join(", "),
            ENTITY_SUBTYPES
                .iter()
                .map(|kind| format!("{kind}:"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "attributes are the key/value pairs that identify what the note is about, so a later note about the same thing can supersede this one.",
        "quote is the verbatim span from the turn that the note came from.",
        "when is the time phrase exactly as the turn says it, for an event or moment the turn dates: \"yesterday\", \"last Sunday\", \"two weeks ago\", \"last summer\", \"next month\", \"on 8 May\", \"in 2022\".",
        "  Do not work the date out yourself and do not put it in the text: the date is computed from when and the date of the turn that says it.",
        "  Omit when if the turn gives no time. Never invent one.",
        "valid_at is the ISO date (YYYY-MM-DD) when the fact started being true, only when the turn states that date outright and when is not set.",
        "",
        "Each turn starts with the date and time it was said, in brackets.",
        "",
        "Write one note per distinct detail. Keep names, titles, numbers, places, activities, list items, and what happened and when, each as its own note. Do not merge distinct details into a summary, and do not drop a detail because it seems minor.",
        "Each note must stand alone: replace pronouns and vague references (\"she\", \"they\", \"that trip\", \"the project\") with the names they refer to.",
        "",
        "Skip pleasantries, restatements of the agent's own output, and anything the user is only speculating about. If a turn contains nothing worth remembering, call no tool.",
        "",
        "Corrections: when the user says something already stored is wrong, find the stored note with recall and call correct with its id. Give the corrected text when the user replaces the claim, and no text when the old claim is simply no longer true.",
    ]
    .join("\n")
}

/// The instruction the extractor is called with when the store carries none.
/// One line per element, joined with `\n`.
#[must_use]
pub fn extraction_instruction() -> String {
    [
        "You extract durable memories from a conversation between a user and an agent.".to_owned(),
        String::new(),
        "Return JSON only, matching this shape:".to_owned(),
        "{\"facts\":[{\"content\",\"category\",\"subject\",\"confidence\",\"entityRef\",\"structuredAttributes\",\"tags\",\"when\",\"validAt\",\"quote\"}],".to_owned(),
        " \"corrections\":[{\"targetHint\",\"correctedAssertion\",\"polarity\"}]}".to_owned(),
        String::new(),
        format!("category is one of: {}.", CATEGORY.join(", ")),
        "subject is who asserted the fact: \"user\" for a USER: turn, \"agent\" for an".to_owned(),
        "  ASSISTANT: turn, and \"world\" for a fact about a system, tool or the world.".to_owned(),
        "  Omit it when the turn does not make the asserter clear.".to_owned(),
        "confidence is a number between 0 and 1.".to_owned(),
        "entityRef is a stable slug for the person, project, company or system the fact is about.".to_owned(),
        format!(
            "  When the kind is one of {}, prefix the slug with it",
            ENTITY_SUBTYPES.join(", ")
        ),
        format!(
            "  ({}); otherwise use the plain name.",
            ENTITY_SUBTYPES
                .iter()
                .map(|kind| format!("{kind}:"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "structuredAttributes are the key/value pairs that identify what the fact is about,".to_owned(),
        "  so a later fact about the same thing can supersede this one.".to_owned(),
        "quote is the verbatim span from the turn that the fact came from.".to_owned(),
        "when is the time phrase exactly as the turn says it, for an event or moment the turn".to_owned(),
        "  dates: \"yesterday\", \"last Sunday\", \"two weeks ago\", \"last summer\", \"next month\",".to_owned(),
        "  \"on 8 May\", \"in 2022\". Do not work the date out yourself and do not put it in".to_owned(),
        "  content: the date is computed from when and the date of the turn that says it.".to_owned(),
        "  Omit when if the turn gives no time. Never invent one.".to_owned(),
        "validAt is the ISO date (YYYY-MM-DD) when the fact started being true, only when the".to_owned(),
        "  turn states that date outright and when is not set.".to_owned(),
        String::new(),
        "Each turn starts with the date and time it was said, in brackets.".to_owned(),
        String::new(),
        "Write one fact per distinct detail. Keep names, titles, numbers, places, activities,".to_owned(),
        "list items, and what happened and when, each as its own fact. Do not merge distinct".to_owned(),
        "details into a summary, and do not drop a detail because it seems minor.".to_owned(),
        "Each fact must stand alone: replace pronouns and vague references (\"she\", \"they\",".to_owned(),
        "\"that trip\", \"the project\") with the names they refer to.".to_owned(),
        String::new(),
        "Skip pleasantries, restatements of the agent's own output, and anything the user is".to_owned(),
        "only speculating about. If a turn contains nothing worth remembering, return empty arrays.".to_owned(),
        String::new(),
        "corrections: when the user says something previously stored is wrong, put the".to_owned(),
        "corrected assertion here with a hint naming what it is about. polarity must be".to_owned(),
        "\"update\" (the assertion replaces the old one) or \"retract\" (the old one is".to_owned(),
        "simply no longer true, with no replacement).".to_owned(),
    ]
    .join("\n")
}

fn entry<'a>(entries: &'a Entries, key: &str) -> Option<&'a str> {
    entries
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
}

const JOBS: [&str; 2] = ["extraction", "judge"];

#[must_use]
pub fn model_for(entries: &Entries, job: &str) -> String {
    entry(entries, &format!("{job}_model"))
        .or_else(|| entry(entries, "model_fast"))
        .unwrap_or_default()
        .to_owned()
}

#[must_use]
pub fn describe_routes(entries: &Entries) -> Vec<String> {
    JOBS.iter()
        .map(|&job| format!("{job}: {}", model_for(entries, job)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn entries(pairs: &[(&str, &str)]) -> Entries {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect()
    }

    #[test]
    fn a_job_model_overrides_the_fast_model_for_that_job_only() {
        let e = entries(&[("model_fast", "f"), ("judge_model", "j")]);
        assert_eq!(model_for(&e, "extraction"), "f");
        assert_eq!(model_for(&e, "judge"), "j");
        assert_eq!(describe_routes(&e), ["extraction: f", "judge: j"]);
    }
}
