use std::collections::HashSet;

use crate::core::graph::types::{RELATION, SUPERSEDES};

pub const NAME_MAX: usize = 64;
pub const DEFAULT_BASE_IMPORTANCE: f64 = 0.35;

#[must_use]
pub fn default_decay_days(category: &str) -> Option<f64> {
    match category.trim().to_ascii_lowercase().as_str() {
        "principle" | "preference" | "correction" | "decision" | "gotcha" | "skill" => None,
        "moment" => Some(7.0),
        "commitment" => Some(30.0),
        "fact" => Some(60.0),
        "relationship" => Some(180.0),
        "procedure" => Some(365.0),
        _ => Some(30.0),
    }
}

#[must_use]
pub fn default_dormancy_days(category: &str) -> Option<f64> {
    match category.trim().to_ascii_lowercase().as_str() {
        "moment" => Some(14.0),
        "commitment" => Some(45.0),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CategoryDef {
    pub name: String,
    pub base_importance: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityDef {
    pub prefix: String,
    pub actor: bool,
    pub dashed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeRole {
    Mention,
    Thread,
    Contradiction,
    Link,
    Label,
}

impl EdgeRole {
    fn is_raw_link(self) -> bool {
        matches!(self, Self::Link | Self::Contradiction)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EdgeDef {
    pub name: String,
    pub weight: f64,
    pub timeless: bool,
    pub role: EdgeRole,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vocabulary {
    categories: Vec<CategoryDef>,
    fallback: String,
    entities: Vec<EntityDef>,
    fallback_entity: Option<String>,
    edges: Vec<EdgeDef>,
}

#[must_use]
pub fn valid_name(name: &str, max: usize) -> bool {
    let mut chars = name.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    head_ok
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= max
}

fn valid_prefix(prefix: &str) -> bool {
    !prefix.is_empty()
        && !prefix.starts_with('-')
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn in_unit(x: f64) -> bool {
    (0.0..=1.0).contains(&x)
}

impl Vocabulary {
    pub fn new(
        categories: Vec<CategoryDef>,
        fallback: &str,
        entities: Vec<EntityDef>,
        edges: Vec<EdgeDef>,
    ) -> Result<Self, String> {
        let mut seen: HashSet<&str> = HashSet::new();
        for def in &categories {
            if !valid_name(&def.name, NAME_MAX) {
                return Err(format!(
                    "category name {:?} must be lowercase letters, digits and underscores, start with a letter and be at most {NAME_MAX} characters",
                    def.name
                ));
            }
            if !seen.insert(def.name.as_str()) {
                return Err(format!("category {} is defined twice", def.name));
            }
            if !in_unit(def.base_importance) {
                return Err(format!(
                    "category {} base_importance must be between 0 and 1",
                    def.name
                ));
            }
        }
        if !(seen.contains(fallback) || (categories.is_empty() && fallback.is_empty())) {
            return Err(format!("fallback category {fallback} is not defined"));
        }

        let mut seen: HashSet<&str> = HashSet::new();
        for def in &entities {
            if !valid_prefix(&def.prefix) {
                return Err(format!("invalid entity prefix {:?}", def.prefix));
            }
            if !seen.insert(def.prefix.as_str()) {
                return Err(format!("entity prefix {:?} is defined twice", def.prefix));
            }
        }

        let mut seen = HashSet::new();
        let mut singleton_roles = HashSet::new();
        for def in &edges {
            if !valid_name(&def.name, NAME_MAX) {
                return Err(format!("invalid edge name {:?}", def.name));
            }
            if def.role != EdgeRole::Label && def.name == SUPERSEDES {
                return Err(format!("edge {SUPERSEDES} is reserved for lifecycle"));
            }
            if def.name == RELATION && !matches!(def.role, EdgeRole::Link | EdgeRole::Label) {
                return Err(format!("edge {RELATION} must have role link or label"));
            }
            if !seen.insert((def.role == EdgeRole::Label, def.name.as_str())) {
                return Err(format!("edge {} is defined twice", def.name));
            }
            if matches!(
                def.role,
                EdgeRole::Mention | EdgeRole::Thread | EdgeRole::Contradiction
            ) && !singleton_roles.insert(def.role)
            {
                return Err(format!("edge role {:?} is defined twice", def.role));
            }
            if !in_unit(def.weight) {
                return Err(format!("edge {} weight must be between 0 and 1", def.name));
            }
        }

        Ok(Self {
            categories,
            fallback: fallback.to_owned(),
            entities,
            fallback_entity: None,
            edges,
        })
    }

    pub fn with_fallback_entity(mut self, name: impl Into<String>) -> Result<Self, String> {
        let name = name.into();
        if self.entity(&name).is_none() {
            return Err(format!("fallback entity {name} is not defined"));
        }
        self.fallback_entity = Some(name);
        Ok(self)
    }

    #[must_use]
    pub fn fallback_entity(&self) -> Option<&str> {
        self.fallback_entity.as_deref()
    }

    #[must_use]
    pub fn categories(&self) -> &[CategoryDef] {
        &self.categories
    }

    #[must_use]
    pub fn fallback(&self) -> &str {
        &self.fallback
    }

    #[must_use]
    pub fn knows(&self, name: &str) -> bool {
        self.categories.iter().any(|def| def.name == name)
    }

    #[must_use]
    pub fn accepts_category(&self, name: &str) -> bool {
        if self.categories.is_empty() {
            valid_name(name, NAME_MAX)
        } else {
            self.knows(name)
        }
    }

    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.categories.iter().map(|def| def.name.clone()).collect()
    }

    #[must_use]
    pub fn base_importance(&self, name: &str) -> f64 {
        let known = |n: &str| self.categories.iter().find(|def| def.name == n);
        known(name)
            .or_else(|| known(&self.fallback))
            .map_or(DEFAULT_BASE_IMPORTANCE, |def| def.base_importance)
    }

    #[must_use]
    pub fn entities(&self) -> &[EntityDef] {
        &self.entities
    }

    #[must_use]
    pub fn entity(&self, prefix: &str) -> Option<&EntityDef> {
        self.entities.iter().find(|def| def.prefix == prefix)
    }

    #[must_use]
    pub fn is_actor(&self, prefix: &str) -> bool {
        self.entity(prefix).is_some_and(|def| def.actor)
    }

    #[must_use]
    pub fn edges(&self) -> &[EdgeDef] {
        &self.edges
    }

    #[must_use]
    pub fn edge(&self, name: &str) -> Option<&EdgeDef> {
        self.edges
            .iter()
            .find(|def| def.role != EdgeRole::Label && def.name == name)
    }

    #[must_use]
    pub fn edge_for(&self, role: EdgeRole) -> Option<&EdgeDef> {
        self.edges.iter().find(|def| def.role == role)
    }

    #[must_use]
    pub fn link_names(&self) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|def| def.role.is_raw_link())
            .map(|def| def.name.as_str())
            .collect()
    }

    #[must_use]
    pub fn is_link(&self, name: &str) -> bool {
        if self.edges.is_empty() {
            name != SUPERSEDES && valid_name(name, NAME_MAX)
        } else {
            self.edge(name).is_some_and(|def| def.role.is_raw_link())
        }
    }

    #[must_use]
    pub fn labelled(&self, label: &str) -> Option<&EdgeDef> {
        self.edges
            .iter()
            .find(|def| def.role == EdgeRole::Label && def.name == label)
    }

    #[must_use]
    pub fn weight(&self, name: &str) -> f64 {
        if name == SUPERSEDES {
            return 0.6;
        }
        self.edge(name)
            .or_else(|| self.edge(RELATION))
            .map_or(0.5, |def| def.weight)
    }

    #[must_use]
    pub fn timeless(&self, name: &str) -> bool {
        name == SUPERSEDES
            || self
                .edge(name)
                .or_else(|| self.edge(RELATION))
                .is_some_and(|def| def.timeless)
    }
}

#[cfg(test)]
pub(crate) fn defaults() -> Vocabulary {
    let cat = |name: &str, base_importance: f64| CategoryDef {
        name: name.to_owned(),
        base_importance,
    };
    let ent = |prefix: &str, actor: bool| EntityDef {
        prefix: prefix.to_owned(),
        actor,
        dashed: true,
    };
    let edge = |name: &str, weight: f64, timeless: bool, role: EdgeRole| EdgeDef {
        name: name.to_owned(),
        weight,
        timeless,
        role,
    };
    Vocabulary::new(
        vec![
            cat("fact", 0.35),
            cat("decision", 0.55),
            cat("preference", 0.5),
            cat("commitment", 0.5),
            cat("relationship", 0.4),
            cat("principle", 0.65),
            cat("moment", 0.3),
            cat("skill", 0.38),
            cat("procedure", 0.45),
            cat("gotcha", 0.7),
            cat("correction", 0.75),
        ],
        "fact",
        vec![
            ent("person", true),
            ent("agent", true),
            ent("project", false),
            ent("company", false),
        ],
        vec![
            edge("about", 0.7, true, EdgeRole::Mention),
            edge("supports", 0.8, true, EdgeRole::Link),
            edge("contradicts", 0.85, true, EdgeRole::Contradiction),
            edge("elaborates", 0.75, true, EdgeRole::Link),
            edge("corrects", 0.9, true, EdgeRole::Link),
            edge("co_occurs", 0.35, true, EdgeRole::Thread),
            edge("relation", 0.5, false, EdgeRole::Link),
        ],
    )
    .unwrap_or_else(|err| panic!("{err}"))
}

#[cfg(test)]
pub(crate) static FIXTURE: std::sync::LazyLock<Vocabulary> = std::sync::LazyLock::new(defaults);

#[cfg(test)]
pub(crate) fn extended(
    cats: &[(&str, f64)],
    ents: &[(&str, bool)],
    edges: &[(&str, f64, bool)],
) -> Vocabulary {
    let base = defaults();
    let mut categories = base.categories.clone();
    categories.extend(cats.iter().map(|(name, base_importance)| CategoryDef {
        name: (*name).to_owned(),
        base_importance: *base_importance,
    }));
    let mut entities = base.entities.clone();
    entities.extend(ents.iter().map(|(prefix, actor)| EntityDef {
        prefix: (*prefix).to_owned(),
        actor: *actor,
        dashed: false,
    }));
    let mut all = base.edges.clone();
    all.extend(edges.iter().map(|(name, weight, timeless)| EdgeDef {
        name: (*name).to_owned(),
        weight: *weight,
        timeless: *timeless,
        role: EdgeRole::Label,
    }));
    Vocabulary::new(categories, base.fallback(), entities, all)
        .unwrap_or_else(|err| panic!("{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(name: &str, base_importance: f64) -> CategoryDef {
        CategoryDef {
            name: name.to_owned(),
            base_importance,
        }
    }

    fn ent(prefix: &str) -> EntityDef {
        EntityDef {
            prefix: prefix.to_owned(),
            actor: false,
            dashed: false,
        }
    }

    fn build(categories: Vec<CategoryDef>, entities: Vec<EntityDef>) -> Result<Vocabulary, String> {
        Vocabulary::new(categories, "fact", entities, Vec::new())
    }

    #[test]
    fn empty_categories_and_empty_edges_open_independently() {
        let open = Vocabulary::new(Vec::new(), "", Vec::new(), Vec::new())
            .unwrap_or_else(|err| panic!("{err}"));
        let longest = "a".repeat(NAME_MAX);
        assert!(open.accepts_category(&longest));
        assert!(open.is_link(&longest));
        assert!(!open.knows(&longest));
        assert_eq!(open.base_importance(&longest), DEFAULT_BASE_IMPORTANCE);
        assert!(open.link_names().is_empty());
        assert!(!open.is_link(SUPERSEDES));
        for bad in ["", "Bad", "bad-name", &"a".repeat(NAME_MAX + 1)] {
            assert!(!open.accepts_category(bad));
            assert!(!open.is_link(bad));
        }

        let label_only = Vocabulary::new(
            Vec::new(),
            "",
            Vec::new(),
            vec![EdgeDef {
                name: "depends_on".to_owned(),
                weight: 0.5,
                timeless: false,
                role: EdgeRole::Label,
            }],
        )
        .unwrap_or_else(|err| panic!("{err}"));
        assert!(label_only.accepts_category(&longest));
        assert!(!label_only.is_link("depends_on"));
        assert!(!label_only.is_link("unknown"));
    }

    #[test]
    fn only_the_dispatch_roles_are_singletons() {
        for role in [EdgeRole::Mention, EdgeRole::Thread, EdgeRole::Contradiction] {
            let edges = ["one", "two"].map(|name| EdgeDef {
                name: name.to_owned(),
                weight: 0.5,
                timeless: false,
                role,
            });
            assert!(Vocabulary::new(Vec::new(), "", Vec::new(), edges.to_vec()).is_err());
        }
        assert_eq!(
            defaults().link_names(),
            [
                "supports",
                "contradicts",
                "elaborates",
                "corrects",
                "relation"
            ]
        );
    }

    #[test]
    fn relation_keeps_its_link_protocol() {
        let edge = EdgeDef {
            name: RELATION.to_owned(),
            weight: 0.75,
            timeless: true,
            role: EdgeRole::Contradiction,
        };
        let err = Vocabulary::new(Vec::new(), "", Vec::new(), vec![edge]);
        assert!(err.is_err_and(|err| err == "edge relation must have role link or label"));
    }

    #[test]
    fn an_extra_category_is_known_and_carries_its_own_base_importance() {
        let v = extended(&[("fix_pattern", 0.7)], &[], &[]);

        assert!(v.knows("fix_pattern"));
        assert_eq!(v.base_importance("fix_pattern"), 0.7);
        assert_eq!(v.base_importance("decision"), 0.55);
        assert_eq!(v.names().last().map(String::as_str), Some("fix_pattern"));
    }

    #[test]
    fn an_unknown_category_scores_as_the_fallback() {
        let v = defaults();

        assert_eq!(v.base_importance("widget"), v.base_importance("fact"));
    }

    #[test]
    fn a_duplicate_category_is_refused() {
        let Err(err) = build(vec![cat("fact", 0.5), cat("fact", 0.6)], Vec::new()) else {
            panic!("a duplicate must be refused");
        };

        assert!(err.contains("twice"));
    }

    #[test]
    fn a_missing_fallback_is_refused() {
        assert!(Vocabulary::new(vec![cat("gotcha", 0.5)], "fact", Vec::new(), Vec::new()).is_err());
    }

    #[test]
    fn an_out_of_range_base_importance_is_refused() {
        for bad in [-0.1, 1.1, f64::NAN] {
            assert!(build(vec![cat("fact", 0.4), cat("gotcha", bad)], Vec::new()).is_err());
        }
    }

    #[test]
    fn a_malformed_category_name_is_refused() {
        for bad in [
            "",
            "Fix",
            "1gotcha",
            "fix pattern",
            "fix-pattern",
            &"a".repeat(NAME_MAX + 1),
        ] {
            assert!(
                build(vec![cat("fact", 0.4), cat(bad, 0.5)], Vec::new()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_entity_vocabulary_refuses_a_duplicate_or_a_bad_prefix() {
        let with = |prefixes: &[&str]| {
            build(
                vec![cat("fact", 0.4)],
                prefixes.iter().map(|p| ent(p)).collect(),
            )
        };

        assert!(with(&["module", "module"]).is_err());
        assert!(with(&[""]).is_err());
        assert!(with(&["Module"]).is_err());
        assert!(with(&["a:b"]).is_err());
        assert!(with(&["-x"]).is_err());
        assert!(with(&["my_type-2"]).is_ok());
    }

    #[test]
    fn an_edge_vocabulary_refuses_a_duplicate_or_an_out_of_range_weight() {
        let edge = |name: &str, weight: f64| EdgeDef {
            name: name.to_owned(),
            weight,
            timeless: false,
            role: EdgeRole::Label,
        };
        let with = |edges: Vec<EdgeDef>| {
            Vocabulary::new(vec![cat("fact", 0.4)], "fact", Vec::new(), edges)
        };

        assert!(with(vec![edge("a", 0.5), edge("a", 0.5)]).is_err());
        assert!(with(vec![edge("a", 1.5)]).is_err());
        assert!(with(vec![edge("A", 0.5)]).is_err());
        assert!(with(vec![edge("a", 0.5)]).is_ok());
    }

    #[test]
    fn a_declared_edge_weighs_its_own_and_supersedes_is_fixed_in_any_vocabulary() {
        assert_eq!(defaults().weight("corrects"), 0.9);
        assert_eq!(Vocabulary::default().weight(SUPERSEDES), 0.6);
        assert!(Vocabulary::default().timeless(SUPERSEDES));
    }

    #[test]
    fn a_name_the_vocabulary_lacks_weighs_as_a_relation() {
        let v = defaults();

        assert_eq!(v.weight("depends_on"), 0.5);
        assert!(!v.timeless("depends_on"));
        assert!(v.is_link("supports"));
        assert!(!v.is_link("about"));
        assert!(!v.is_link("depends_on"));
        assert_eq!(
            v.link_names(),
            [
                "supports",
                "contradicts",
                "elaborates",
                "corrects",
                "relation"
            ]
        );
    }

    #[test]
    fn a_label_never_borrows_an_engine_or_link_definition() {
        let v = extended(&[], &[], &[("depends_on", 0.6, true)]);

        assert_eq!(v.labelled("depends_on").map(|d| d.weight), Some(0.6));
        assert!(v.labelled("about").is_none());
        assert!(v.labelled("supports").is_none());
        assert!(v.labelled("relation").is_none());
    }

    #[test]
    fn people_and_agents_are_actors() {
        let v = defaults();

        assert!(v.is_actor("person"));
        assert!(v.is_actor("agent"));
        assert!(!v.is_actor("project"));
        assert!(!v.is_actor("company"));
        assert!(!v.is_actor("team"));
    }

    #[test]
    fn fallback_entity_requires_a_declared_entity_prefix() {
        let base = defaults();
        assert_eq!(base.fallback_entity(), None);

        let ok = base
            .clone()
            .with_fallback_entity("project")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ok.fallback_entity(), Some("project"));

        let err = base.with_fallback_entity("topic");
        assert!(err.is_err_and(|e| e.contains("not defined")));
    }
}
