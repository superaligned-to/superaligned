//! Extraction: one schema-constrained call per flush.
//!
//! Ported from `apps/server/src/extraction.ts` and `entity-type.ts`.
//! The correction field is part of the schema from the outset: adding it later
//! would mean a schema edit and a prompt edit after extraction is already
//! running against real turns.
//!
//! The model supplies the corrected assertion. It does not decide whether a
//! correction happened — the detector does that, and it keeps the
//! anti-fixture guards that make destroying stored data safe.
//!
//! [`parse_extraction_output`] is the zod schema, issue for issue: `.nullish()`
//! folds null and absent alike, unknown keys are stripped, attribute values
//! flatten with `String(v)`, the subject keeps only the known vocabulary, and
//! polarity aliases normalize before the enum check. The recorded cases in
//! `fixtures/ingest/extraction-cases.json` pin every one of those behaviours.

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::temporal::{iso_instant, parse_instant};

use crate::llm::{ChatMessage, Schema, system_message, user_message};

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
/// Built exactly as the TypeScript array's `join("\n")`: one line per element.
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

/// Who asserted the fact.
pub const SUBJECTS: [&str; 3] = ["user", "agent", "world"];

/// The model sometimes names the polarity instead of using the enum, e.g.
/// "correct" for an update. These aliases are normalized before validation so
/// a wording slip does not fail the whole observe batch. An unrecognized value
/// still fails: guessing between update and retract is worse than a retry.
const POLARITY_ALIASES: [(&str, &str); 16] = [
    ("update", "update"),
    ("correct", "update"),
    ("corrected", "update"),
    ("correction", "update"),
    ("fix", "update"),
    ("fixed", "update"),
    ("revise", "update"),
    ("retract", "retract"),
    ("retracted", "retract"),
    ("retraction", "retract"),
    ("remove", "retract"),
    ("removed", "retract"),
    ("delete", "retract"),
    ("deleted", "retract"),
    ("forget", "retract"),
    ("forgotten", "retract"),
];

/// One zod issue: the joined `.`-path and the message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

/// The issues of a failed parse; [`Issues::message`] is zod's `issues()`
/// rendering (`path: message; …`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issues {
    pub issues: Vec<Issue>,
}

impl Issues {
    #[must_use]
    pub fn message(&self) -> String {
        self.issues
            .iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

impl std::fmt::Display for Issues {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for Issues {}

fn issue(path: &str, message: impl Into<String>) -> Issues {
    Issues {
        issues: vec![Issue {
            path: path.to_owned(),
            message: message.into(),
        }],
    }
}

/// The JS `typeof`-flavoured name zod prints for a JSON value.
fn received_name(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(number) if number.is_nan() => "nan",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

fn expected(kind: &str, value: &JsonValue) -> Issues {
    Issues {
        issues: vec![Issue {
            path: String::new(),
            message: format!("Expected {kind}, received {}", received_name(value)),
        }],
    }
}

/// Re-path an issue produced by a nested validator.
fn at(prefix: &str, mut issues: Issues) -> Issues {
    for issue in &mut issues.issues {
        issue.path = if issue.path.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}.{}", issue.path)
        };
    }
    issues
}

/// `.nullish()` + the absent-folding transform: `undefined`/`null` pass
/// through as `None` without the inner schema running; anything else is
/// validated.
fn absent(value: &JsonValue) -> Option<&JsonValue> {
    match value {
        JsonValue::Null => None,
        other => Some(other),
    }
}

fn validate_string(value: &JsonValue) -> Result<String, Issues> {
    match value {
        JsonValue::String(text) => Ok(text.clone()),
        other => Err(expected("string", other)),
    }
}

fn validate_min_string(value: &JsonValue, min: usize) -> Result<String, Issues> {
    let text = validate_string(value)?;
    if text.chars().count() < min {
        return Err(issue(
            "",
            format!("String must contain at least {min} character(s)"),
        ));
    }
    Ok(text)
}

fn validate_string_array(value: &JsonValue) -> Result<Vec<String>, Issues> {
    let JsonValue::Array(items) = value else {
        return Err(expected("array", value));
    };
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let text = validate_string(item).map_err(|issues| at(&index.to_string(), issues))?;
        out.push(text);
    }
    Ok(out)
}

/// `number` with zod's checks: NaN is refused, infinities are numbers, and
/// the bounds are inclusive.
fn validate_number(value: &JsonValue, min: Option<f64>, max: Option<f64>) -> Result<f64, Issues> {
    let JsonValue::Number(number) = value else {
        return Err(expected("number", value));
    };
    if number.is_nan() {
        return Err(issue("", "Expected number, received nan"));
    }
    if let Some(min) = min
        && *number < min
    {
        return Err(issue(
            "",
            format!(
                "Number must be greater than or equal to {}",
                render_js_number(min)
            ),
        ));
    }
    if let Some(max) = max
        && *number > max
    {
        return Err(issue(
            "",
            format!(
                "Number must be less than or equal to {}",
                render_js_number(max)
            ),
        ));
    }
    Ok(*number)
}

fn render_js_number(value: f64) -> String {
    JsonValue::Number(value).to_display_string()
}

/// `attributeValue`: strings, numbers and booleans flatten with `String(v)`;
/// arrays of those join with ", "; anything else is an invalid union.
fn validate_attribute_value(value: &JsonValue) -> Result<String, Issues> {
    match value {
        JsonValue::String(text) => Ok(text.clone()),
        JsonValue::Number(_) | JsonValue::Bool(_) => Ok(value.to_display_string()),
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    JsonValue::String(text) => out.push(text.clone()),
                    JsonValue::Number(_) | JsonValue::Bool(_) => out.push(item.to_display_string()),
                    _ => return Err(invalid_union()),
                }
            }
            Ok(out.join(", "))
        }
        _ => Err(invalid_union()),
    }
}

