use crate::core::content_hash::compute_hash;
use crate::core::json::num;
use crate::core::types::{
    ImportanceScore, MemoryFrontmatter, MemoryLink, MemoryOrigin, MemoryStatus, MemorySubject,
    MemoryWrite, ProvenanceSource,
};
use crate::core::vocab::{NAME_MAX, Vocabulary};
use serde_json::Value;

pub const TASK_TTL_DAYS: i64 = 3;
pub const TASK_TTL_MS: f64 = (TASK_TTL_DAYS * 24 * 60 * 60 * 1000) as f64;

#[must_use]
pub fn has_task_tag(tags: &[String]) -> bool {
    tags.iter().any(|tag| {
        let trimmed = tag.trim();
        trimmed.len() > 5
            && trimmed
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("task:"))
    })
}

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
    pub workspace: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub importance: Option<ImportanceScore>,
    pub sources: Option<Vec<ProvenanceSource>>,
    pub links: Option<Vec<MemoryLink>>,
    pub supersedes: Option<String>,
    pub derived_from: Option<Vec<String>>,
    pub actor: Option<crate::core::access::Actor>,
    pub origin: Option<MemoryOrigin>,
    pub status: Option<MemoryStatus>,
    pub scope: Option<String>,
    pub corroborations: Option<Vec<String>>,
    pub consolidated: bool,
}

#[derive(Clone, Debug)]
pub struct EnvelopeContext {
    pub now: String,
    pub session_key: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SealedMemoryEnvelope {
    pub frontmatter: MemoryFrontmatter,
    pub content: String,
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
    let mut seed = format!("{}\u{0}{created_at}\u{0}{}", input.namespace, input.content);
    if input.consolidated {
        seed.push_str("\u{0}consolidated");
        if let Some(df) = &input.derived_from {
            for src in df {
                seed.push('\u{0}');
                seed.push_str(src);
            }
        }
    }
    let hash = compute_hash(&seed);
    Ok(format!("mem-{}", &hash[..24]))
}

pub fn compose_memory_envelope_in(
    input: &MemoryWriteInput,
    context: &EnvelopeContext,
    vocab: &Vocabulary,
) -> Result<SealedMemoryEnvelope, EnvelopeError> {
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
    let explicit_invalid_at = match &input.invalid_at {
        None => None,
        Some(value) => Some(require_instant(value, "invalidAt")?),
    };

    let mut observed_at = context.now.clone();
    if let Some(value) = &input.observed_at {
        let trimmed = value.trim();
        if crate::core::temporal::parse_instant(trimmed).is_none() {
            return Err(fatal("observedAt is invalid: not a parseable timestamp"));
        }
        observed_at = trimmed.to_owned();
    }

    let mut subject: Option<MemorySubject> = None;
    if let Some(value) = &input.subject {
        let candidate = value.trim();
        subject = Some(
            MemorySubject::parse(candidate)
                .ok_or_else(|| fatal("subject is invalid: expected user, agent or world"))?,
        );
    }

    let mut confidence: Option<f64> = None;
    if let Some(value) = input.confidence {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(fatal(
                "confidence is invalid: not a finite number in [0, 1]",
            ));
        }
        confidence = Some(value);
    }

