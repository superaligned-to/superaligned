use bfm_core::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, Vocabulary as Compiled};

use super::types::{
    DEFAULT_CATEGORIES, DEFAULT_EDGES, DEFAULT_ENTITIES, FALLBACK_CATEGORY, Vocabulary,
};

pub fn compile(v: &Vocabulary) -> Result<Compiled, String> {
    let categories = DEFAULT_CATEGORIES
        .iter()
        .map(|(name, base_importance)| CategoryDef {
            name: (*name).to_owned(),
            base_importance: *base_importance,
        })
        .chain(v.categories.iter().map(|c| CategoryDef {
            name: c.name.clone(),
            base_importance: c.base_importance,
        }))
        .collect();
    let entities = DEFAULT_ENTITIES
        .iter()
        .map(|(prefix, actor)| EntityDef {
            prefix: (*prefix).to_owned(),
            actor: *actor,
            dashed: true,
        })
        .chain(v.entity_types.iter().map(|t| EntityDef {
            prefix: t.prefix.clone(),
            actor: t.actor,
            dashed: false,
        }))
        .collect();
    let edges = DEFAULT_EDGES
        .iter()
        .map(|edge| EdgeDef {
            name: edge.name.to_owned(),
            weight: edge.weight,
            timeless: edge.timeless,
            role: if edge.link {
                EdgeRole::Link
            } else {
                EdgeRole::Derived
            },
        })
        .chain(v.edge_types.iter().map(|t| EdgeDef {
            name: t.name.clone(),
            weight: t.weight,
            timeless: t.timeless,
            role: EdgeRole::Label,
        }))
        .collect();
    Compiled::new(categories, FALLBACK_CATEGORY, entities, edges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Category, EdgeType, EntityType};

    #[test]
    fn the_default_profile_compiles_to_the_seed() {
        let v = compile(&Vocabulary::default()).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(v.names().len(), 10);
        assert_eq!(v.fallback(), "fact");
        assert_eq!(v.base_importance("decision"), 0.75);
        assert_eq!(v.entities().len(), 4);
        assert!(v.is_actor("person"));
        assert!(v.is_link("supports"));
        assert!(!v.is_link("about"));
        assert_eq!(v.weight("corrects"), 0.9);
        assert!(!v.timeless("relation"));
    }

    #[test]
    fn profile_types_extend_the_seed_without_becoming_links() {
        let profile = Vocabulary {
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: String::new(),
                base_importance: 0.7,
            }],
            entity_types: vec![EntityType {
                prefix: "module".to_owned(),
                desc: String::new(),
                actor: false,
            }],
            edge_types: vec![EdgeType {
                name: "depends_on".to_owned(),
                desc: String::new(),
                from: Vec::new(),
                to: Vec::new(),
                weight: 0.6,
                timeless: true,
            }],
            ..Vocabulary::default()
        };
        let v = compile(&profile).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(v.base_importance("fix_pattern"), 0.7);
        assert!(v.entity("module").is_some_and(|d| !d.dashed));
        assert_eq!(v.labelled("depends_on").map(|d| d.weight), Some(0.6));
        assert!(!v.is_link("depends_on"));
    }

    #[test]
    fn relation_labels_keep_their_names_and_weights() {
        let long_name = "r".repeat(bfm_core::vocab::EDGE_NAME_MAX);
        let text = format!(
            r#"id = "relations"
[[edge_types]]
name = "relation"
desc = "Custom relation"
from = ["person"]
to = ["person"]
weight = 0.9
[[edge_types]]
name = "{long_name}"
desc = "Long relation name"
from = ["person"]
to = ["person"]
weight = 0.7
"#
        );
        let profile = super::super::parse::parse_profile(&text, Some("relations"))
            .unwrap_or_else(|e| panic!("{}", e.text()));
        let merged = Vocabulary {
            edge_types: profile.edge_types,
            ..Vocabulary::default()
        };
        let vocab = compile(&merged).unwrap_or_else(|e| panic!("{e}"));

        assert!(vocab.is_link("relation"));
        assert_eq!(vocab.weight("relation"), 0.5);
        assert_eq!(vocab.labelled("relation").map(|def| def.weight), Some(0.9));
        assert_eq!(vocab.labelled(&long_name).map(|def| def.weight), Some(0.7));
    }

    #[test]
    fn a_profile_type_clashing_with_the_seed_is_refused() {
        let profile = Vocabulary {
            categories: vec![Category {
                name: "decision".to_owned(),
                desc: String::new(),
                base_importance: 0.5,
            }],
            ..Vocabulary::default()
        };

        assert!(compile(&profile).is_err());
    }
}
