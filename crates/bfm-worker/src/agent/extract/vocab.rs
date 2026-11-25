use std::collections::HashSet;
use std::fmt::Write;

use bfm_core::graph::types::RELATION;
use bfm_core::vocab::{EdgeRole, NAME_MAX};
use bfm_service::profile::Vocabulary;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    name: String,
    desc: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeDef {
    pub name: String,
    pub desc: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub role: EdgeRole,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vocab {
    categories: Vec<Named>,
    prefixes: Vec<Named>,
    edges: Vec<EdgeDef>,
    pub schemaless: bool,
    pub fragment: Option<String>,
}

impl Vocab {
    #[must_use]
    pub fn new(profile: &Vocabulary) -> Self {
        let categories = profile
            .categories
            .iter()
            .filter(|c| c.extract)
            .map(|c| Named {
                name: c.name.clone(),
                desc: c.desc.clone(),
            })
            .collect();
        let prefixes = profile
            .entity_types
            .iter()
            .filter(|t| t.extract)
            .map(|t| Named {
                name: t.prefix.clone(),
                desc: t.desc.clone(),
            })
            .collect();
        let edges = profile
            .edge_types
            .iter()
            .filter_map(|e| {
                let role = e.role.unwrap_or(EdgeRole::Label);
                match role {
                    EdgeRole::Mention | EdgeRole::Thread => return None,
                    EdgeRole::Link | EdgeRole::Contradiction if e.name == RELATION => return None,
                    _ => {}
                }
                Some(EdgeDef {
                    name: e.name.clone(),
                    desc: e.desc.clone(),
                    from: e.from.clone(),
                    to: e.to.clone(),
                    role,
                })
            })
            .collect();

        Self {
            categories,
            prefixes,
            edges,
            schemaless: profile.categories.is_empty(),
            fragment: profile.instructions.extract.clone(),
        }
    }

    #[must_use]
    pub fn category_names(&self) -> Vec<&str> {
        self.categories.iter().map(|c| c.name.as_str()).collect()
    }

    #[must_use]
    pub fn prefix_names(&self) -> Vec<&str> {
        self.prefixes.iter().map(|p| p.name.as_str()).collect()
    }

    #[must_use]
    pub fn edge(&self, name: &str, has_note: bool) -> Option<&EdgeDef> {
        // A label and a raw link can share a name. The supporting note selects the label.
        self.edges
            .iter()
            .filter(|e| e.name == name)
            .min_by_key(|e| (e.role == EdgeRole::Label) != has_note)
    }

    #[must_use]
    pub fn link_names(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        self.edges
            .iter()
            .map(|e| e.name.as_str())
            .filter(|name| seen.insert(*name))
            .collect()
    }

    #[must_use]
    pub fn extras_block(&self) -> String {
        let mut out = String::new();
        if self.schemaless {
            let _ = writeln!(
                out,
                "\nNo note categories are declared. Choose a name of up to {NAME_MAX} characters: start with a lowercase ASCII letter and use only lowercase ASCII letters, digits, or underscores."
            );
        } else if self.categories.is_empty() {
            out.push_str("\nNo note categories are enabled for add_note.\n");
        } else {
            out.push_str("\nNote categories:\n");
            for c in &self.categories {
                let _ = writeln!(out, "  {}: {}", c.name, c.desc);
            }
        }

        if self.prefixes.is_empty() {
            out.push_str("\nNo entity prefixes are enabled for extraction. Use plain names.\n");
        } else {
            out.push_str("\nEntity prefixes (use the prefix and a colon for these kinds):\n");
            for p in &self.prefixes {
                let _ = writeln!(out, "  {}: {}", p.name, p.desc);
            }
        }

        if (self.schemaless || !self.categories.is_empty()) && !self.edges.is_empty() {
            out.push_str("\nEdge types available through link:\n");
            for e in &self.edges {
                if e.role == EdgeRole::Label {
                    let _ = writeln!(
                        out,
                        "  {} ({} -> {}): {}",
                        e.name,
                        e.from.join(", "),
                        e.to.join(", "),
                        e.desc
                    );
                } else {
                    let _ = writeln!(out, "  {} (note -> stored note): {}", e.name, e.desc);
                }
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_service::profile::{Category, EdgeType, EntityType, Instructions, default_profile};

    #[test]
    fn default_extraction_skips_hidden_types_and_derived_edges() {
        let v = Vocab::new(default_profile());

        assert!(!v.category_names().contains(&"correction"));
        assert_eq!(v.prefix_names(), ["person", "project", "company"]);
        assert_eq!(
            v.link_names(),
            ["supports", "contradicts", "elaborates", "corrects"]
        );
    }

    #[test]
    fn a_profile_supplies_the_entire_extraction_vocabulary() {
        let v = Vocab::new(&Vocabulary {
            instructions: Instructions {
                extract: Some("Keep the reason.".to_owned()),
                judge: None,
            },
            entity_types: vec![EntityType {
                prefix: "module".to_owned(),
                desc: "A component".to_owned(),
                actor: false,
                dashed: false,
                extract: true,
            }],
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: "A symptom, its cause and the fix".to_owned(),
                base_importance: 0.7,
                extract: true,
            }],
            edge_types: vec![EdgeType {
                name: RELATION.to_owned(),
                desc: "Needs the target".to_owned(),
                from: vec!["module".to_owned()],
                to: vec!["module".to_owned()],
                weight: 0.6,
                timeless: false,
                role: Some(EdgeRole::Label),
            }],
        });

        assert_eq!(v.category_names(), ["fix_pattern"]);
        assert_eq!(v.prefix_names(), ["module"]);
        assert_eq!(v.link_names(), [RELATION]);
        assert_eq!(v.fragment.as_deref(), Some("Keep the reason."));

        let block = v.extras_block();
        assert!(block.contains("fix_pattern: A symptom"));
        assert!(block.contains("module: A component"));
        assert!(block.contains("relation (module -> module)"));
    }
}