/// zod's `invalid_union` message.
fn invalid_union() -> Issues {
    issue("", "Invalid input")
}

fn validate_structured_attributes(value: &JsonValue) -> Result<Vec<(String, String)>, Issues> {
    let JsonValue::Object(entries) = value else {
        return Err(expected("object", value));
    };
    let mut out = Vec::with_capacity(entries.len());
    for (key, item) in entries {
        let flattened = validate_attribute_value(item).map_err(|issues| at(key, issues))?;
        out.push((key.clone(), flattened));
    }
    Ok(out)
}

/// One extracted fact, with zod's transforms already applied.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedFact {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub confidence: Option<f64>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub tags: Option<Vec<String>>,
    pub when: Option<String>,
    pub valid_at: Option<String>,
    pub quote: Option<String>,
    pub relations: Vec<(String, String)>,
    pub links: Vec<(String, String)>,
}

impl ExtractedFact {
    /// The output shape, in zod's declaration order and with absent fields
    /// omitted — the same JSON the Node schema would have produced.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut entries = vec![
            (
                "content".to_owned(),
                JsonValue::String(self.content.clone()),
            ),
            (
                "category".to_owned(),
                JsonValue::String(self.category.clone()),
            ),
        ];
        if let Some(subject) = &self.subject {
            entries.push(("subject".to_owned(), JsonValue::String(subject.clone())));
        }
        if let Some(confidence) = self.confidence {
            entries.push(("confidence".to_owned(), JsonValue::Number(confidence)));
        }
        if let Some(entity_ref) = &self.entity_ref {
            entries.push((
                "entityRef".to_owned(),
                JsonValue::String(entity_ref.clone()),
            ));
        }
        if let Some(attributes) = &self.structured_attributes {
            entries.push((
                "structuredAttributes".to_owned(),
                JsonValue::Object(
                    attributes
                        .iter()
                        .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
                        .collect(),
                ),
            ));
        }
        if let Some(tags) = &self.tags {
            entries.push((
                "tags".to_owned(),
                JsonValue::Array(
                    tags.iter()
                        .map(|tag| JsonValue::String(tag.clone()))
                        .collect(),
                ),
            ));
        }
        if let Some(when) = &self.when {
            entries.push(("when".to_owned(), JsonValue::String(when.clone())));
        }
        if let Some(valid_at) = &self.valid_at {
            entries.push(("validAt".to_owned(), JsonValue::String(valid_at.clone())));
        }
        if let Some(quote) = &self.quote {
            entries.push(("quote".to_owned(), JsonValue::String(quote.clone())));
        }
        JsonValue::Object(entries)
    }
}

