use std::collections::HashSet;
use std::sync::Arc;

use memory_core::entity_alias::{AliasBook, AliasEntry};

use super::lookup::{Lookup, TEXT_BUDGET};
use super::vocab::Vocab;
use crate::extraction::ExtractedFact;

pub const MAX_ALIASES: usize = 8;
pub const MAX_CORRECTIONS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteCorrection {
    pub id: String,
    pub text: Option<String>,
}

pub struct Draft {
    pub notes: Vec<ExtractedFact>,
    pub corrections: Vec<NoteCorrection>,
    pub book: AliasBook,
    pub lookup: Arc<dyn Lookup>,
    pub left: usize,
    pub seen: HashSet<String>,
    pub batch: String,
    pub at: String,
}

impl Draft {
    #[must_use]
    pub fn new(
        lookup: Arc<dyn Lookup>,
        entries: Vec<AliasEntry>,
        batch: String,
        at: String,
    ) -> Self {
        Self {
            notes: Vec::new(),
            corrections: Vec::new(),
            book: AliasBook::new(entries),
            lookup,
            left: TEXT_BUDGET,
            seen: HashSet::new(),
            batch,
            at,
        }
    }

    pub fn handle(&self, text: &str) -> Result<usize, String> {
        let t = text.trim();
        let k = t
            .strip_prefix('n')
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|k| (1..=self.notes.len()).contains(k));

        k.map(|k| k - 1).ok_or_else(|| {
            format!("{t} is not a note of this batch; handles come from add_note (n1, n2, ...)")
        })
    }

    pub fn entity(&self, name: &str, vocab: &Vocab) -> Result<String, String> {
        let name = name.trim();
        let resolved = self
            .book
            .resolve(name)
            .or_else(|| self.lookup.resolve(name))
            .unwrap_or_else(|| name.to_owned());

        if let Some((p, _)) = resolved.split_once(':') {
            let allowed = vocab.prefix_names();

            if !allowed.contains(&p.to_lowercase().as_str()) {
                return Err(format!(
                    "unknown entity prefix '{p}'; allowed prefixes: {}; or use a plain name",
                    allowed.join(", ")
                ));
            }
        }

        Ok(resolved)
    }

    #[must_use]
    pub fn knows(&self, slug: &str) -> bool {
        self.lookup.has_entity(slug)
            || self
                .notes
                .iter()
                .any(|n| n.entity_ref.as_deref() == Some(slug))
    }
}

#[must_use]
pub fn prefix_of(slug: &str) -> Option<&str> {
    slug.split_once(':').map(|(p, _)| p)
}
