use std::borrow::Borrow;
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;

use serde_json::Value;

use super::{
    GROUP, NOT_CURRENT, OUT_OF_SCOPE, RankRequest, SAVED_TURN, SavedTurns, ScopeIndex,
    canonical_workspace, project_workspace, saved_turn, seed_rejection, turns::SavedTurn,
    vector_seed_rejection, workspace_admits_vector, workspace_matches,
};
use crate::core::entity_alias::AliasTable;
use crate::core::search::vector::VectorHit;
use crate::core::source::MemorySource;
use crate::core::temporal::{effective_invalid_at, effective_valid_at, parse_instant};
use crate::core::types::{MemoryFile, MemoryFrontmatter};

const KIND: [&str; 4] = ["status", "archived", "scope", "category"];
const PLACE: &str = "workspace";
const ENTITY: &str = "entityRef";
const SUCCESSOR: &str = "supersededBy";
const MAX_SUCCESSOR_HOPS: usize = 64;
pub(super) const UNKNOWN: &str = "no such memory";

type Kind = [Option<Value>; KIND.len()];

#[derive(Clone, Debug, Default)]
struct Interned<T> {
    items: Vec<T>,
    ids: HashMap<T, usize>,
}

impl<T: Clone + Eq + Hash> Interned<T> {
    fn id<Q>(&mut self, item: &Q) -> usize
    where
        T: Borrow<Q>,
        Q: ToOwned<Owned = T> + Eq + Hash + ?Sized,
    {
        if let Some(id) = self.ids.get(item) {
            return *id;
        }
        let id = self.items.len();
        self.items.push(item.to_owned());
        self.ids.insert(item.to_owned(), id);
        id
    }
}

#[derive(Clone, Debug)]
struct Row {
    kind: usize,
    place: Option<usize>,
    entity: Option<usize>,
    from: f64,
    until: f64,
    successor: Option<String>,
    turn: Option<SavedTurn>,
}

#[derive(Clone, Debug, Default)]
pub struct AdmissionTable {
    rows: HashMap<String, Row>,
    kinds: Interned<Kind>,
    places: Interned<String>,
    entities: Interned<String>,
}

pub(super) fn name<'a>(fm: &'a MemoryFrontmatter, key: &str) -> Option<&'a str> {
    fm.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl AdmissionTable {
    #[must_use]
    pub fn build<M: Borrow<MemoryFile>>(files: &[M]) -> Self {
        let mut table = Self::default();
        table.rows.reserve(files.len());
        for file in files.iter().map(Borrow::borrow) {
            if file
                .frontmatter
                .id()
                .is_some_and(|id| !table.rows.contains_key(id))
            {
                table.put(file);
            }
        }
        table
    }

    pub fn put(&mut self, file: &MemoryFile) {
        let fm = &file.frontmatter;
        let Some(id) = fm.id() else {
            return;
        };
        let row = Row {
            kind: self.kinds.id(&KIND.map(|key| fm.get(key).cloned())),
            place: name(fm, PLACE).map(|ws| self.places.id(ws)),
            entity: name(fm, ENTITY).map(|entity| self.entities.id(entity)),
            from: effective_valid_at(fm).map_or(f64::NEG_INFINITY, |at| {
                parse_instant(at).unwrap_or(f64::INFINITY)
            }),
            until: effective_invalid_at(fm)
                .and_then(parse_instant)
                .unwrap_or(f64::INFINITY),
            successor: name(fm, SUCCESSOR).map(str::to_owned),
            turn: saved_turn(file),
        };
        self.rows.insert(id.to_owned(), row);
    }

    #[must_use]
    pub fn is_saved_turn(&self, id: &str) -> bool {
        self.rows.get(id).is_some_and(|row| row.turn.is_some())
    }

    pub fn remove(&mut self, id: &str) {
        self.rows.remove(id);
    }

    fn sample(
        &self,
        kind: Option<usize>,
        place: Option<usize>,
        entity: Option<usize>,
    ) -> MemoryFile {
        let kind = kind.into_iter().flat_map(|k| {
            KIND.into_iter()
                .zip(&self.kinds.items[k])
                .filter_map(|(key, val)| Some((key, val.clone()?)))
        });
        let place = place.map(|p| (PLACE, self.places.items[p].as_str().into()));
        let entity = entity.map(|e| (ENTITY, self.entities.items[e].as_str().into()));
        MemoryFile {
            locator: String::new(),
            frontmatter: MemoryFrontmatter::from_entries(
                kind.chain(place)
                    .chain(entity)
                    .map(|(key, val)| (key.to_owned(), val)),
            ),
            content: String::new(),
        }
    }
}