/// One correction the model proposed; the detector decides whether it applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedCorrection {
    pub target_hint: String,
    pub corrected_assertion: String,
    pub polarity: String,
}

impl ExtractedCorrection {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                "targetHint".to_owned(),
                JsonValue::String(self.target_hint.clone()),
            ),
            (
                "correctedAssertion".to_owned(),
                JsonValue::String(self.corrected_assertion.clone()),
            ),
            (
                "polarity".to_owned(),
                JsonValue::String(self.polarity.clone()),
            ),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtractionOutput {
    pub facts: Vec<ExtractedFact>,
    pub corrections: Vec<ExtractedCorrection>,
}

impl ExtractionOutput {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                "facts".to_owned(),
                JsonValue::Array(self.facts.iter().map(ExtractedFact::to_json).collect()),
            ),
            (
                "corrections".to_owned(),
                JsonValue::Array(
                    self.corrections
                        .iter()
                        .map(ExtractedCorrection::to_json)
                        .collect(),
                ),
            ),
        ])
    }
}

fn validate_fact(value: &JsonValue) -> Result<ExtractedFact, Issues> {
    validate_fact_in(value, &CATEGORY)
}

pub(crate) fn validate_fact_in(
    value: &JsonValue,
    categories: &[&str],
) -> Result<ExtractedFact, Issues> {
    let JsonValue::Object(_) = value else {
        return Err(expected("object", value));
    };
    let field = |key: &str| -> Option<&JsonValue> { value.get(key) };
    // Every field-level failure carries the field's name in its path, the way
    // zod's object context does; the caller then prefixes `facts.{index}`.
    let content = match field("content") {
        Some(value) => validate_min_string(value, 1).map_err(|issues| at("content", issues))?,
        None => return Err(issue("content", "Required")),
    };
    let category = match field("category") {
        Some(value) => {
            validate_category(value, categories).map_err(|issues| at("category", issues))?
        }
        None => return Err(issue("category", "Required")),
    };
    let subject = match field("subject").and_then(absent) {
        None => None,
        Some(value) => {
            let text = js_trim(&validate_string(value).map_err(|issues| at("subject", issues))?)
                .to_lowercase();
            SUBJECTS
                .iter()
                .find(|candidate| **candidate == text)
                .map(|candidate| (*candidate).to_owned())
        }
    };
    let confidence = match field("confidence").and_then(absent) {
        None => None,
        Some(value) => Some(
            validate_number(value, Some(0.0), Some(1.0))
                .map_err(|issues| at("confidence", issues))?,
        ),
    };
    let entity_ref = match field("entityRef").and_then(absent) {
        None => None,
        Some(value) => {
            Some(validate_min_string(value, 1).map_err(|issues| at("entityRef", issues))?)
        }
    };
    let structured_attributes = match field("structuredAttributes").and_then(absent) {
        None => None,
        Some(value) => Some(
            validate_structured_attributes(value)
                .map_err(|issues| at("structuredAttributes", issues))?,
        ),
    };
    let tags = match field("tags").and_then(absent) {
        None => None,
        Some(value) => Some(validate_string_array(value).map_err(|issues| at("tags", issues))?),
    };
    let when = field("when")
        .and_then(absent)
        .and_then(JsonValue::as_str)
        .map(js_trim)
        .filter(|w| !w.is_empty())
        .map(str::to_owned);
    let valid_at = field("validAt")
        .and_then(absent)
        .and_then(normalize_valid_at);
    let quote = match field("quote").and_then(absent) {
        None => None,
        Some(value) => Some(validate_string(value).map_err(|issues| at("quote", issues))?),
    };
    Ok(ExtractedFact {
        content,
        category,
        subject,
        confidence,
        entity_ref,
        structured_attributes,
        tags,
        when,
        valid_at,
        quote,
        relations: Vec::new(),
        links: Vec::new(),
    })
}