    let mut tags: Option<Vec<String>> = None;
    if let Some(values) = &input.tags {
        let cleaned: Vec<String> = values
            .iter()
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty())
            .collect();
        if cleaned.len() != values.len() {
            return Err(fatal("tags is invalid: contained blank entries"));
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
            return Err(fatal(
                "sources is invalid: a quoted span was empty or inverted",
            ));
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

    let scope = match &input.scope {
        None => None,
        Some(raw) => {
            let norm = raw.trim().to_ascii_lowercase();
            if !matches!(norm.as_str(), "user" | "workspace" | "org" | "task") {
                return Err(fatal(format!(
                    "scope must be 'user', 'workspace', 'org', or 'task', got {raw:?}"
                )));
            }
            Some(norm)
        }
    };
    let is_task_scoped =
        scope.as_deref() == Some("task") || tags.as_deref().is_some_and(has_task_tag);
    let invalid_at = match explicit_invalid_at {
        Some(explicit) => Some(explicit),
        None if is_task_scoped => crate::core::temporal::parse_instant(&created_at)
            .and_then(|ms| crate::core::temporal::iso_instant(ms + TASK_TTL_MS)),
        None => None,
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
    let effective_origin = input.origin.unwrap_or(MemoryOrigin::Explicit);
    let initial_status = match input.status {
        Some(status @ (MemoryStatus::Active | MemoryStatus::Candidate | MemoryStatus::Dormant)) => {
            status
        }
        Some(other) => {
            return Err(fatal(format!(
                "initial status must be active, candidate, or dormant, got {}",
                other.as_str()
            )));
        }
        None => match effective_origin {
            MemoryOrigin::Inferred => MemoryStatus::Candidate,
            MemoryOrigin::Explicit => MemoryStatus::Active,
        },
    };

    let id = id_for(input, &created_at)?;
    let mut frontmatter = MemoryFrontmatter::new(
        id,
        category,
        created_at.clone(),
        created_at.clone(),
        source,
        namespace,
    );
    frontmatter.set("status", initial_status.as_str());
    if let Some(origin) = input.origin {
        frontmatter.set("origin", origin.as_str());
    }
    if let Some(scope) = scope {
        frontmatter.set("scope", scope);
    }
    if initial_status == MemoryStatus::Candidate || input.corroborations.is_some() {
        let mut sessions = input.corroborations.clone().unwrap_or_else(|| {
            let key = input
                .thread_id
                .as_deref()
                .unwrap_or(&context.session_key)
                .trim();
            if key.is_empty() {
                Vec::new()
            } else {
                vec![key.to_owned()]
            }
        });
        sessions.sort();
        sessions.dedup();
        let count = sessions.len();
        frontmatter.set(
            "corroborations",
            Value::Array(sessions.into_iter().map(Value::String).collect()),
        );
        frontmatter.set("corroborationCount", Value::from(count as u64));
    }
    if input.consolidated {
        frontmatter.set("consolidated", true);
    }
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
        let normalized = crate::core::entity_alias::normalize_entity(entity_ref);
        if !normalized.is_empty() {
            frontmatter.set("entityRef", normalized);
        }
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
            serde_json::to_value(&sources).unwrap_or(Value::Null),
        );
    }
    if let Some(links) = &input.links {
        if links.iter().any(|link| !vocab.is_link(&link.kind)) {
            return Err(fatal("links is invalid: contained an unknown link kind"));
        }
        frontmatter.set("links", serde_json::to_value(links).unwrap_or(Value::Null));
    }
    if let Some(supersedes) = &input.supersedes {
        frontmatter.set("supersedes", supersedes.clone());
    }

