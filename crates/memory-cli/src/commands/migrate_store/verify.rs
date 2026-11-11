use std::collections::BTreeMap;

use memory_core::js_json::JsonValue;
use memory_store::vectors::encode_f32le;
use sha2::{Digest as _, Sha256};

use super::side::Side;
use crate::pg_embedded::dist::hex;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Digest {
    pub memories: BTreeMap<String, (usize, String)>,
    pub state: BTreeMap<String, String>,
    pub vectors: BTreeMap<(String, String), (usize, String)>,
}

impl Digest {
    #[must_use]
    pub fn totals(&self) -> (usize, usize, usize) {
        (
            self.memories.values().map(|(n, _)| n).sum(),
            self.state.len(),
            self.vectors.values().map(|(n, _)| n).sum(),
        )
    }
}

/// Keys sorted at every depth: a jsonb round trip reorders nested objects.
#[must_use]
pub fn canonical(v: &JsonValue) -> String {
    match v {
        JsonValue::Object(entries) => {
            let mut e: Vec<&(String, JsonValue)> = entries.iter().collect();
            e.sort_by(|a, b| a.0.cmp(&b.0));
            let body: Vec<String> = e
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        JsonValue::String(k.clone()).to_json_string(),
                        canonical(v)
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
        JsonValue::Array(items) => {
            let body: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", body.join(","))
        }
        other => other.to_json_string(),
    }
}

fn field(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

pub async fn digest(side: &Side) -> Result<Digest, String> {
    let mut d = Digest::default();
    let mut by_ns: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
    for f in side.memories().await? {
        let ns = f
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let fm = JsonValue::Object(
            f.frontmatter
                .entries()
                .map(|(k, v)| (k.to_owned(), v.clone()))
                .collect(),
        );
        let id = f.frontmatter.id().unwrap_or_default().to_owned();
        by_ns
            .entry(ns)
            .or_default()
            .push((id, canonical(&fm), f.content));
    }
    for (ns, mut rows) in by_ns {
        rows.sort();
        let mut h = Sha256::new();
        for (id, fm, content) in &rows {
            field(&mut h, id.as_bytes());
            field(&mut h, fm.as_bytes());
            field(&mut h, content.as_bytes());
        }
        d.memories.insert(ns, (rows.len(), hex(&h.finalize())));
    }
    for k in side.keys().await? {
        if let Some(body) = side.read(&k).await? {
            d.state.insert(
                memory_store::renames::current_key(&k),
                hex(&Sha256::digest(body.as_bytes())),
            );
        }
    }
    for (ns, space) in side.vector_layout().await? {
        let mut rows = side.vector_rows(&ns, &space.id).await?;
        rows.sort_by(|a, b| a.hash.cmp(&b.hash));
        let mut h = Sha256::new();
        for r in &rows {
            field(&mut h, r.hash.as_bytes());
            field(&mut h, r.memory_id.as_bytes());
            field(&mut h, &encode_f32le(&r.v));
        }
        d.vectors
            .insert((ns, space.id), (rows.len(), hex(&h.finalize())));
    }
    Ok(d)
}

fn first_diff<K: Ord + Clone, V: PartialEq>(
    a: &BTreeMap<K, V>,
    b: &BTreeMap<K, V>,
) -> Option<(K, Option<&'static str>)> {
    let mut keys: Vec<&K> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().find_map(|k| match (a.get(k), b.get(k)) {
        (Some(_), None) => Some((k.clone(), Some("missing from the destination"))),
        (None, Some(_)) => Some((k.clone(), Some("only in the destination"))),
        (Some(x), Some(y)) if x != y => Some((k.clone(), None)),
        _ => None,
    })
}

/// The first unit and key where the two sides differ, or `None` when equal.
#[must_use]
pub fn compare(src: &Digest, dst: &Digest) -> Option<String> {
    let why = |w: Option<&str>| w.unwrap_or("content differs").to_owned();
    if let Some((ns, w)) = first_diff(&src.memories, &dst.memories) {
        let detail = match (src.memories.get(&ns), dst.memories.get(&ns)) {
            (Some((a, _)), Some((b, _))) if a != b => {
                format!("{a} in the source, {b} in the destination")
            }
            _ => why(w),
        };
        return Some(format!("memories: namespace {ns}: {detail}"));
    }
    if let Some((k, w)) = first_diff(&src.state, &dst.state) {
        return Some(format!("state: {k}: {}", why(w)));
    }
    if let Some(((ns, space), w)) = first_diff(&src.vectors, &dst.vectors) {
        let detail = match (
            src.vectors.get(&(ns.clone(), space.clone())),
            dst.vectors.get(&(ns.clone(), space.clone())),
        ) {
            (Some((a, _)), Some((b, _))) if a != b => {
                format!("{a} rows in the source, {b} in the destination")
            }
            _ => why(w),
        };
        return Some(format!("vectors: namespace {ns}, space {space}: {detail}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_at_every_depth() {
        let v = JsonValue::from_json_str(r#"{"b":1,"a":{"z":[{"y":2,"x":1}],"c":"s"}}"#)
            .unwrap_or(JsonValue::Null);
        assert_eq!(
            canonical(&v),
            r#"{"a":{"c":"s","z":[{"x":1,"y":2}]},"b":1}"#
        );
    }

    #[test]
    fn compare_names_the_first_differing_unit_and_key() {
        let mut a = Digest::default();
        a.state.insert("team/documents.json".into(), "x".into());
        a.memories.insert("team".into(), (2, "h".into()));
        let mut b = a.clone();
        assert_eq!(compare(&a, &b), None);
        b.state.insert("team/documents.json".into(), "y".into());
        assert_eq!(
            compare(&a, &b).as_deref(),
            Some("state: team/documents.json: content differs")
        );
        b.memories.insert("team".into(), (1, "h".into()));
        assert_eq!(
            compare(&a, &b).as_deref(),
            Some("memories: namespace team: 2 in the source, 1 in the destination")
        );
    }
}