fn validate_category(value: &JsonValue, names: &[&str]) -> Result<String, Issues> {
    let JsonValue::String(text) = value else {
        return Err(issue("", enum_message(names, value)));
    };
    if names.contains(&text.as_str()) {
        Ok(text.clone())
    } else {
        Err(issue("", enum_message(names, value)))
    }
}

/// zod's enum message: quoted for strings, JSON for everything else.
fn enum_message(options: &[&str], value: &JsonValue) -> String {
    let expected: Vec<String> = options.iter().map(|option| format!("'{option}'")).collect();
    let received = match value {
        JsonValue::String(text) => format!("'{text}'"),
        other => other.to_json_string(),
    };
    format!(
        "Invalid enum value. Expected {}, received {}",
        expected.join(" | "),
        received
    )
}

fn validate_correction(value: &JsonValue) -> Result<ExtractedCorrection, Issues> {
    let JsonValue::Object(_) = value else {
        return Err(expected("object", value));
    };
    let target_hint = match value.get("targetHint") {
        Some(value) => validate_min_string(value, 1).map_err(|issues| at("targetHint", issues))?,
        None => return Err(issue("targetHint", "Required")),
    };
    let corrected_assertion = match value.get("correctedAssertion") {
        Some(value) => validate_string(value).map_err(|issues| at("correctedAssertion", issues))?,
        None => return Err(issue("correctedAssertion", "Required")),
    };
    let polarity = match value.get("polarity") {
        Some(value) => validate_polarity(value).map_err(|issues| at("polarity", issues))?,
        None => return Err(issue("polarity", "Required")),
    };
    Ok(ExtractedCorrection {
        target_hint,
        corrected_assertion,
        polarity,
    })
}

/// `correctionPolarity`: the alias table normalizes a string before the enum
/// check; an unrecognized value still fails.
fn validate_polarity(value: &JsonValue) -> Result<String, Issues> {
    let replaced = match value {
        JsonValue::String(text) => {
            let folded = js_trim(text).to_lowercase();
            POLARITY_ALIASES
                .iter()
                .find(|(alias, _)| *alias == folded)
                .map(|(_, polarity)| JsonValue::String((*polarity).to_owned()))
        }
        _ => None,
    };
    let candidate = replaced.as_ref().unwrap_or(value);
    match candidate {
        JsonValue::String(text) if text == "update" || text == "retract" => Ok(text.clone()),
        _ => Err(issue("", enum_message(&["update", "retract"], candidate))),
    }
}

/// `ExtractionOutput.safeParse`.
pub fn parse_extraction_output(value: &JsonValue) -> Result<ExtractionOutput, Issues> {
    let JsonValue::Object(_) = value else {
        return Err(expected("object", value));
    };
    let facts = match value.get("facts").and_then(absent) {
        None => Vec::new(),
        Some(value) => {
            let JsonValue::Array(items) = value else {
                return Err(at("facts", expected("array", value)));
            };
            let mut facts = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let fact =
                    validate_fact(item).map_err(|issues| at(&format!("facts.{index}"), issues))?;
                facts.push(fact);
            }
            facts
        }
    };
    let corrections = match value.get("corrections").and_then(absent) {
        None => Vec::new(),
        Some(value) => {
            let JsonValue::Array(items) = value else {
                return Err(at("corrections", expected("array", value)));
            };
            let mut corrections = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let correction = validate_correction(item)
                    .map_err(|issues| at(&format!("corrections.{index}"), issues))?;
                corrections.push(correction);
            }
            corrections
        }
    };
    Ok(ExtractionOutput { facts, corrections })
}

/// The [`Schema`] view the client runs: the output is the typed struct as JSON.
pub struct ExtractionSchema;