#[cfg(test)]
impl PartialEq for AdmissionTable {
    fn eq(&self, other: &Self) -> bool {
        let facts = |table: &Self, id: &str| {
            let row = table.rows.get(id)?;
            let sample = table.sample(Some(row.kind), row.place, row.entity);
            Some((sample, row.from, row.until, row.successor.clone(), row.turn))
        };
        self.rows.len() == other.rows.len()
            && self
                .rows
                .keys()
                .all(|id| facts(self, id) == facts(other, id))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PlaceFit {
    matches: bool,
    grouped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EntityFit {
    archived: bool,
    project: Option<bool>,
    vector: bool,
}

type Combination = (usize, Option<PlaceFit>, Option<EntityFit>);

#[derive(Clone, Copy)]
struct Verdict {
    seed: Option<&'static str>,
    vector: Option<&'static str>,
}

type Rule = fn(
    &MemoryFile,
    f64,
    bool,
    bool,
    Option<&str>,
    &ScopeIndex,
    Option<&AliasTable>,
) -> Option<&'static str>;

pub struct Admission<'a> {
    table: &'a AdmissionTable,
    scope: &'a ScopeIndex,
    aliases: Option<&'a AliasTable>,
    as_of_ms: f64,
    include_archived: bool,
    filter_candidates: bool,
    saved_turns: SavedTurns,
    prompt_key: u64,
    target_ws: Option<&'a str>,
    target: String,
    places: Vec<OnceCell<PlaceFit>>,
    entities: Vec<OnceCell<EntityFit>>,
    verdicts: RefCell<HashMap<Combination, Verdict>>,
}

impl<'a> Admission<'a> {
    #[must_use]
    pub fn new(
        table: &'a AdmissionTable,
        request: &'a RankRequest,
        now_ms: f64,
        scope: &'a ScopeIndex,
        aliases: Option<&'a AliasTable>,
    ) -> Self {
        let target_ws = request.target_workspace();
        Self {
            table,
            scope,
            aliases,
            as_of_ms: request.as_of_ms.unwrap_or(now_ms),
            include_archived: request.include_archived,
            filter_candidates: request.filter_candidates,
            saved_turns: request.saved_turns,
            prompt_key: request.saved_turns.prompt_key(&request.prompt),
            target_ws,
            target: target_ws.map_or_else(String::new, |ws| canonical_workspace(ws, aliases)),
            places: vec![OnceCell::new(); table.places.items.len()],
            entities: vec![OnceCell::new(); table.entities.items.len()],
            verdicts: RefCell::default(),
        }
    }

    pub(super) const fn as_of_ms(&self) -> f64 {
        self.as_of_ms
    }

    fn place(&self, id: usize) -> PlaceFit {
        *self.places[id].get_or_init(|| {
            let ws = canonical_workspace(&self.table.places.items[id], self.aliases);
            PlaceFit {
                matches: workspace_matches(&ws, &self.target),
                grouped: ws.starts_with(GROUP),
            }
        })
    }

    fn entity(&self, id: usize) -> EntityFit {
        *self.entities[id].get_or_init(|| {
            let file = self.table.sample(None, None, Some(id));
            let project = project_workspace(&file, self.scope, self.aliases)
                .map(|ws| workspace_matches(&ws, &self.target));
            EntityFit {
                archived: !self.include_archived
                    && self
                        .scope
                        .is_memory_entity_archived(&file, self.aliases, self.as_of_ms),
                project,
                vector: project != Some(false)
                    && self.target_ws.is_some_and(|ws| {
                        workspace_admits_vector(&file, ws, self.scope, self.aliases)
                    }),
            }
        })
    }

    fn undated(&self, row: &Row) -> Verdict {
        let key = (
            row.kind,
            row.place.map(|id| self.place(id)),
            row.entity.map(|id| self.entity(id)),
        );
        *self.verdicts.borrow_mut().entry(key).or_insert_with(|| {
            let file = self.table.sample(Some(row.kind), row.place, row.entity);
            let seed = self.rule(seed_rejection, &file);
            Verdict {
                seed,
                vector: seed.or_else(|| self.rule(vector_seed_rejection, &file)),
            }
        })
    }

    fn rule(&self, rule: Rule, file: &MemoryFile) -> Option<&'static str> {
        rule(
            file,
            self.as_of_ms,
            self.include_archived,
            self.filter_candidates,
            self.target_ws,
            self.scope,
            self.aliases,
        )
    }

    fn dated(&self, row: &Row, undated: Option<&'static str>) -> Option<&'static str> {
        let current =
            !self.as_of_ms.is_finite() || (row.from <= self.as_of_ms && row.until > self.as_of_ms);
        match undated {
            None | Some(OUT_OF_SCOPE) if !current => Some(NOT_CURRENT),
            None if self.saved_turns.hides(row.turn, self.prompt_key) => Some(SAVED_TURN),
            reason => reason,
        }
    }

    #[must_use]
    pub fn seed_rejection(&self, id: &str) -> Option<&'static str> {
        self.table
            .rows
            .get(id)
            .map_or(Some(UNKNOWN), |row| self.dated(row, self.undated(row).seed))
    }

    #[must_use]
    pub fn current_successor(&self, id: &str) -> Option<&str> {
        let next = |id: &str| self.table.rows.get(id)?.successor.as_deref();
        std::iter::successors(next(id), |id| next(id))
            .take(MAX_SUCCESSOR_HOPS)
            .find(|id| self.seed_rejection(id).is_none())
    }

    #[must_use]
    pub fn vector_ids(&self) -> Vec<String> {
        self.table
            .rows
            .iter()
            .filter(|(_, row)| self.dated(row, self.undated(row).vector).is_none())
            .map(|(id, _)| id.clone())
            .collect()
    }

    #[must_use]
    pub fn confirmed(&self, source: &dyn MemorySource, hits: Vec<VectorHit>) -> Vec<VectorHit> {
        hits.into_iter()
            .filter(|hit| {
                source
                    .get_memory_by_id(&hit.id)
                    .is_some_and(|file| self.rule(vector_seed_rejection, &file).is_none())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rank::{RankDeps, Weights, rank_seeded, seed_admitted};
    use crate::core::search::local::LocalSearchBackend;
    use crate::core::source::MapSource;

    const NOW_MS: f64 = 1_782_000_000_000.0;

    fn file(id: &str, workspace: &str) -> MemoryFile {
        let at = "2026-03-01T00:00:00.000Z";
        let mut frontmatter = MemoryFrontmatter::new(id, "fact", at, at, "test", "team");
        frontmatter.set("workspace", workspace);
        frontmatter.set("entityRef", "topic:ports");
        MemoryFile {
            locator: format!("team/{id}.md"),
            frontmatter,
            content: "the staging port is 4010".to_owned(),
        }
    }

    fn request(workspace: &str) -> RankRequest {
        RankRequest {
            prompt: "staging port".to_owned(),
            namespace: "team".to_owned(),
            as_of_ms: None,
            width: 30,
            depth: 10,
            include_derived: false,
            include_archived: false,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: Some(workspace.to_owned()),
            strict_workspace: true,
            min_relevance: 0.0,
            principal: None,
            saved_turns: SavedTurns::Keep,
            graph: None,
            weights: Weights {
                importance: 0.5,
                unscored: 0.4,
                recency: 0.3,
                recency_days: 30.0,
                undated: 0.5,
                mmr_lambda: 0.7,
                boosts: Vec::new(),
                type_decay: false,
            },
        }
    }

    fn hit(id: &str) -> VectorHit {
        VectorHit {
            id: id.to_owned(),
            cosine: 0.9,
        }
    }

    #[test]
    fn a_memory_without_its_own_row_is_refused_and_never_gets_its_neighbours_answer() {
        let mut table = AdmissionTable::build(&[file("a", "atlas"), file("b", "orbit")]);
        let (req, scope) = (request("atlas"), ScopeIndex::default());
        let admission = Admission::new(&table, &req, NOW_MS, &scope, None);
        assert_eq!(admission.seed_rejection("a"), None);
        assert_eq!(admission.seed_rejection("b"), Some(OUT_OF_SCOPE));
        assert_eq!(admission.seed_rejection("c"), Some(UNKNOWN));
        assert_eq!(admission.vector_ids(), ["a"]);

        table.remove("a");
        let admission = Admission::new(&table, &req, NOW_MS, &scope, None);
        assert_eq!(admission.seed_rejection("a"), Some(UNKNOWN));
        assert_eq!(admission.seed_rejection("b"), Some(OUT_OF_SCOPE));
        assert!(admission.vector_ids().is_empty());
    }

    #[test]
    fn a_row_that_is_out_of_date_cannot_bring_back_a_memory_from_another_workspace() {
        let table = AdmissionTable::build(&[file("moved", "atlas"), file("kept", "atlas")]);
        let mut source = MapSource::new();
        source.push(file("moved", "orbit"));
        source.push(file("kept", "atlas"));
        let (req, scope) = (request("atlas"), ScopeIndex::default());
        let admission = Admission::new(&table, &req, NOW_MS, &scope, None);
        assert_eq!(admission.vector_ids().len(), 2);
        assert_eq!(
            admission.confirmed(&source, vec![hit("moved"), hit("kept"), hit("gone")]),
            [hit("kept")]
        );

        let mut search = LocalSearchBackend::new(&source);
        let seeded = seed_admitted(&mut search, &req, &admission).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(seeded.lexical.len(), 2);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: NOW_MS,
            graph: None,
            aliases: None,
            scope_index: Some(&scope),
        };
        let ranked: Vec<String> = rank_seeded(&deps, &req, seeded)
            .ranked
            .iter()
            .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
            .collect();
        assert_eq!(ranked, ["kept"]);
    }
}
