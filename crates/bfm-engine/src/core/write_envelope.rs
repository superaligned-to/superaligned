//! Every production write composes an envelope first.
//!
//! The envelope is a plain struct whose only constructor is
//! [`compose_memory_envelope_in`], so a caller cannot hand-assemble one and bypass
//! validation; the frontmatter it carries is built field by field here.
//!
//! Two modes. Operator- or system-built input composes strict: an invalid value
//! is a caller bug and must surface. Machine-generated input (extraction,
//! replay) composes with salvage: an invalid optional field is
//! dropped with a note, because losing one attribute beats losing the memory.
//! Content, category, source, namespace, and both interval bounds are fatal in
//! both modes — those are identity, not decoration.

use crate::core::content_hash::compute_hash;
use crate::core::json::num;
use crate::core::types::{
    ImportanceScore, MemoryFrontmatter, MemoryLink, MemorySubject, MemoryWrite, ProvenanceSource,
};
use crate::core::vocab::{NAME_MAX, Vocabulary};
use serde_json::Value;

/// The write input, one field per Node property.
#[derive(Clone, Debug, Default)]
pub struct MemoryWriteInput {
    pub content: String,
    pub category: String,
    pub source: String,
    pub namespace: String,
    pub id: Option<String>,
    pub subject: Option<String>,
    pub confidence: Option<f64>,
    pub tags: Option<Vec<String>>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub observed_at: Option<String>,
    pub entity_ref: Option<String>,
    pub document_ref: Option<String>,
    pub chunk_hash: Option<String>,
    pub thread_id: Option<String>,
    pub agent: Option<String>,
    /// The repository or directory the source session worked in.
    pub workspace: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub importance: Option<ImportanceScore>,
    pub sources: Option<Vec<ProvenanceSource>>,
    pub links: Option<Vec<MemoryLink>>,
    pub supersedes: Option<String>,
    /// Ids this claim was concluded from. Present only on a derived memory.
    pub derived_from: Option<Vec<String>>,
    pub source_turn_ids: Option<Vec<String>>,
    /// The authenticated actor (`principal`, `token`, `on_behalf_of`) that submitted this write.
    pub actor: Option<crate::core::access::Actor>,
}

/// The envelope context.
#[derive(Clone, Debug)]
pub struct EnvelopeContext {
    /// ISO instant used for created/updated and as the observedAt default.
    pub now: String,
    pub session_key: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ComposeOptions {
    pub salvage: bool,
}

/// A sealed write: frontmatter, content and the salvage notes.
#[derive(Clone, Debug, PartialEq)]
pub struct SealedMemoryEnvelope {
    pub frontmatter: MemoryFrontmatter,
    pub content: String,
    pub salvage_notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvelopeError {
    pub message: String,
}

impl std::fmt::Display for EnvelopeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EnvelopeError {}

fn fatal(message: impl Into<String>) -> EnvelopeError {
    EnvelopeError {
        message: message.into(),
    }
}

fn require_instant(raw: &str, field: &str) -> Result<String, EnvelopeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || crate::core::temporal::parse_instant(trimmed).is_none() {
        return Err(fatal(format!(
            "{field} must be a parseable ISO 8601 timestamp"
        )));
    }
    Ok(trimmed.to_owned())
}

fn id_for(input: &MemoryWriteInput, created_at: &str) -> Result<String, EnvelopeError> {
    if let Some(id) = &input.id {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(fatal("id, when supplied, must not be blank"));
        }
        return Ok(trimmed.to_owned());
    }
    let hash = compute_hash(&format!(
        "{}\u{0}{created_at}\u{0}{}",
        input.namespace, input.content
    ));
    Ok(format!("mem-{}", &hash[..24]))
}