impl Schema for ExtractionSchema {
    fn parse(&self, value: &JsonValue) -> Result<JsonValue, String> {
        parse_extraction_output(value)
            .map(|output| output.to_json())
            .map_err(|issues| issues.message())
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExtractOptions {
    pub known_entities: Vec<String>,
    /// The operator's instruction from the settings store; the built-in one
    /// otherwise.
    pub instruction: Option<String>,
}

/// A turn's instant as the prompt shows it: `2023-05-08 13:56 UTC`.
fn turn_stamp(at: &str) -> String {
    match parse_instant(at).and_then(iso_instant) {
        Some(iso) => format!("{} {} UTC", &iso[..10], &iso[11..16]),
        None => at.to_owned(),
    }
}

/// The model's validAt as an ISO instant, or `None` when it is not a date.
/// A slip here drops the field rather than failing the batch.
fn normalize_valid_at(value: &JsonValue) -> Option<String> {
    let text = js_trim(value.as_str()?);
    let padded = match text.len() {
        4 => format!("{text}-01-01"),
        7 => format!("{text}-01"),
        _ => text.to_owned(),
    };
    parse_instant(&padded)
        .or_else(|| parse_instant(&format!("{padded}Z")))
        .and_then(iso_instant)
}

fn turn_day(turn: &crate::buffer::Turn) -> Option<chrono::NaiveDate> {
    let ms = parse_instant(&turn.at)?;
    chrono::DateTime::from_timestamp_millis(ms as i64).map(|t| t.date_naive())
}

fn said_in<'a>(
    fact: &ExtractedFact,
    turns: &'a [crate::buffer::Turn],
) -> Option<&'a crate::buffer::Turn> {
    let quote = fact.quote.as_deref().map(js_trim).filter(|q| !q.is_empty());
    quote
        .and_then(|q| {
            let q = q.to_lowercase();
            turns.iter().find(|t| t.content.to_lowercase().contains(&q))
        })
        .or_else(|| turns.last())
}

/// Dates each fact's `when` phrase against the day its turn was said, in code: the model
/// copies the phrase, it does not do the calendar arithmetic. The resolved date replaces the
/// model's validAt and is written into the content with the phrase it came from.
#[must_use]
pub fn anchor_dates(
    facts: Vec<ExtractedFact>,
    turns: &[crate::buffer::Turn],
) -> Vec<ExtractedFact> {
    facts
        .into_iter()
        .map(|mut fact| {
            let Some(phrase) = fact.when.clone() else {
                return fact;
            };
            let Some(base) = said_in(&fact, turns).and_then(turn_day) else {
                return fact;
            };
            let body = fact.content.trim_end().trim_end_matches('.').to_owned();
            match memory_core::relative_date::resolve(&phrase, base) {
                Some(r) => {
                    fact.valid_at = r
                        .start
                        .and_hms_opt(0, 0, 0)
                        .map(|t| t.and_utc().timestamp_millis() as f64)
                        .and_then(iso_instant);
                    let note = match &r.relative {
                        Some(rel) => format!("{}; {rel}", r.absolute),
                        None => r.absolute.clone(),
                    };
                    if !body.contains(&r.absolute) {
                        fact.content = format!("{body} ({note})");
                    }
                }
                None => {
                    fact.content = format!(
                        "{body} ({phrase}, said {})",
                        memory_core::relative_date::date_text(base)
                    );
                }
            }
            fact
        })
        .collect()
}

