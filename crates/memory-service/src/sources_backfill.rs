use std::collections::{HashMap, HashSet};
use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_core::source_turn::SourceTurn;
use memory_store::ledger::read_jsonl;
use memory_store::port::{MemoryPatch, StorageLike};

use crate::embeddings::Embeddings;
use crate::ingest_queue::{JournalEntry, journal_path_for};
use crate::sanitize::NeverStoreRule;
use crate::sources;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub namespace: String,
    pub observed: usize,
    pub written: usize,
    pub existing: usize,
    pub embedded: usize,
    pub linked: usize,
    pub unlinked: usize,
}

fn quote_of(fm: &memory_core::types::MemoryFrontmatter) -> Option<String> {
    let JsonValue::Array(items) = fm.get("sources")? else {
        return None;
    };
    items.first()?.get("quote")?.as_str().map(str::to_owned)
}

pub async fn backfill<S: StorageLike>(
    storage: &S,
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    never_store: &[NeverStoreRule],
    namespace: &str,
    batch: usize,
    dry_run: bool,
) -> Result<BackfillReport, String> {
    let journal: Vec<JournalEntry> = read_jsonl(&journal_path_for(data_dir, namespace))
        .await
        .map_err(|e| e.to_string())?;
    let held = sources::read(data_dir, namespace)
        .await
        .map_err(|e| e.to_string())?;
    let have: HashSet<String> = held.iter().map(|t| t.id.clone()).collect();
    let mut next: HashMap<String, u32> = HashMap::new();
    for t in &held {
        let n = next.entry(t.session_key.clone()).or_default();
        *n = (*n).max(t.pos + 1);
    }

    let memories = storage
        .read_all_memories(Some(namespace))
        .await
        .map_err(|e| e.to_string())?;
    let by_id: HashMap<&str, &memory_core::types::MemoryFile> = memories
        .iter()
        .filter_map(|m| Some((m.frontmatter.id()?, m)))
        .collect();

    let mut batch_of: HashMap<&str, &str> = HashMap::new();
    let mut batch_date: HashMap<&str, String> = HashMap::new();
    let mut written_by_batch: Vec<(&str, &str)> = Vec::new();
    for e in &journal {
        let (Some(b), Some(ids)) = (e.batch_id.as_deref(), e.observation_ids.as_ref()) else {
            continue;
        };
        for id in ids {
            batch_of.insert(id, b);
        }
        if e.stage == "persist"
            && e.verdict.as_deref() == Some("written")
            && let Some(m) = e.memory_id.as_deref()
        {
            written_by_batch.push((b, m));
            if let Some(at) = by_id
                .get(m)
                .and_then(|f| f.frontmatter.get("observedAt"))
                .and_then(JsonValue::as_str)
            {
                batch_date.entry(b).or_insert_with(|| at.to_owned());
            }
        }
    }
    let mut session_date: HashMap<&str, String> = HashMap::new();
    for e in journal.iter().filter(|e| e.stage == "observed") {
        if let Some(d) = batch_of
            .get(e.observation_id.as_str())
            .and_then(|b| batch_date.get(b))
        {
            session_date
                .entry(e.session_key.as_str())
                .or_insert_with(|| d.clone());
        }
    }

    let mut report = BackfillReport {
        namespace: namespace.to_owned(),
        ..BackfillReport::default()
    };
    let mut fresh: Vec<SourceTurn> = Vec::new();
    for e in journal.iter().filter(|e| e.stage == "observed") {
        report.observed += 1;
        let id = sources::turn_id(&e.observation_id);
        if have.contains(&id) {
            report.existing += 1;
            continue;
        }
        let Some(text) = e
            .text
            .as_deref()
            .and_then(|t| sources::clean(t, never_store))
        else {
            continue;
        };
        let at = batch_of
            .get(e.observation_id.as_str())
            .and_then(|b| batch_date.get(b))
            .or_else(|| session_date.get(e.session_key.as_str()))
            .cloned()
            .unwrap_or_else(|| e.at.clone());
        let pos = next.entry(e.session_key.clone()).or_default();
        fresh.push(SourceTurn {
            id,
            namespace: namespace.to_owned(),
            session_key: e.session_key.clone(),
            pos: *pos,
            role: e.role.clone().unwrap_or_else(|| "user".to_owned()),
            at,
            text,
        });
        *pos += 1;
    }
    report.written = fresh.len();

    let text_of: HashMap<String, String> = held
        .iter()
        .chain(fresh.iter())
        .map(|t| (t.id.clone(), t.text.clone()))
        .collect();
    let mut batches: HashMap<&str, Vec<(String, String)>> = HashMap::new();
    for e in journal.iter().filter(|e| e.stage == "extraction") {
        let (Some(b), Some(ids)) = (e.batch_id.as_deref(), e.observation_ids.as_ref()) else {
            continue;
        };
        batches.insert(
            b,
            ids.iter()
                .filter_map(|o| {
                    let id = sources::turn_id(o);
                    text_of.get(&id).map(|t| (id, t.clone()))
                })
                .collect(),
        );
    }
    let mut links: Vec<(String, Vec<String>)> = Vec::new();
    for (b, m) in written_by_batch {
        let Some(file) = by_id.get(m) else { continue };
        if file.frontmatter.get("sourceTurnIds").is_some() {
            continue;
        }
        let turns = batches.get(b).map_or(&[][..], Vec::as_slice);
        let ids = sources::link_turns(&file.content, quote_of(&file.frontmatter).as_deref(), turns);
        if ids.is_empty() {
            report.unlinked += 1;
        } else {
            links.push((m.to_owned(), ids));
        }
    }
    report.linked = links.len();
    if dry_run {
        return Ok(report);
    }

    sources::append(data_dir, namespace, &fresh)
        .await
        .map_err(|e| e.to_string())?;
    for (id, ids) in links {
        let mut patch = MemoryPatch::new();
        patch.set(
            "sourceTurnIds",
            JsonValue::Array(ids.into_iter().map(JsonValue::String).collect()),
        );
        storage
            .update_memory(&id, &patch, &[])
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Some(emb) = embeddings {
        let items: Vec<(String, String)> = fresh.into_iter().map(|t| (t.id, t.text)).collect();
        for chunk in items.chunks(batch.max(1)) {
            sources::embed(data_dir, emb, namespace, chunk).await?;
            report.embedded += chunk.len();
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
    use memory_store::filesystem::FsStorage;

    use super::*;
    use crate::ingest_queue::{
        ExtractionInput, ObservedInput, PersistInput, append_journal_entry, extraction_entry,
        observed_entry, persist_entry,
    };
    use crate::test_support::temp_dir;

    const NS: &str = "team";
    const SAID: &str = "2023-05-08T13:56:00.000Z";

    async fn observed(dir: &Path, id: &str, session: &str, text: &str) {
        let entry = observed_entry(&ObservedInput {
            at: Some("2026-11-09T13:20:35.895Z".to_owned()),
            namespace: NS.to_owned(),
            session_key: session.to_owned(),
            observation_id: id.to_owned(),
            role: Some("user".to_owned()),
            content: Some(text.to_owned()),
            ..ObservedInput::default()
        });
        append_journal_entry(dir, &entry).await;
    }

    #[tokio::test]
    async fn turns_come_back_dated_and_ordered_and_each_fact_links_to_its_own_turn() {
        let dir = temp_dir("memory-backfill-");
        let st = FsStorage::new(dir.path());
        let mut fm = MemoryFrontmatter::new(
            "mem-0000000a",
            MemoryCategory::Fact,
            SAID,
            SAID,
            "observe",
            NS,
        );
        fm.set("observedAt", SAID);
        st.write_memory(MemoryWrite {
            frontmatter: fm,
            content: "Melanie painted a lake sunrise last year".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        observed(dir.path(), "o1", "s1", "Caroline: how was the weekend?").await;
        observed(
            dir.path(),
            "o2",
            "s1",
            "Melanie: I painted a lake sunrise last year",
        )
        .await;
        observed(dir.path(), "o3", "s1", "Caroline: lovely").await;
        let ids: Vec<String> = ["o1", "o2", "o3"].iter().map(|s| (*s).to_owned()).collect();
        let batch = ExtractionInput {
            at: Some(SAID.to_owned()),
            namespace: NS.to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "o3".to_owned(),
            batch_id: "b1".to_owned(),
            observation_ids: ids.clone(),
            facts: 1,
            ..ExtractionInput::default()
        };
        append_journal_entry(dir.path(), &extraction_entry(&batch)).await;
        append_journal_entry(
            dir.path(),
            &persist_entry(&PersistInput {
                at: Some(SAID.to_owned()),
                namespace: NS.to_owned(),
                session_key: "s1".to_owned(),
                observation_id: "o3".to_owned(),
                batch_id: "b1".to_owned(),
                observation_ids: ids,
                verdict: "written".to_owned(),
                content: Some("Melanie painted a lake sunrise last year".to_owned()),
                memory_id: Some("mem-0000000a".to_owned()),
                ..PersistInput::default()
            }),
        )
        .await;

        let report = backfill(&st, dir.path(), None, &[], NS, 8, false)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((report.written, report.linked, report.unlinked), (3, 1, 0));
        let turns = sources::read(dir.path(), NS)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let got: Vec<(&str, u32, &str)> = turns
            .iter()
            .map(|t| (t.id.as_str(), t.pos, t.at.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("turn-o1", 0, SAID),
                ("turn-o2", 1, SAID),
                ("turn-o3", 2, SAID)
            ]
        );
        let fact = st
            .get_memory_by_id("mem-0000000a", None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("memory is gone"));
        assert_eq!(
            fact.frontmatter
                .get("sourceTurnIds")
                .map(JsonValue::to_json_string),
            Some("[\"turn-o2\"]".to_owned())
        );

        let again = backfill(&st, dir.path(), None, &[], NS, 8, false)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((again.written, again.existing, again.linked), (0, 3, 0));
    }
}