    Ok(SealedMemoryEnvelope {
        frontmatter,
        content,
    })
}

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
        let sealed =
            compose_memory_envelope_in(&custom, &context(), &vocab_with("fix_pattern", 0.7))
                .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(sealed.frontmatter.category_name(), Some("fix_pattern"));

        let refused = compose_memory_envelope_in(&custom, &context(), &FIXTURE);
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
        let sealed = compose_memory_envelope_in(&write, &context(), &vocab)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(sealed.frontmatter.category_name(), Some("local_note"));
        assert_eq!(
            sealed.frontmatter.get("links"),
            Some(&serde_json::json!([
                {"kind": "rests_on", "targetId": "m2"}
            ]))
        );
        let score = score_importance_in(&write.content, &write.category, &vocab, &[]);
        assert_eq!(score.score, crate::core::vocab::DEFAULT_BASE_IMPORTANCE);
        assert_eq!(score.reasons, ["category local_note"]);

        write.category = "not-a-category".to_owned();
        assert!(
            score_importance_in(&write.content, &write.category, &vocab, &[])
                .reasons
                .is_empty()
        );
        let invalid = compose_memory_envelope_in(&write, &context(), &vocab);
        assert!(invalid.is_err_and(|err| err.message.starts_with("category must start")));
    }

    #[test]
    fn a_write_records_the_workspace_it_came_from() {
        let mut here = input("a durable fact");
        here.workspace = Some("atlas".to_owned());
        let sealed = compose_memory_envelope_in(&here, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            sealed.frontmatter.get("workspace").and_then(Value::as_str),
            Some("atlas")
        );
        let plain = compose_memory_envelope_in(&input("a durable fact"), &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(plain.frontmatter.get("workspace").is_none());
    }

    #[test]
    fn entity_ref_is_normalized_to_trimmed_lowercase_on_write() {
        let mut with_ref = input("a durable fact");
        with_ref.entity_ref = Some("  Project:Superaligned  ".to_owned());
        let sealed = compose_memory_envelope_in(&with_ref, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            sealed.frontmatter.get("entityRef").and_then(Value::as_str),
            Some("project:superaligned")
        );

        let mut blank_ref = input("a durable fact");
        blank_ref.entity_ref = Some("   ".to_owned());
        let blank_sealed = compose_memory_envelope_in(&blank_ref, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(blank_sealed.frontmatter.get("entityRef").is_none());
    }

    #[test]
    fn the_refusal_lists_the_extra_categories_after_the_builtin_ones() {
        let mut bad = input("a durable fact");
        bad.category = "vibe".to_owned();
        let refused = compose_memory_envelope_in(&bad, &context(), &vocab_with("gotcha", 0.6));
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
        let envelope = compose_memory_envelope_in(&input("a durable fact"), &context(), &FIXTURE)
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
    fn identity_fields_are_fatal() {
        let mut empty = input("   ");
        empty.id = None;
        let error = compose_memory_envelope_in(&empty, &context(), &FIXTURE)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "content must not be empty");
        let mut bad_category = input("a fact");
        bad_category.category = "vibe".to_owned();
        let error = compose_memory_envelope_in(&bad_category, &context(), &FIXTURE)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert!(
            error.message.starts_with("category must be one of:"),
            "{}",
            error.message
        );
    }

    #[test]
    fn unknown_links_are_refused() {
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
        let strict = compose_memory_envelope_in(&input, &context(), &FIXTURE);
        assert!(strict.is_err_and(|error| error.message.contains("unknown link kind")));
    }

    #[test]
    fn invalid_optional_fields_are_refused() {
        let mut bad_obs = input("a durable fact");
        bad_obs.observed_at = Some("not a date".to_owned());
        let error = compose_memory_envelope_in(&bad_obs, &context(), &FIXTURE)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(
            error.message,
            "observedAt is invalid: not a parseable timestamp"
        );

        let mut bad_subject = input("a durable fact");
        bad_subject.subject = Some("robot".to_owned());
        assert!(compose_memory_envelope_in(&bad_subject, &context(), &FIXTURE).is_err());

        let mut bad_conf = input("a durable fact");
        bad_conf.confidence = Some(2.0);
        assert!(compose_memory_envelope_in(&bad_conf, &context(), &FIXTURE).is_err());

        let mut bad_tags = input("a durable fact");
        bad_tags.tags = Some(vec![" a ".to_owned(), "  ".to_owned()]);
        assert!(compose_memory_envelope_in(&bad_tags, &context(), &FIXTURE).is_err());

        let mut bad_span = input("a durable fact");
        bad_span.sources = Some(vec![ProvenanceSource {
            session_key: "s1".to_owned(),
            turn_id: None,
            observed_at: "2026-03-01T10:00:00.000Z".to_owned(),
            quote: "a".to_owned(),
            char_start: Some(4),
            char_end: Some(2),
            origin: crate::core::types::SourceOrigin::default(),
        }]);
        assert!(compose_memory_envelope_in(&bad_span, &context(), &FIXTURE).is_err());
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
        let envelope = compose_memory_envelope_in(&input, &context(), &FIXTURE)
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
        let error = compose_memory_envelope_in(&inverted, &context(), &FIXTURE)
            .err()
            .unwrap_or_else(|| panic!("refused"));
        assert_eq!(error.message, "invalidAt must be strictly after validAt");
    }

    #[test]
    fn task_scoped_writes_default_invalid_at_to_three_days_after_created() {
        let mut by_scope = input("Merge ORB-785 PR after CI passes");
        by_scope.scope = Some("task".to_owned());
        let sealed = compose_memory_envelope_in(&by_scope, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(sealed.frontmatter.scope(), Some("task"));
        assert_eq!(
            sealed.frontmatter.invalid_at(),
            Some("2026-03-04T10:00:00.000Z")
        );

        let mut by_tag = input("After PR #84 merges, release v0.6.14");
        by_tag.tags = Some(vec!["task:pr#84".to_owned()]);
        let sealed_tag = compose_memory_envelope_in(&by_tag, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            sealed_tag.frontmatter.invalid_at(),
            Some("2026-03-04T10:00:00.000Z")
        );

        let mut explicit = input("Release after PR #84 merges");
        explicit.scope = Some("task".to_owned());
        explicit.tags = Some(vec!["task:pr#84".to_owned()]);
        explicit.invalid_at = Some("2026-03-02T12:00:00.000Z".to_owned());
        let sealed_explicit = compose_memory_envelope_in(&explicit, &context(), &FIXTURE)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            sealed_explicit.frontmatter.invalid_at(),
            Some("2026-03-02T12:00:00.000Z")
        );

        for durable in ["user", "workspace", "org"] {
            let mut write = input("Merge completed work to main");
            write.scope = Some(durable.to_owned());
            let sealed_durable = compose_memory_envelope_in(&write, &context(), &FIXTURE)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(sealed_durable.frontmatter.scope(), Some(durable));
            assert_eq!(
                sealed_durable.frontmatter.invalid_at(),
                None,
                "durable scope {durable} must not get a default invalid_at"
            );
        }

        let mut bad_scope = input("Bad scope");
        bad_scope.scope = Some("ephemeral".to_owned());
        let err = compose_memory_envelope_in(&bad_scope, &context(), &FIXTURE)
            .err()
            .unwrap_or_else(|| panic!("expected invalid scope error"));
        assert!(
            err.message
                .starts_with("scope must be 'user', 'workspace', 'org', or 'task'"),
            "{}",
            err.message
        );
    }
}