#[must_use]
pub fn transcript(turns: &[crate::buffer::Turn]) -> String {
    turns
        .iter()
        .map(|turn| {
            format!(
                "[{}] {}: {}",
                turn_stamp(&turn.at),
                turn.role.as_str().to_uppercase(),
                turn.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `buildExtractionMessages`.
#[must_use]
pub fn build_extraction_messages(
    turns: &[crate::buffer::Turn],
    known_entities: &[String],
    instruction: &str,
) -> Vec<ChatMessage> {
    let transcript = transcript(turns);
    let entities = if known_entities.is_empty() {
        String::new()
    } else {
        let listed: Vec<&str> = known_entities.iter().take(60).map(String::as_str).collect();
        format!(
            "\n\nEntities already known: {}.\nReuse these slugs for entityRef when the fact is about one of them.",
            listed.join(", ")
        )
    };
    vec![
        system_message(instruction),
        user_message(format!("{transcript}{entities}")),
    ]
}

/// `extract`: the schema-constrained call. Turns are drained by the buffer
/// before this runs, so an empty batch answers empty without a model call.
pub async fn extract(
    client: &crate::llm::LlmClient,
    turns: &[crate::buffer::Turn],
    options: &ExtractOptions,
) -> Result<ExtractionOutput, crate::llm::LlmError> {
    if turns.is_empty() {
        return Ok(ExtractionOutput {
            facts: Vec::new(),
            corrections: Vec::new(),
        });
    }
    let messages = build_extraction_messages(
        turns,
        &options.known_entities,
        options
            .instruction
            .as_deref()
            .unwrap_or(&extraction_instruction()),
    );
    let request = crate::llm::CompleteRequest::new(crate::llm::Tier::Fast, messages);
    let value = client
        .parse_with_schema(&request, &ExtractionSchema)
        .await?;
    parse_extraction_output(&value)
        .map_err(|issues| crate::llm::LlmError::message(issues.message()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::{Role, Turn};

    fn turn(role: Role, content: &str) -> Turn {
        Turn {
            role,
            content: content.to_owned(),
            at: "2026-03-01T00:00:00.000Z".to_owned(),
            token_id: None,
        }
    }

    #[test]
    fn the_instruction_names_every_category_and_subtype() {
        let instruction = extraction_instruction();
        for category in CATEGORY {
            assert!(instruction.contains(category), "{category} is missing");
        }
        assert!(instruction.contains("person:, project:, company:"));
        assert!(!instruction.contains("{{"));
    }

    #[test]
    fn the_prompt_joins_turns_and_entity_blocks_like_node() {
        let messages = build_extraction_messages(
            &[turn(Role::User, "hello"), turn(Role::Assistant, "hi")],
            &["person:rob".to_owned(), "project:memory".to_owned()],
            "instruction",
        );
        assert_eq!(messages[0].content, "instruction");
        assert_eq!(
            messages[1].content,
            "[2026-03-01 00:00 UTC] USER: hello\n\n[2026-03-01 00:00 UTC] ASSISTANT: hi\n\nEntities already known: person:rob, project:memory.\nReuse these slugs for entityRef when the fact is about one of them."
        );
        let without = build_extraction_messages(&[turn(Role::User, "hello")], &[], "i");
        assert_eq!(without[1].content, "[2026-03-01 00:00 UTC] USER: hello");
    }

    #[test]
    fn each_turn_carries_the_instant_it_was_said() {
        let said = Turn {
            at: "2023-05-08T13:56:00.000Z".to_owned(),
            ..turn(Role::User, "I went to the support group yesterday")
        };
        let messages = build_extraction_messages(&[said], &[], "i");
        assert_eq!(
            messages[1].content,
            "[2023-05-08 13:56 UTC] USER: I went to the support group yesterday"
        );
        let instruction = extraction_instruction();
        assert!(instruction.contains("when is the time phrase exactly as the turn says it"));
        assert!(instruction.contains("Do not work the date out yourself"));
        assert!(instruction.contains("Never invent one."));
        assert!(!instruction.contains("still matter in a month"));
    }

    fn said(content: &str, at: &str) -> Turn {
        Turn {
            role: Role::User,
            content: content.to_owned(),
            at: at.to_owned(),
            token_id: None,
        }
    }

    fn dated(content: &str, when: Option<&str>, quote: Option<&str>) -> ExtractedFact {
        ExtractedFact {
            content: content.to_owned(),
            category: "moment".to_owned(),
            subject: None,
            confidence: None,
            entity_ref: None,
            structured_attributes: None,
            tags: None,
            when: when.map(str::to_owned),
            valid_at: Some("2001-01-01T00:00:00.000Z".to_owned()),
            quote: quote.map(str::to_owned),
            relations: Vec::new(),
            links: Vec::new(),
        }
    }

    #[test]
    fn a_when_phrase_is_dated_in_code_against_the_turn_that_said_it() {
        let turns = [
            said(
                "I ran a charity race last Sunday!",
                "2023-05-25T13:56:00.000Z",
            ),
            said("Then we went camping.", "2023-06-09T10:00:00.000Z"),
        ];
        let out = anchor_dates(
            vec![dated(
                "Melanie ran a charity race.",
                Some("last Sunday"),
                Some("ran a charity race last sunday"),
            )],
            &turns,
        );
        assert_eq!(out[0].valid_at.as_deref(), Some("2023-05-21T00:00:00.000Z"));
        assert_eq!(
            out[0].content,
            "Melanie ran a charity race (Sunday 21 May 2023; the Sunday before 25 May 2023)"
        );
    }

    #[test]
    fn without_a_matching_quote_the_last_turn_dates_the_fact() {
        let turns = [
            said("hello", "2023-05-25T13:56:00.000Z"),
            said("bye", "2023-06-09T10:00:00.000Z"),
        ];
        let out = anchor_dates(vec![dated("Went camping", Some("yesterday"), None)], &turns);
        assert_eq!(out[0].valid_at.as_deref(), Some("2023-06-08T00:00:00.000Z"));
    }

    #[test]
    fn an_unknown_phrase_keeps_the_model_date_and_records_the_phrase() {
        let turns = [said("x", "2023-05-25T13:56:00.000Z")];
        let out = anchor_dates(vec![dated("Met Anna", Some("a while back"), None)], &turns);
        assert_eq!(out[0].valid_at.as_deref(), Some("2001-01-01T00:00:00.000Z"));
        assert_eq!(out[0].content, "Met Anna (a while back, said 25 May 2023)");
        let plain = anchor_dates(vec![dated("Met Anna", None, None)], &turns);
        assert_eq!(plain[0].content, "Met Anna");
    }

    #[test]
    fn a_partial_valid_at_widens_and_a_bad_one_drops_without_failing() {
        let parse = |raw: &str| {
            let value = JsonValue::from_json_str(&format!(
                r#"{{"facts":[{{"content":"a","category":"moment","validAt":{raw}}}]}}"#
            ))
            .unwrap_or_else(|error| panic!("{error}"));
            let output = parse_extraction_output(&value).unwrap_or_else(|error| panic!("{error}"));
            output.facts[0].valid_at.clone()
        };
        assert_eq!(
            parse(r#""2023-05-08""#).as_deref(),
            Some("2023-05-08T00:00:00.000Z")
        );
        assert_eq!(
            parse(r#""2023-05""#).as_deref(),
            Some("2023-05-01T00:00:00.000Z")
        );
        assert_eq!(
            parse(r#""2023""#).as_deref(),
            Some("2023-01-01T00:00:00.000Z")
        );
        assert_eq!(
            parse(r#""2023-05-08T09:30:00""#).as_deref(),
            Some("2023-05-08T09:30:00.000Z")
        );
        assert_eq!(parse(r#""last Sunday""#), None);
        assert_eq!(parse("7"), None);
        assert_eq!(parse("null"), None);
    }

    #[test]
    fn absent_and_null_fields_fold_away() {
        let value = JsonValue::from_json_str(
            r#"{"facts":[{"content":"a fact","category":"fact","subject":null,"confidence":null,"entityRef":null,"structuredAttributes":null,"tags":null,"validAt":null,"quote":null}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let output = parse_extraction_output(&value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(output.facts.len(), 1);
        let fact = &output.facts[0];
        assert_eq!(fact.content, "a fact");
        assert_eq!(fact.subject, None);
        assert_eq!(fact.confidence, None);
        assert_eq!(fact.structured_attributes, None);
        assert_eq!(
            fact.to_json().to_json_string(),
            r#"{"content":"a fact","category":"fact"}"#
        );
    }

    #[test]
    fn unknown_keys_are_stripped_and_attributes_flatten() {
        let value = JsonValue::from_json_str(
            r#"{"facts":[{"content":"a","category":"fact","extra":1,"structuredAttributes":{"number":1.5,"bool":true,"list":[1,true,"x"],"zero":0}}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let output = parse_extraction_output(&value).unwrap_or_else(|error| panic!("{error}"));
        let fact = &output.facts[0];
        assert_eq!(
            fact.structured_attributes,
            Some(vec![
                ("number".to_owned(), "1.5".to_owned()),
                ("bool".to_owned(), "true".to_owned()),
                ("list".to_owned(), "1, true, x".to_owned()),
                ("zero".to_owned(), "0".to_owned()),
            ])
        );
        assert!(!fact.to_json().to_json_string().contains("extra"));
    }

    #[test]
    fn subject_keeps_only_the_known_vocabulary() {
        let value = JsonValue::from_json_str(
            r#"{"facts":[{"content":"a","category":"fact","subject":" USER "},{"content":"b","category":"fact","subject":"robot"}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let output = parse_extraction_output(&value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(output.facts[0].subject.as_deref(), Some("user"));
        assert_eq!(output.facts[1].subject, None);
    }

    #[test]
    fn refusals_keep_the_recorded_issue_text() {
        let cases: [(&str, &str, &str); 6] = [
            (
                r#"{"facts":[{"content":"a","category":"vibe"}]}"#,
                "facts.0.category",
                "Invalid enum value. Expected 'fact' | 'decision' | 'preference' | 'commitment' | 'relationship' | 'principle' | 'moment' | 'skill' | 'procedure', received 'vibe'",
            ),
            (
                r#"{"facts":[{"content":"","category":"fact"}]}"#,
                "facts.0.content",
                "String must contain at least 1 character(s)",
            ),
            (
                r#"{"facts":[{"content":7,"category":"fact"}]}"#,
                "facts.0.content",
                "Expected string, received number",
            ),
            (
                r#"{"facts":[{"content":"a","category":"fact","confidence":1.5}]}"#,
                "facts.0.confidence",
                "Number must be less than or equal to 1",
            ),
            (
                r#"{"facts":{}}"#,
                "facts",
                "Expected array, received object",
            ),
            (
                r#"{"facts":["a fact"]}"#,
                "facts.0",
                "Expected object, received string",
            ),
        ];
        for (input, path, message) in cases {
            let value = JsonValue::from_json_str(input).unwrap_or_else(|error| panic!("{error}"));
            let issues = parse_extraction_output(&value)
                .err()
                .unwrap_or_else(|| panic!("{input}"));
            assert_eq!(issues.issues[0].path, path, "{input}");
            assert_eq!(issues.issues[0].message, message, "{input}");
        }
    }

    #[test]
    fn polarity_aliases_normalize_before_the_enum() {
        let value = JsonValue::from_json_str(
            r#"{"corrections":[{"targetHint":"the vendor","correctedAssertion":"x","polarity":" CORRECTED "},{"targetHint":"t","correctedAssertion":"","polarity":"delete"}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let output = parse_extraction_output(&value).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(output.corrections[0].polarity, "update");
        assert_eq!(output.corrections[1].polarity, "retract");
        let bad = JsonValue::from_json_str(
            r#"{"corrections":[{"targetHint":"x","correctedAssertion":"y","polarity":"maybe"}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let issues = parse_extraction_output(&bad)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            issues.issues[0].message,
            "Invalid enum value. Expected 'update' | 'retract', received 'maybe'"
        );
    }

    #[test]
    fn the_schema_view_renders_issues_the_way_the_client_reports_them() {
        let value = JsonValue::from_json_str(r#"{"facts":[{"content":"","category":"fact"}]}"#)
            .unwrap_or_else(|error| panic!("{error}"));
        let message = ExtractionSchema
            .parse(&value)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            message,
            "facts.0.content: String must contain at least 1 character(s)"
        );
    }

    #[test]
    fn an_empty_turn_batch_answers_empty_without_a_call() {
        let output = ExtractionOutput {
            facts: Vec::new(),
            corrections: Vec::new(),
        };
        assert_eq!(
            output.to_json().to_json_string(),
            r#"{"facts":[],"corrections":[]}"#
        );
    }
}
