//! The memory domain types.
//!
//! `MemoryFrontmatter` is backed by the parsed field map rather than typed
//! fields, because that is what the Node parser is: it checks the six required
//! strings and accepts any JSON value for every other key. A record's unknown
//! keys must survive a read/write round trip (`heatScore`/`decayScore` are the
//! recorded case), and a wrongly-shaped known key must not fail a parse that
//! Node accepted. Typed accessors read the keys the domain logic asks about
//! and answer `None` for anything else; `get`/`entries` reach the rest.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use serde_json::Value;

/// The keys `parse_memory` requires to be non-empty strings.
pub const REQUIRED_FIELDS: [&str; 6] = [
    "id",
    "category",
    "created",
    "updated",
    "source",
    "namespace",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryCategory {
    Fact,
    Decision,
    Preference,
    Commitment,
    Relationship,
    Principle,
    Moment,
    Skill,
    Procedure,
    Correction,
}

impl MemoryCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            MemoryCategory::Fact => "fact",
            MemoryCategory::Decision => "decision",
            MemoryCategory::Preference => "preference",
            MemoryCategory::Commitment => "commitment",
            MemoryCategory::Relationship => "relationship",
            MemoryCategory::Principle => "principle",
            MemoryCategory::Moment => "moment",
            MemoryCategory::Skill => "skill",
            MemoryCategory::Procedure => "procedure",
            MemoryCategory::Correction => "correction",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "fact" => MemoryCategory::Fact,
            "decision" => MemoryCategory::Decision,
            "preference" => MemoryCategory::Preference,
            "commitment" => MemoryCategory::Commitment,
            "relationship" => MemoryCategory::Relationship,
            "principle" => MemoryCategory::Principle,
            "moment" => MemoryCategory::Moment,
            "skill" => MemoryCategory::Skill,
            "procedure" => MemoryCategory::Procedure,
            "correction" => MemoryCategory::Correction,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    Active,
    Superseded,
    Archived,
    Forgotten,
}

impl MemoryStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            MemoryStatus::Active => "active",
            MemoryStatus::Superseded => "superseded",
            MemoryStatus::Archived => "archived",
            MemoryStatus::Forgotten => "forgotten",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "active" => MemoryStatus::Active,
            "superseded" => MemoryStatus::Superseded,
            "archived" => MemoryStatus::Archived,
            "forgotten" => MemoryStatus::Forgotten,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemorySubject {
    User,
    Agent,
    World,
}

impl MemorySubject {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            MemorySubject::User => "user",
            MemorySubject::Agent => "agent",
            MemorySubject::World => "world",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user" => MemorySubject::User,
            "agent" => MemorySubject::Agent,
            "world" => MemorySubject::World,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportanceLevel {
    Low,
    Medium,
    High,
    Critical,
}

impl ImportanceLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ImportanceLevel::Low => "low",
            ImportanceLevel::Medium => "medium",
            ImportanceLevel::High => "high",
            ImportanceLevel::Critical => "critical",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "low" => ImportanceLevel::Low,
            "medium" => ImportanceLevel::Medium,
            "high" => ImportanceLevel::High,
            "critical" => ImportanceLevel::Critical,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryLinkKind {
    Supports,
    Contradicts,
    Elaborates,
    Corrects,
    /// A caller-named relation between two memories; the link carries its label.
    Relation,
}

impl MemoryLinkKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            MemoryLinkKind::Supports => "supports",
            MemoryLinkKind::Contradicts => "contradicts",
            MemoryLinkKind::Elaborates => "elaborates",
            MemoryLinkKind::Corrects => "corrects",
            MemoryLinkKind::Relation => "relation",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "supports" => MemoryLinkKind::Supports,
            "contradicts" => MemoryLinkKind::Contradicts,
            "elaborates" => MemoryLinkKind::Elaborates,
            "corrects" => MemoryLinkKind::Corrects,
            "relation" => MemoryLinkKind::Relation,
            _ => return None,
        })
    }
}