pub fn compose_memory_envelope_in(
    input: &MemoryWriteInput,
    context: &EnvelopeContext,
    options: ComposeOptions,
    vocab: &Vocabulary,
) -> Result<SealedMemoryEnvelope, EnvelopeError> {
    let salvage = options.salvage;
    let mut notes: Vec<String> = Vec::new();
    // The note names the field and the reason, never the value — salvage notes
    // are logged, and a value that failed validation is still caller content.
    let drop_note = |notes: &mut Vec<String>, field: &str, reason: &str| {
        notes.push(format!("dropped {field}: {reason}"));
    };

    let content = input.content.trim();
    if content.is_empty() {
        return Err(fatal("content must not be empty"));
    }
    let content = content.to_owned();

    let category = input.category.trim();
    if !vocab.accepts_category(category) {
        if vocab.categories().is_empty() {
            return Err(fatal(format!(
                "category must start with a lowercase letter and use only lowercase letters, digits and underscores, up to {NAME_MAX} characters"
            )));
        }
        return Err(fatal(format!(
            "category must be one of: {}",
            vocab.names().join(", ")
        )));
    }

    let source = input.source.trim();
    if source.is_empty() {
        return Err(fatal("source must not be empty"));
    }
    let namespace = input.namespace.trim();
    if namespace.is_empty() {
        return Err(fatal("namespace must not be empty"));
    }

    let created_at = require_instant(&context.now, "context.now")?;
    let valid_at = match &input.valid_at {
        None => None,
        Some(value) => Some(require_instant(value, "validAt")?),
    };
    let invalid_at = match &input.invalid_at {
        None => None,
        Some(value) => Some(require_instant(value, "invalidAt")?),
    };
    if let (Some(valid), Some(invalid)) = (&valid_at, &invalid_at) {
        let (valid, invalid) = (
            crate::core::temporal::parse_instant(valid).unwrap_or(f64::NAN),
            crate::core::temporal::parse_instant(invalid).unwrap_or(f64::NAN),
        );
        if invalid <= valid {
            return Err(fatal("invalidAt must be strictly after validAt"));
        }
    }

    let mut observed_at = context.now.clone();
    if let Some(value) = &input.observed_at {
        let trimmed = value.trim();
        match crate::core::temporal::parse_instant(trimmed) {
            Some(_) => observed_at = trimmed.to_owned(),
            None => {
                if !salvage {
                    return Err(fatal("observedAt is invalid: not a parseable timestamp"));
                }
                drop_note(&mut notes, "observedAt", "not a parseable timestamp");
            }
        }
    }

    let mut subject: Option<MemorySubject> = None;
    if let Some(value) = &input.subject {
        let candidate = value.trim();
        match MemorySubject::parse(candidate) {
            Some(parsed) => subject = Some(parsed),
            None => {
                if !salvage {
                    return Err(fatal("subject is invalid: expected user, agent or world"));
                }
                drop_note(&mut notes, "subject", "not one of: user, agent, world");
            }
        }
    }

    let mut confidence: Option<f64> = None;
    if let Some(value) = input.confidence {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            if !salvage {
                return Err(fatal(
                    "confidence is invalid: not a finite number in [0, 1]",
                ));
            }
            drop_note(&mut notes, "confidence", "not a finite number in [0, 1]");
        } else {
            confidence = Some(value);
        }
    }

    let mut tags: Option<Vec<String>> = None;
    if let Some(values) = &input.tags {
        let cleaned: Vec<String> = values
            .iter()
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty())
            .collect();
        if cleaned.len() != values.len() {
            if !salvage {
                return Err(fatal("tags is invalid: contained blank entries"));
            }
            drop_note(&mut notes, "tags", "contained blank entries");
        }
        if !cleaned.is_empty() {
            let mut set: Vec<String> = cleaned;
            set.sort();
            set.dedup();
            tags = Some(set);
        }
    }

    let mut sources: Option<Vec<ProvenanceSource>> = None;
    if let Some(values) = &input.sources {
        let kept: Vec<ProvenanceSource> = values
            .iter()
            .filter(|source| match (source.char_start, source.char_end) {
                (Some(start), Some(end)) => end > start,
                _ => true,
            })
            .cloned()
            .collect();
        if kept.len() != values.len() {
            if !salvage {
                return Err(fatal(
                    "sources is invalid: a quoted span was empty or inverted",
                ));
            }
            drop_note(&mut notes, "sources", "a quoted span was empty or inverted");
        }
        if !kept.is_empty() {
            sources = Some(kept);
        }
    }

    let mut derived_from: Option<Vec<String>> = None;
    if let Some(values) = &input.derived_from {
        let cited: Vec<String> = values
            .iter()
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        // A derived memory with no surviving citation is an unattributed
        // claim, and an unattributed claim is exactly what the field exists to
        // prevent.
        if cited.is_empty() {
            return Err(fatal(
                "derivedFrom, when supplied, must cite at least one memory",
            ));
        }
        let mut set = cited;
        set.sort();
        set.dedup();
        derived_from = Some(set);
    }

    let id = id_for(input, &created_at)?;
    let mut frontmatter = MemoryFrontmatter::new(
        id,
        category,
        created_at.clone(),
        created_at.clone(),
        source,
        namespace,
    );
    frontmatter.set("status", "active");
    frontmatter.set("observedAt", observed_at);
    frontmatter.set("contentHash", compute_hash(&content));
    if let Some(subject) = subject {
        frontmatter.set("subject", subject.as_str());
    }
    if let Some(confidence) = confidence {
        frontmatter.set("confidence", confidence);
    }
    if let Some(tags) = tags {
        frontmatter.set(
            "tags",
            Value::Array(tags.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(valid_at) = valid_at {
        frontmatter.set("valid_at", valid_at);
    }
    if let Some(invalid_at) = invalid_at {
        frontmatter.set("invalid_at", invalid_at);
    }
    if let Some(entity_ref) = &input.entity_ref {
        frontmatter.set("entityRef", entity_ref.clone());
    }
    if let Some(derived_from) = derived_from {
        frontmatter.set(
            "derivedFrom",
            Value::Array(derived_from.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(document_ref) = &input.document_ref {
        frontmatter.set("documentRef", document_ref.clone());
    }
    if let Some(chunk_hash) = &input.chunk_hash {
        frontmatter.set("chunkHash", chunk_hash.clone());
    }
    // Derived from the session so a later graph backfill has a thread axis;
    // without it, time edges are unrecoverable for anything written now.
    let thread_id = input
        .thread_id
        .clone()
        .unwrap_or_else(|| context.session_key.clone());
    frontmatter.set("threadId", thread_id);
    if let Some(agent) = &input.agent {
        frontmatter.set("agent", agent.clone());
    }
    if let Some(actor) = &input.actor
        && let Ok(val) = serde_json::to_value(actor)
    {
        frontmatter.set("actor", val);
    }
    if let Some(workspace) = &input.workspace {
        frontmatter.set("workspace", workspace.clone());
    }
    if let Some(attributes) = &input.structured_attributes {
        frontmatter.set(
            "structuredAttributes",
            Value::Object(
                attributes
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            ),
        );
    }
    if let Some(ids) = input.source_turn_ids.as_ref().filter(|ids| !ids.is_empty()) {
        frontmatter.set(
            "sourceTurnIds",
            Value::Array(ids.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(importance) = &input.importance {
        frontmatter.set(
            "importance",
            Value::Object(
                vec![
                    ("score".to_owned(), num(importance.score)),
                    (
                        "level".to_owned(),
                        Value::String(importance.level.as_str().to_owned()),
                    ),
                    (
                        "reasons".to_owned(),
                        Value::Array(
                            importance
                                .reasons
                                .iter()
                                .map(|reason| Value::String(reason.clone()))
                                .collect(),
                        ),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
        );
    }
    if let Some(sources) = sources {
        frontmatter.set(
            "sources",
            serde_json::to_string(&sources).map_or(Value::Null, |raw| {
                serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)
            }),
        );
    }
    if let Some(links) = &input.links {
        let kept: Vec<_> = links
            .iter()
            .filter(|link| vocab.is_link(&link.kind))
            .collect();
        if kept.len() != links.len() {
            if !salvage {
                return Err(fatal("links is invalid: contained an unknown link kind"));
            }
            drop_note(&mut notes, "links", "contained an unknown link kind");
        }
        if !kept.is_empty() || links.is_empty() {
            frontmatter.set(
                "links",
                serde_json::to_string(&kept).map_or(Value::Null, |raw| {
                    serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)
                }),
            );
        }
    }
    if let Some(supersedes) = &input.supersedes {
        frontmatter.set("supersedes", supersedes.clone());
    }

    Ok(SealedMemoryEnvelope {
        frontmatter,
        content,
        salvage_notes: notes,
    })
}

/// `sealedToMemoryWrite`.
#[must_use]
pub fn sealed_to_memory_write(envelope: &SealedMemoryEnvelope) -> MemoryWrite {
    MemoryWrite {
        frontmatter: envelope.frontmatter.clone(),
        content: envelope.content.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::importance::score_importance_in;
    use crate::core::vocab::{FIXTURE, extended};

    fn vocab_with(name: &str, base_importance: f64) -> Vocabulary {
        extended(&[(name, base_importance)], &[], &[])
    }

    #[test]
    fn a_custom_category_is_written_under_its_vocabulary_and_refused_under_the_builtin_one() {
        let mut custom = input("a durable fact");
        custom.category = "fix_pattern".to_owned();
        let sealed = compose_memory_envelope_in(
            &custom,
            &context(),
            ComposeOptions::default(),
            &vocab_with("fix_pattern", 0.7),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(sealed.frontmatter.category_name(), Some("fix_pattern"));

        let refused =
            compose_memory_envelope_in(&custom, &context(), ComposeOptions::default(), &FIXTURE);
        let message = refused.map_or_else(|error| error.message, |_| String::new());
        assert!(
            message.starts_with("category must be one of: fact, decision"),
            "{message}"
        );
    }

    #[test]
    fn an_open_vocabulary_seals_undeclared_categories_and_links() {
        let vocab = Vocabulary::default();
        let mut write = input("a plain statement with no scoring signals");
        write.category = "local_note".to_owned();
        write.links = Some(vec![MemoryLink::new("rests_on", "m2")]);
        let sealed =
            compose_memory_envelope_in(&write, &context(), ComposeOptions::default(), &vocab)
                .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(sealed.frontmatter.category_name(), Some("local_note"));
        assert_eq!(
            sealed.frontmatter.get("links"),
            Some(&serde_json::json!([
                {"kind": "rests_on", "targetId": "m2"}
            ]))
        );
        let score = score_importance_in(&write.content, &write.category, &vocab, &[]);
        assert_eq!(score.score, 0.4);
        assert_eq!(score.reasons, ["category local_note"]);

        write.category = "not-a-category".to_owned();
        assert!(
            score_importance_in(&write.content, &write.category, &vocab, &[])
                .reasons
                .is_empty()
        );
        let invalid =
            compose_memory_envelope_in(&write, &context(), ComposeOptions::default(), &vocab);
        assert!(invalid.is_err_and(|err| err.message.starts_with("category must start")));
    }

    #[test]
    fn a_write_records_the_workspace_it_came_from() {
        let mut here = input("a durable fact");
        here.workspace = Some("atlas".to_owned());
        let sealed =
            compose_memory_envelope_in(&here, &context(), ComposeOptions::default(), &FIXTURE)
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            sealed.frontmatter.get("workspace").and_then(Value::as_str),
            Some("atlas")
        );
        let plain = compose_memory_envelope_in(
            &input("a durable fact"),
            &context(),
            ComposeOptions::default(),
            &FIXTURE,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert!(plain.frontmatter.get("workspace").is_none());
    }

    #[test]
    fn the_refusal_lists_the_extra_categories_after_the_builtin_ones() {
        let mut bad = input("a durable fact");
        bad.category = "vibe".to_owned();
        let refused = compose_memory_envelope_in(
            &bad,
            &context(),
            ComposeOptions::default(),
            &vocab_with("gotcha", 0.6),
        );
        let message = refused.map_or_else(|error| error.message, |_| String::new());
        assert!(message.ends_with("correction, gotcha"), "{message}");
    }

    fn input(content: &str) -> MemoryWriteInput {
        MemoryWriteInput {
            content: content.to_owned(),
            category: "fact".to_owned(),
            source: "observe".to_owned(),
            namespace: "main".to_owned(),
            ..MemoryWriteInput::default()
        }
    }

    fn context() -> EnvelopeContext {
        EnvelopeContext {
            now: "2026-03-01T10:00:00.000Z".to_owned(),
            session_key: "s1".to_owned(),
        }
    }

    #[test]
    fn a_minimal_write_carries_the_identity_fields_and_a_content_hash_id() {
        let envelope = compose_memory_envelope_in(
            &input("a durable fact"),
            &context(),
            ComposeOptions::default(),
            &FIXTURE,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let id = envelope.frontmatter.id().unwrap_or_default();
        assert!(id.starts_with("mem-"));
        assert_eq!(id.len(), 28);
        assert_eq!(envelope.frontmatter.category_name(), Some("fact"));
        assert_eq!(envelope.content, "a durable fact");
        assert_eq!(
            envelope.frontmatter.get("threadId").and_then(Value::as_str),
            Some("s1")
        );
        assert_eq!(
            envelope
                .frontmatter
                .get("observedAt")
                .and_then(Value::as_str),
            Some("2026-03-01T10:00:00.000Z")
        );
    }

    #[test]
    fn identity_fields_are_fatal_in_both_modes() {
        let mut empty = input("   ");
        empty.id = None;
        for salvage in [false, true] {
            let error = compose_memory_envelope_in(
                &empty,
                &context(),
                ComposeOptions { salvage },
                &FIXTURE,
            )
            .err()
            .unwrap_or_else(|| panic!("refused"));
            assert_eq!(error.message, "content must not be empty");
        }
        let mut bad_category = input("a fact");
        bad_category.category = "vibe".to_owned();
        let error = compose_memory_envelope_in(
            &bad_category,
            &context(),
            ComposeOptions { salvage: true },
            &FIXTURE,
        )
        .err()
        .unwrap_or_else(|| panic!("refused"));
        assert!(
            error.message.starts_with("category must be one of:"),
            "{}",
            error.message
        );
    }

    #[test]
    fn unknown_links_are_refused_or_dropped() {
        let mut input = input("a durable fact");
        input.links = Some(vec![
            MemoryLink {
                kind: "about".to_owned(),
                target_id: "m1".to_owned(),
                label: None,
                weight: None,
            },
            MemoryLink {
                kind: "supports".to_owned(),
                target_id: "m2".to_owned(),
                label: None,
                weight: None,
            },
        ]);
        let strict =
            compose_memory_envelope_in(&input, &context(), ComposeOptions::default(), &FIXTURE);
        assert!(strict.is_err_and(|error| error.message.contains("unknown link kind")));
        let kept = compose_memory_envelope_in(
            &input,
            &context(),
            ComposeOptions { salvage: true },
            &FIXTURE,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(kept.salvage_notes.len(), 1);
        assert_eq!(
            kept.frontmatter.get("links"),
            Some(&serde_json::json!([
                {"kind": "supports", "targetId": "m2"}
            ]))
        );
    }

    #[test]
    fn salvage_drops_optional_fields_and_names_them() {
        let mut input = input("a durable fact");
        input.subject = Some("robot".to_owned());
        input.confidence = Some(2.0);
        input.tags = Some(vec![" a ".to_owned(), "  ".to_owned(), "b".to_owned()]);
        input.observed_at = Some("not a date".to_owned());
        input.sources = Some(vec![ProvenanceSource {
            session_key: "s1".to_owned(),
            turn_id: None,
            observed_at: "2026-03-01T10:00:00.000Z".to_owned(),
            quote: "a".to_owned(),
            char_start: Some(4),
            char_end: Some(2),
            origin: crate::core::types::SourceOrigin::default(),
        }]);
        let envelope = compose_memory_envelope_in(
            &input,
            &context(),
            ComposeOptions { salvage: true },
            &FIXTURE,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(envelope.frontmatter.get("subject"), None);
        assert_eq!(envelope.frontmatter.get("confidence"), None);
        assert_eq!(envelope.frontmatter.get("sources"), None);
        assert_eq!(
            envelope.frontmatter.get("tags").and_then(Value::as_array),
            Some(&vec![
                Value::String("a".to_owned()),
                Value::String("b".to_owned())
            ])
        );
        assert_eq!(
            envelope.salvage_notes.len(),
            5,
            "{:?}",
            envelope.salvage_notes
        );
        assert!(
            envelope
                .salvage_notes
                .iter()
                .all(|note| note.starts_with("dropped ") && !note.contains("robot"))
        );
        // Strict mode refuses the first one it meets.
        let error =
            compose_memory_envelope_in(&input, &context(), ComposeOptions::default(), &FIXTURE)
                .err()
                .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            error.message,
            "observedAt is invalid: not a parseable timestamp"
        );
    }

    #[test]
    fn intervals_and_provenance_carry_through() {
        let mut input = input("a durable fact about the system");
        input.valid_at = Some("2026-01-01T00:00:00.000Z".to_owned());
        input.invalid_at = Some("2026-02-01T00:00:00.000Z".to_owned());
        input.importance = Some(score_importance_in(
            "a durable fact about the system",
            "fact",
            &FIXTURE,
            &[],
        ));
        input.structured_attributes = Some(vec![("team".to_owned(), "core".to_owned())]);
        input.sources = Some(vec![ProvenanceSource {
            session_key: "s1".to_owned(),
            turn_id: None,
            observed_at: "2026-03-01T10:00:00.000Z".to_owned(),
            quote: "a durable fact".to_owned(),
            char_start: None,
            char_end: None,
            origin: crate::core::types::SourceOrigin::default(),
        }]);
        let envelope = compose_memory_envelope_in(
            &input,
            &context(),
            ComposeOptions { salvage: true },
            &FIXTURE,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            envelope.frontmatter.get("valid_at").and_then(Value::as_str),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(
            envelope
                .frontmatter
                .get("invalid_at")
                .and_then(Value::as_str),
            Some("2026-02-01T00:00:00.000Z")
        );
        assert!(envelope.frontmatter.get("importance").is_some());
        assert_eq!(
            envelope
                .frontmatter
                .get("structuredAttributes")
                .and_then(Value::as_object),
            Some(&serde_json::Map::from_iter([(
                "team".to_owned(),
                Value::String("core".to_owned())
            )]))
        );
        assert!(envelope.frontmatter.get("sources").is_some());

        let mut inverted = input;
        inverted.valid_at = Some("2026-02-01T00:00:00.000Z".to_owned());
        inverted.invalid_at = Some("2026-01-01T00:00:00.000Z".to_owned());
        let error = compose_memory_envelope_in(
            &inverted,
            &context(),
            ComposeOptions { salvage: true },
            &FIXTURE,
        )
        .err()
        .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "invalidAt must be strictly after validAt");
    }
}
