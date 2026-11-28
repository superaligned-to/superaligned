use crate::core::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, Vocabulary as Compiled};

use super::Vocabulary;

pub fn compile(v: &Vocabulary) -> Result<Compiled, String> {
    let categories = v
        .categories
        .iter()
        .map(|c| CategoryDef {
            name: c.name.clone(),
            base_importance: c.base_importance,
        })
        .collect();
    let fallback = v.categories.first().map_or("", |c| c.name.as_str());
    let entities = v
        .entity_types
        .iter()
        .map(|t| EntityDef {
            prefix: t.prefix.clone(),
            actor: t.actor,
            dashed: t.dashed,
        })
        .collect();
    let edges = v
        .edge_types
        .iter()
        .map(|edge| EdgeDef {
            name: edge.name.clone(),
            weight: edge.weight,
            timeless: edge.timeless,
            role: edge.role.unwrap_or(EdgeRole::Label),
        })
        .collect();
    Compiled::new(categories, fallback, entities, edges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::profile::{Category, EdgeType, EntityType};

    #[test]
    fn the_bundled_profile_carries_default_values() {
        let v =
            compile(crate::service::profile::default_profile()).unwrap_or_else(|e| panic!("{e}"));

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
    fn declared_relations_are_not_raw_links() {
        let profile = Vocabulary {
            categories: vec![Category {
                name: "fix_pattern".to_owned(),
                desc: String::new(),
                base_importance: 0.7,
                extract: true,
            }],
            entity_types: vec![EntityType {
                prefix: "module".to_owned(),
                desc: String::new(),
                actor: false,
                dashed: false,
                extract: true,
            }],
            edge_types: vec![EdgeType {
                name: "depends_on".to_owned(),
                desc: String::new(),
                from: Vec::new(),
                to: Vec::new(),
                weight: 0.6,
                timeless: true,
                role: Some(EdgeRole::Label),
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
        let long_name = "r".repeat(crate::core::vocab::NAME_MAX);
        let text = format!(
            r#"id = "relations"
[[categories]]
name = "{long_name}"
desc = "Long category name"
base_importance = 0.8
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
        let text: &'static str = Box::leak(text.into_boxed_str());
        let mut presets = crate::service::profile::PRESETS.to_vec();
        presets.push(crate::service::profile::Preset {
            id: "relations",
            text,
        });
        let merged = crate::service::profile::resolve(
            &["default".to_owned(), "relations".to_owned()],
            &presets,
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let vocab = compile(&merged).unwrap_or_else(|e| panic!("{e}"));

        assert!(vocab.accepts_category(&long_name));
        assert_eq!(vocab.base_importance(&long_name), 0.8);

        assert!(vocab.is_link("relation"));
        assert_eq!(vocab.weight("relation"), 0.5);
        assert_eq!(vocab.labelled("relation").map(|def| def.weight), Some(0.9));
        assert_eq!(vocab.labelled(&long_name).map(|def| def.weight), Some(0.7));
    }
}