/// How a closure happened. `dependency` closures are import revisions (or a
/// contradiction an earlier engine resolved), never retractions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupersessionCause {
    Direct,
    Correction,
    Dependency,
}

impl SupersessionCause {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SupersessionCause::Direct => "direct",
            SupersessionCause::Correction => "correction",
            SupersessionCause::Dependency => "dependency",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "direct" => SupersessionCause::Direct,
            "correction" => SupersessionCause::Correction,
            "dependency" => SupersessionCause::Dependency,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportanceScore {
    pub score: f64,
    pub level: ImportanceLevel,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceSource {
    pub session_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub observed_at: String,
    /// Empty when a direct write cites a source without quoting it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quote: String,
    /// Half-open span into the source turn: [charStart, charEnd).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub char_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub char_end: Option<u64>,
    /// What a direct write said about where the claim came from. Extraction
    /// leaves these absent.
    #[serde(flatten)]
    pub origin: SourceOrigin,
}

/// The caller-described origin of a source: what it is and where to find it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceOrigin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLink {
    pub kind: MemoryLinkKind,
    pub target_id: String,
    /// The relation's name; required on a `relation` link, absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// How much the edge is worth, in [0, 1]; the kind's weight when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
}

impl MemoryLink {
    #[must_use]
    pub fn new(kind: MemoryLinkKind, target_id: impl Into<String>) -> Self {
        Self {
            kind,
            target_id: target_id.into(),
            label: None,
            weight: None,
        }
    }
}

/// How often a later observed fact restated a claim the store already held.
/// `count` is monotonic, `firstSeen` is set on the first bump and never moves,
/// and `lastSeen` is the most recent bump.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecurrence {
    pub count: u64,
    pub first_seen: String,
    pub last_seen: String,
}

/// A memory record's frontmatter: the six required strings plus any key the
/// writer or a foreign file carried, in key order.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryFrontmatter {
    fields: BTreeMap<String, Value>,
}

impl MemoryFrontmatter {
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        category: MemoryCategory,
        created: impl Into<String>,
        updated: impl Into<String>,
        source: impl Into<String>,
        namespace: impl Into<String>,
    ) -> Self {
        Self::new_named(id, category.as_str(), created, updated, source, namespace)
    }

    #[must_use]
    pub fn new_named(
        id: impl Into<String>,
        category: &str,
        created: impl Into<String>,
        updated: impl Into<String>,
        source: impl Into<String>,
        namespace: impl Into<String>,
    ) -> Self {
        let mut fields = BTreeMap::new();
        fields.insert("id".to_owned(), Value::String(id.into()));
        fields.insert("category".to_owned(), Value::String(category.to_owned()));
        fields.insert("created".to_owned(), Value::String(created.into()));
        fields.insert("updated".to_owned(), Value::String(updated.into()));
        fields.insert("source".to_owned(), Value::String(source.into()));
        fields.insert("namespace".to_owned(), Value::String(namespace.into()));
        Self { fields }
    }

    /// Builds the record from parsed entries; a later duplicate key wins, as
    /// `JSON.parse` would have it.
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Value)>) -> Self {
        let mut fields = BTreeMap::new();
        for (key, value) in entries {
            fields.insert(key, value);
        }
        Self { fields }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.get(key)
    }

    /// Sets a key. A field is absent by not setting it; `remove` clears one —
    /// there is no `undefined` value to write.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        self.fields.insert(key.into(), value.into());
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.fields.remove(key)
    }

    /// Equal apart from the use counters a recall bumps after answering.
    #[must_use]
    pub fn same_ignoring_use(&self, other: &Self) -> bool {
        let used = |k: &str| k == "accessCount" || k == "lastAccessed";
        self.fields
            .iter()
            .filter(|(k, _)| !used(k))
            .eq(other.fields.iter().filter(|(k, _)| !used(k)))
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.fields.iter().map(|(key, value)| (key.as_str(), value))
    }

    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.text("id")
    }

    /// The parsed category; a file carrying an unknown category string reads
    /// as `None` rather than failing, matching the Node parser's tolerance.
    #[must_use]
    pub fn category(&self) -> Option<MemoryCategory> {
        self.text("category").and_then(MemoryCategory::parse)
    }

    #[must_use]
    pub fn category_name(&self) -> Option<&str> {
        self.text("category")
    }

    #[must_use]
    pub fn created(&self) -> Option<&str> {
        self.text("created")
    }

    /// The parsed status; an absent or unknown status reads as `None`, which
    /// the predicates treat as active.
    #[must_use]
    pub fn status(&self) -> Option<MemoryStatus> {
        self.text("status").and_then(MemoryStatus::parse)
    }

    #[must_use]
    pub fn valid_at(&self) -> Option<&str> {
        self.text("valid_at")
    }

    #[must_use]
    pub fn invalid_at(&self) -> Option<&str> {
        self.text("invalid_at")
    }

    #[must_use]
    pub fn superseded_at(&self) -> Option<&str> {
        self.text("supersededAt")
    }

    #[must_use]
    pub fn superseded_by(&self) -> Option<&str> {
        self.text("supersededBy")
    }

    #[must_use]
    pub fn supersession_cause(&self) -> Option<SupersessionCause> {
        self.text("supersessionCause")
            .and_then(SupersessionCause::parse)
    }

    #[must_use]
    pub fn forgotten_at(&self) -> Option<&str> {
        self.text("forgottenAt")
    }

    #[must_use]
    pub fn archived_at(&self) -> Option<&str> {
        self.text("archivedAt")
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.fields.get(key).and_then(Value::as_str)
    }
}

