//! Memory ids by the entity they declare, built once per read set.

use std::collections::HashMap;

use crate::core::types::MemoryFile;

#[derive(Clone, Debug, Default)]
pub struct EntityIndex {
    members: HashMap<String, Vec<String>>,
}

impl EntityIndex {
    #[must_use]
    pub fn build<'a>(
        files: impl Iterator<Item = &'a MemoryFile>,
        resolve: &dyn Fn(&str) -> String,
    ) -> Self {
        let mut members: HashMap<String, Vec<String>> = HashMap::new();
        for file in files {
            let Some(reference) = file
                .frontmatter
                .get("entityRef")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            let Some(id) = file.frontmatter.id() else {
                continue;
            };
            members
                .entry(resolve(reference))
                .or_default()
                .push(id.to_owned());
        }
        for ids in members.values_mut() {
            ids.sort_unstable();
            ids.dedup();
        }
        Self { members }
    }

    /// The ids of the memories that declare `identity`, sorted.
    #[must_use]
    pub fn of(&self, identity: &str) -> &[String] {
        self.members.get(identity).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::MemoryFrontmatter;

    fn mem(id: &str, entity: Option<&str>) -> MemoryFile {
        let at = "2026-03-01T00:00:00.000Z";
        let mut frontmatter = MemoryFrontmatter::new(id, "fact", at, at, "test", "team");
        if let Some(entity) = entity {
            frontmatter.set("entityRef", entity);
        }
        MemoryFile {
            locator: format!("team/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: id.to_owned(),
        }
    }

    #[test]
    fn ids_group_under_the_resolved_identity_sorted_and_once() {
        let files = [
            mem("m2", Some(" Acme ")),
            mem("m1", Some("acme")),
            mem("m2", Some("ACME")),
            mem("m3", Some("orbit")),
            mem("m4", None),
        ];
        let resolve = |reference: &str| reference.trim().to_lowercase();
        let index = EntityIndex::build(files.iter(), &resolve);
        assert_eq!(index.of("acme"), ["m1", "m2"]);
        assert_eq!(index.of("orbit"), ["m3"]);
        assert!(index.of("nobody").is_empty());
    }
}
