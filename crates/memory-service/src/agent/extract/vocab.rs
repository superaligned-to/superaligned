use crate::extraction::{CATEGORY, ENTITY_SUBTYPES};
use crate::profile::Vocabulary;

pub const CORE_LINKS: [&str; 4] = ["supports", "contradicts", "elaborates", "corrects"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub name: String,
    pub desc: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeDef {
    pub name: String,
    pub desc: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vocab {
    pub categories: Vec<Named>,
    pub prefixes: Vec<Named>,
    pub edges: Vec<EdgeDef>,
    pub fragment: Option<String>,
}

fn builtin(names: &[&str]) -> Vec<Named> {
    names
        .iter()
        .map(|n| Named {
            name: (*n).to_owned(),
            desc: String::new(),
        })
        .collect()
}

impl Vocab {
    #[must_use]
    pub fn new(extra: &Vocabulary) -> Self {
        let mut categories = builtin(&CATEGORY);
        categories.extend(extra.categories.iter().map(|c| Named {
            name: c.name.clone(),
            desc: c.desc.clone(),
        }));

        let mut prefixes = builtin(&ENTITY_SUBTYPES);
        prefixes.extend(extra.entity_types.iter().map(|t| Named {
            name: t.prefix.clone(),
            desc: t.desc.clone(),
        }));

        let edges = extra
            .edge_types
            .iter()
            .map(|e| EdgeDef {
                name: e.name.clone(),
                desc: e.desc.clone(),
                from: e.from.clone(),
                to: e.to.clone(),
            })
            .collect();

        Self {
            categories,
            prefixes,
            edges,
            fragment: extra.instructions.extract.clone(),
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
    pub fn edge(&self, name: &str) -> Option<&EdgeDef> {
        self.edges.iter().find(|e| e.name == name)
    }

    #[must_use]
    pub fn link_names(&self) -> Vec<&str> {
        CORE_LINKS
            .iter()
            .copied()
            .chain(self.edges.iter().map(|e| e.name.as_str()))
            .collect()
    }

    #[must_use]
    pub fn extras_block(&self) -> String {
        let mut out = String::new();
        let described = |list: &[Named]| -> Vec<String> {
            list.iter()
                .filter(|n| !n.desc.is_empty())
                .map(|n| format!("  {}: {}", n.name, n.desc))
                .collect()
        };

        let cats = described(&self.categories);
        if !cats.is_empty() {
            out.push_str("\nCategories added for this namespace:\n");
            out.push_str(&cats.join("\n"));
            out.push('\n');
        }

        let pres = described(&self.prefixes);
        if !pres.is_empty() {
            out.push_str("\nEntity prefixes added for this namespace (always use the prefix for these kinds):\n");
            out.push_str(&pres.join("\n"));
            out.push('\n');
        }

        if !self.edges.is_empty() {
            out.push_str("\nRelations between entities, drawn with link:\n");
            for e in &self.edges {
                out.push_str(&format!(
                    "  {} ({} -> {}): {}\n",
                    e.name,
                    e.from.join(", "),
                    e.to.join(", "),
                    e.desc
                ));
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Category, EdgeType, EntityType, Instructions};

    fn extra() -> Vocabulary {
        Vocabulary {
            instructions: Instructions {
                extract: Some("Keep the reason.".to_owned()),
                judge: None,
                rerank: None,
            },
            entity_types: vec![EntityType {
                prefix: "module".to_owned(),
                desc: "A component".to_owned(),
                actor: false,
                color: None,
            }],
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: "A symptom, its cause and the fix".to_owned(),
                base_importance: 0.7,
            }],
            edge_types: vec![EdgeType {
                name: "depends_on".to_owned(),
                desc: "Needs the target".to_owned(),
                from: vec!["module".to_owned()],
                to: vec!["module".to_owned(), "library".to_owned()],
                weight: 0.6,
                timeless: false,
            }],
        }
    }

    #[test]
    fn the_default_vocabulary_is_the_builtins_with_no_extras_block() {
        let v = Vocab::new(&Vocabulary::default());

        assert_eq!(v.category_names(), CATEGORY.to_vec());
        assert_eq!(v.prefix_names(), ENTITY_SUBTYPES.to_vec());
        assert!(v.extras_block().is_empty());
        assert_eq!(v.link_names(), CORE_LINKS.to_vec());
    }

    #[test]
    fn a_profile_adds_to_the_builtins_and_describes_its_additions() {
        let v = Vocab::new(&extra());

        assert!(v.category_names().contains(&"fix_pattern"));
        assert!(v.prefix_names().contains(&"module"));
        assert!(v.link_names().contains(&"depends_on"));
        assert_eq!(v.fragment.as_deref(), Some("Keep the reason."));

        let block = v.extras_block();
        assert!(block.contains("fix_pattern: A symptom"));
        assert!(block.contains("module: A component"));
        assert!(block.contains("depends_on (module -> module, library)"));
    }
}