/// A record as a backend hands it out: the opaque handle, the frontmatter and
/// the body.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryFile {
    /// Backend-defined handle, stable across reads; nothing outside storage
    /// may parse it for structure.
    pub locator: String,
    pub frontmatter: MemoryFrontmatter,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryWrite {
    pub frontmatter: MemoryFrontmatter,
    pub content: String,
}

pub const PROTECTED_CATEGORIES: [MemoryCategory; 5] = [
    MemoryCategory::Decision,
    MemoryCategory::Principle,
    MemoryCategory::Commitment,
    MemoryCategory::Preference,
    MemoryCategory::Procedure,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::num;

    #[test]
    fn use_counters_do_not_make_a_frontmatter_different() {
        let a = MemoryFrontmatter::from_entries([("id".to_owned(), Value::from("m"))]);
        let mut used = a.clone();
        used.set("accessCount", 3.0);
        used.set("lastAccessed", "2026-01-01T00:00:00.000Z");
        assert!(a.same_ignoring_use(&used));
        used.set("status", "archived");
        assert!(!a.same_ignoring_use(&used));
    }

    fn frontmatter() -> MemoryFrontmatter {
        MemoryFrontmatter::new(
            "mem-1",
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "default",
        )
    }

    fn to_json<T: serde::Serialize>(value: &T) -> String {
        match serde_json::to_string(value) {
            Ok(text) => text,
            Err(error) => panic!("serialization failed: {error}"),
        }
    }

    #[test]
    fn the_constructor_writes_the_six_required_fields() {
        let fm = frontmatter();
        for key in REQUIRED_FIELDS {
            assert!(fm.get(key).is_some(), "{key} should be present");
        }
        assert_eq!(fm.id(), Some("mem-1"));
        assert_eq!(fm.category(), Some(MemoryCategory::Fact));
        assert_eq!(fm.created(), Some("2026-03-01T00:00:00.000Z"));
    }

    #[test]
    fn set_get_remove_and_sorted_entries() {
        let mut fm = frontmatter();
        fm.set("tags", Value::Array(vec!["a".into(), "b".into()]));
        fm.set("confidence", 0.5);
        assert_eq!(
            fm.entries().map(|(key, _)| key).collect::<Vec<_>>(),
            [
                "category",
                "confidence",
                "created",
                "id",
                "namespace",
                "source",
                "tags",
                "updated",
            ]
        );
        assert_eq!(fm.remove("confidence"), Some(num(0.5)));
        assert_eq!(fm.get("confidence"), None);
        assert_eq!(fm.remove("confidence"), None);
    }

    #[test]
    fn a_field_is_absent_by_not_setting_it_and_remove_clears_one() {
        let mut fm = frontmatter();
        fm.set("supersededBy", "mem-2");
        assert_eq!(fm.superseded_by(), Some("mem-2"));
        fm.remove("supersededBy");
        assert!(fm.superseded_by().is_none());
        assert!(fm.get("supersededBy").is_none());
    }

    #[test]
    fn a_wrongly_shaped_known_key_reads_as_none_but_survives_a_round_trip() {
        let mut fm = frontmatter();
        fm.set("status", num(42.0));
        assert_eq!(fm.status(), None);
        assert_eq!(fm.get("status"), Some(&num(42.0)));
        fm.set("category", "widget");
        assert_eq!(fm.category(), None);
        assert_eq!(
            fm.get("category"),
            Some(&Value::String("widget".to_owned()))
        );
    }

    #[test]
    fn optional_accessors_read_their_wire_keys() {
        let mut fm = frontmatter();
        fm.set("status", "superseded");
        fm.set("valid_at", "2026-03-01T00:00:00.000Z");
        fm.set("invalid_at", "2026-06-01T00:00:00.000Z");
        fm.set("supersededAt", "2026-06-02T00:00:00.000Z");
        fm.set("supersededBy", "mem-2");
        fm.set("supersessionCause", "correction");
        fm.set("forgottenAt", "2026-07-01T00:00:00.000Z");
        fm.set("archivedAt", "2026-08-01T00:00:00.000Z");
        assert_eq!(fm.status(), Some(MemoryStatus::Superseded));
        assert_eq!(fm.valid_at(), Some("2026-03-01T00:00:00.000Z"));
        assert_eq!(fm.invalid_at(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!(fm.superseded_at(), Some("2026-06-02T00:00:00.000Z"));
        assert_eq!(fm.superseded_by(), Some("mem-2"));
        assert_eq!(fm.supersession_cause(), Some(SupersessionCause::Correction));
        assert_eq!(fm.forgotten_at(), Some("2026-07-01T00:00:00.000Z"));
        assert_eq!(fm.archived_at(), Some("2026-08-01T00:00:00.000Z"));
    }

    #[test]
    fn enum_parsing_round_trips_and_refuses_unknown_names() {
        let categories = [
            MemoryCategory::Fact,
            MemoryCategory::Decision,
            MemoryCategory::Preference,
            MemoryCategory::Commitment,
            MemoryCategory::Relationship,
            MemoryCategory::Principle,
            MemoryCategory::Moment,
            MemoryCategory::Skill,
            MemoryCategory::Procedure,
            MemoryCategory::Correction,
        ];
        for category in categories {
            assert_eq!(MemoryCategory::parse(category.as_str()), Some(category));
        }
        assert_eq!(MemoryCategory::parse("widget"), None);

        for status in [
            MemoryStatus::Active,
            MemoryStatus::Superseded,
            MemoryStatus::Archived,
            MemoryStatus::Forgotten,
        ] {
            assert_eq!(MemoryStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(MemoryStatus::parse("bogus"), None);

        for subject in [
            MemorySubject::User,
            MemorySubject::Agent,
            MemorySubject::World,
        ] {
            assert_eq!(MemorySubject::parse(subject.as_str()), Some(subject));
        }
        for level in [
            ImportanceLevel::Low,
            ImportanceLevel::Medium,
            ImportanceLevel::High,
            ImportanceLevel::Critical,
        ] {
            assert_eq!(ImportanceLevel::parse(level.as_str()), Some(level));
        }
        for kind in [
            MemoryLinkKind::Supports,
            MemoryLinkKind::Contradicts,
            MemoryLinkKind::Elaborates,
            MemoryLinkKind::Corrects,
            MemoryLinkKind::Relation,
        ] {
            assert_eq!(MemoryLinkKind::parse(kind.as_str()), Some(kind));
        }
        for cause in [
            SupersessionCause::Direct,
            SupersessionCause::Correction,
            SupersessionCause::Dependency,
        ] {
            assert_eq!(SupersessionCause::parse(cause.as_str()), Some(cause));
        }
        assert_eq!(SupersessionCause::parse("merge"), None);
    }

    #[test]
    fn the_wire_spellings_are_the_lowercase_names() {
        assert_eq!(to_json(&MemoryStatus::Superseded), "\"superseded\"");
        assert_eq!(to_json(&MemoryCategory::Correction), "\"correction\"");
        assert_eq!(to_json(&SupersessionCause::Dependency), "\"dependency\"");
    }

    #[test]
    fn the_wire_shapes_use_the_camel_case_keys_the_node_types_carry() {
        let source = ProvenanceSource {
            session_key: "s1".to_owned(),
            turn_id: Some("t1".to_owned()),
            observed_at: "2026-03-01T00:00:00.000Z".to_owned(),
            quote: "q".to_owned(),
            char_start: Some(1),
            char_end: Some(2),
            origin: SourceOrigin::default(),
        };
        assert_eq!(
            to_json(&source),
            "{\"sessionKey\":\"s1\",\"turnId\":\"t1\",\"observedAt\":\"2026-03-01T00:00:00.000Z\",\"quote\":\"q\",\"charStart\":1,\"charEnd\":2}"
        );

        let importance = ImportanceScore {
            score: 0.5,
            level: ImportanceLevel::High,
            reasons: vec!["decision".to_owned()],
        };
        assert_eq!(
            to_json(&importance),
            "{\"score\":0.5,\"level\":\"high\",\"reasons\":[\"decision\"]}"
        );

        let recurrence = MemoryRecurrence {
            count: 2,
            first_seen: "2026-03-01T00:00:00.000Z".to_owned(),
            last_seen: "2026-04-01T00:00:00.000Z".to_owned(),
        };
        assert_eq!(
            to_json(&recurrence),
            "{\"count\":2,\"firstSeen\":\"2026-03-01T00:00:00.000Z\",\"lastSeen\":\"2026-04-01T00:00:00.000Z\"}"
        );

        let link = MemoryLink::new(MemoryLinkKind::Corrects, "mem-2");
        assert_eq!(
            to_json(&link),
            "{\"kind\":\"corrects\",\"targetId\":\"mem-2\"}"
        );
    }

    #[test]
    fn a_written_source_and_a_labelled_link_carry_their_extra_keys() {
        let source = ProvenanceSource {
            session_key: "direct".to_owned(),
            turn_id: None,
            observed_at: "2026-03-01T00:00:00.000Z".to_owned(),
            quote: String::new(),
            char_start: None,
            char_end: None,
            origin: SourceOrigin {
                kind: Some("slack".to_owned()),
                url: Some("https://example.test/m/1".to_owned()),
                ..SourceOrigin::default()
            },
        };
        let raw = to_json(&source);
        assert_eq!(
            raw,
            "{\"sessionKey\":\"direct\",\"observedAt\":\"2026-03-01T00:00:00.000Z\",\"kind\":\"slack\",\"url\":\"https://example.test/m/1\"}"
        );
        let back: ProvenanceSource =
            serde_json::from_str(&raw).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(back, source);

        let link = MemoryLink {
            label: Some("rests_on".to_owned()),
            weight: Some(0.4),
            ..MemoryLink::new(MemoryLinkKind::Relation, "mem-2")
        };
        assert_eq!(
            to_json(&link),
            "{\"kind\":\"relation\",\"targetId\":\"mem-2\",\"label\":\"rests_on\",\"weight\":0.4}"
        );
    }

    #[test]
    fn protected_categories_are_the_five_the_store_guards() {
        assert_eq!(
            PROTECTED_CATEGORIES,
            [
                MemoryCategory::Decision,
                MemoryCategory::Principle,
                MemoryCategory::Commitment,
                MemoryCategory::Preference,
                MemoryCategory::Procedure,
            ]
        );
    }
}
