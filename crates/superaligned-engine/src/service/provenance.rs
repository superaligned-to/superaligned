use std::collections::BTreeSet;

use crate::core::graph::types::RELATION;
use crate::core::temporal::parse_instant;
use crate::core::types::{MemoryLink, ProvenanceSource, SourceOrigin};
use crate::core::vocab::Vocabulary;
use crate::service::ontology::default_ontology;
use serde_json::{Map, Value};

use crate::service::fault::Fault;
use crate::service::service::memory_id_shape;

pub(crate) const SOURCES_MAX: usize = 20;
pub(crate) const LINKS_MAX: usize = 50;
pub(crate) const QUOTE_MAX: usize = 2000;
pub(crate) const URL_MAX: usize = 2048;
pub(crate) const FIELD_MAX: usize = 500;
pub(crate) const LABEL_MAX: usize = 64;
pub(crate) const ATTRIBUTES_MAX: usize = 64;
pub(crate) const ATTRIBUTE_KEY_MAX: usize = 128;
pub(crate) const ATTRIBUTE_VALUE_MAX: usize = 4000;

const SOURCE_KEYS: [&str; 12] = [
    "kind",
    "id",
    "url",
    "title",
    "author",
    "channel",
    "observedAt",
    "quote",
    "turnId",
    "sessionKey",
    "charStart",
    "charEnd",
];

const LINK_KEYS: [&str; 4] = ["kind", "targetId", "label", "weight"];

fn bad<T>(msg: String) -> Result<T, Fault> {
    Err(Fault::bad_request(msg))
}

fn entries<'a>(
    raw: &'a Value,
    field: &str,
    max: usize,
    keys: &[&str],
) -> Result<Vec<&'a Map<String, Value>>, Fault> {
    let Value::Array(items) = raw else {
        return bad(format!("{field} must be an array"));
    };
    if items.len() > max {
        return bad(format!("{field} takes at most {max} entries"));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let Value::Object(o) = item else {
                return bad(format!("{field}[{i}] must be an object"));
            };
            match o.keys().find(|k| !keys.contains(&k.as_str())) {
                Some(k) => bad(format!(
                    "{field}[{i}].{k} is not a known field (valid fields: {})",
                    keys.join(", ")
                )),
                None => Ok(o),
            }
        })
        .collect()
}

fn text(o: &Map<String, Value>, at: &str, key: &str, max: usize) -> Result<Option<String>, Fault> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                return bad(format!("{at}.{key} must not be blank"));
            }
            if s.chars().count() > max {
                return bad(format!("{at}.{key} takes at most {max} characters"));
            }
            Ok(Some(s.to_owned()))
        }
        Some(_) => bad(format!("{at}.{key} must be a string")),
    }
}

fn opt_u64(o: &Map<String, Value>, at: &str, key: &str) -> Result<Option<u64>, Fault> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            Fault::bad_request(format!("{at}.{key} must be a non-negative integer"))
        }),
    }
}

pub(crate) fn parse_sources(
    raw: &Value,
    session_key: &str,
    now: &str,
) -> Result<Vec<ProvenanceSource>, Fault> {
    let mut out = Vec::new();
    for (i, o) in entries(raw, "sources", SOURCES_MAX, &SOURCE_KEYS)?
        .into_iter()
        .enumerate()
    {
        let at = format!("sources[{i}]");
        let quote = text(o, &at, "quote", QUOTE_MAX)?;
        let id = text(o, &at, "id", FIELD_MAX)?;
        let url = text(o, &at, "url", URL_MAX)?;
        if quote.is_none() && id.is_none() && url.is_none() {
            return bad(format!("{at} needs a quote, an id or a url"));
        }
        if let Some(u) = &url
            && !(u.starts_with("https://") || u.starts_with("http://"))
        {
            return bad(format!("{at}.url must be an http or https address"));
        }
        let observed_at = text(o, &at, "observedAt", FIELD_MAX)?;
        if let Some(t) = &observed_at
            && parse_instant(t).is_none()
        {
            return bad(format!("{at}.observedAt must be an ISO 8601 timestamp"));
        }
        let char_start = opt_u64(o, &at, "charStart")?;
        let char_end = opt_u64(o, &at, "charEnd")?;
        if let (Some(start), Some(end)) = (char_start, char_end)
            && end <= start
        {
            return bad(format!("{at}.charEnd must be greater than charStart"));
        }
        let source_session =
            text(o, &at, "sessionKey", FIELD_MAX)?.unwrap_or_else(|| session_key.to_owned());
        out.push(ProvenanceSource {
            session_key: source_session,
            turn_id: text(o, &at, "turnId", FIELD_MAX)?,
            observed_at: observed_at.unwrap_or_else(|| now.to_owned()),
            quote: quote.unwrap_or_default(),
            char_start,
            char_end,
            origin: SourceOrigin {
                kind: text(o, &at, "kind", FIELD_MAX)?,
                id,
                url,
                title: text(o, &at, "title", FIELD_MAX)?,
                author: text(o, &at, "author", FIELD_MAX)?,
                channel: text(o, &at, "channel", FIELD_MAX)?,
            },
        });
    }
    Ok(out)
}

fn label_shape(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[cfg(test)]
pub(crate) fn parse_links(raw: &Value, vocab: &Vocabulary) -> Result<Vec<MemoryLink>, Fault> {
    parse_links_with_refs(raw, vocab, None)
}

pub(crate) fn parse_links_with_refs(
    raw: &Value,
    vocab: &Vocabulary,
    refs: Option<&BTreeSet<&str>>,
) -> Result<Vec<MemoryLink>, Fault> {
    let kinds = if vocab.edges().is_empty() {
        default_ontology().vocab.link_names()
    } else {
        vocab.link_names()
    };
    let mut out: Vec<MemoryLink> = Vec::new();
    for (i, o) in entries(raw, "links", LINKS_MAX, &LINK_KEYS)?
        .into_iter()
        .enumerate()
    {
        let at = format!("links[{i}]");
        let raw_kind = o.get("kind").and_then(Value::as_str);
        let Some(kind) = raw_kind.filter(|k| kinds.contains(k)) else {
            if kinds.is_empty() {
                return bad(format!(
                    "{at}.kind: no public link kinds are enabled by this ontology"
                ));
            }
            return bad(format!("{at}.kind must be one of: {}", kinds.join(", ")));
        };
        let target_id = match o.get("targetId") {
            Some(Value::String(id))
                if memory_id_shape(id)
                    || refs.is_some_and(|known| {
                        let bare = id.strip_prefix('$').unwrap_or(id);
                        !bare.is_empty() && known.contains(bare)
                    }) =>
            {
                id.clone()
            }
            _ => {
                return bad(format!(
                    "{at}.targetId must match mem-<hex> or canonical UUID"
                ));
            }
        };
        let label = text(o, &at, "label", LABEL_MAX)?;
        if let Some(l) = &label
            && !label_shape(l)
        {
            return bad(format!(
                "{at}.label takes letters, digits, underscores, hyphens and dots"
            ));
        }
        if (kind == RELATION) != label.is_some() {
            return bad(format!(
                "{at}.label is required on a relation link and refused on any other"
            ));
        }
        let weight = match o.get("weight") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_f64().filter(|w| (0.0..=1.0).contains(w)) {
                Some(w) => Some(w),
                None => return bad(format!("{at}.weight must be a number from 0 to 1")),
            },
        };
        if out
            .iter()
            .any(|l| l.kind == kind && l.target_id == target_id)
        {
            return bad(format!("{at} repeats an earlier link"));
        }
        out.push(MemoryLink {
            kind: kind.to_owned(),
            target_id,
            label,
            weight,
        });
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AttributePatch {
    pub set: Vec<(String, String)>,
    pub removed: Vec<String>,
}

pub(crate) fn parse_attribute_patch(raw: &Value) -> Result<AttributePatch, Fault> {
    let field = "structuredAttributes";
    let Value::Object(o) = raw else {
        return bad(format!("{field} must be an object"));
    };
    if o.is_empty() || o.len() > ATTRIBUTES_MAX {
        return bad(format!("{field} takes 1 to {ATTRIBUTES_MAX} keys"));
    }
    let mut patch = AttributePatch::default();
    for (key, val) in o {
        if key.trim().is_empty() || key.chars().count() > ATTRIBUTE_KEY_MAX {
            return bad(format!(
                "{field} keys take 1 to {ATTRIBUTE_KEY_MAX} characters"
            ));
        }
        match val {
            Value::Null => patch.removed.push(key.clone()),
            Value::String(s) if s.chars().count() <= ATTRIBUTE_VALUE_MAX => {
                patch.set.push((key.clone(), s.clone()));
            }
            Value::String(_) => {
                return bad(format!(
                    "{field}.{key} takes at most {ATTRIBUTE_VALUE_MAX} characters"
                ));
            }
            _ => return bad(format!("{field}.{key} must be a string or null")),
        }
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: &str = "2026-03-01T00:00:00.000Z";

    fn vocab() -> Vocabulary {
        crate::service::ontology::default_ontology().vocab.clone()
    }

    fn refusal<T: std::fmt::Debug>(res: Result<T, Fault>) -> String {
        match res {
            Err(Fault::Service(e)) => e.msg,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_source_keeps_its_fields_and_defaults_its_instant() {
        let raw = json!([{
            "kind": "slack", "id": "C1/171", "url": "https://example.test/m/1",
            "title": "Launch thread", "author": "ada", "channel": "#launch",
            "quote": "  we ship Friday  ", "turnId": "turn-1",
            "sessionKey": "orig-sess", "charStart": 10, "charEnd": 25
        }]);
        let got = parse_sources(&raw, "s1", NOW).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].session_key, "orig-sess");
        assert_eq!(got[0].observed_at, NOW);
        assert_eq!(got[0].quote, "we ship Friday");
        assert_eq!(got[0].turn_id.as_deref(), Some("turn-1"));
        assert_eq!(got[0].char_start, Some(10));
        assert_eq!(got[0].char_end, Some(25));
        assert_eq!(got[0].origin.channel.as_deref(), Some("#launch"));
    }

    #[test]
    fn a_source_is_refused_when_it_cites_nothing_or_is_misshapen() {
        let no = |raw: Value| refusal(parse_sources(&raw, "s1", NOW));
        assert_eq!(
            no(json!([{"title": "t"}])),
            "sources[0] needs a quote, an id or a url"
        );
        assert_eq!(
            no(json!([{"quote": "q".repeat(QUOTE_MAX + 1)}])),
            "sources[0].quote takes at most 2000 characters"
        );
        assert_eq!(
            no(json!([{"url": "javascript:alert(1)"}])),
            "sources[0].url must be an http or https address"
        );
        assert_eq!(
            no(json!([{"quote": "q", "observedAt": "soon"}])),
            "sources[0].observedAt must be an ISO 8601 timestamp"
        );
        assert_eq!(
            no(json!([{"quote": "q", "page": 3}])),
            "sources[0].page is not a known field (valid fields: kind, id, url, title, author, channel, observedAt, quote, turnId, sessionKey, charStart, charEnd)"
        );
        assert_eq!(no(json!({"quote": "q"})), "sources must be an array");
        let many: Vec<Value> = (0..=SOURCES_MAX).map(|_| json!({"quote": "q"})).collect();
        assert_eq!(no(Value::Array(many)), "sources takes at most 20 entries");
    }

    #[test]
    fn a_link_parses_with_its_label_and_weight() {
        let raw = json!([
            {"kind": "supports", "targetId": "mem-aaaaaaaa"},
            {"kind": "relation", "targetId": "550e8400-e29b-41d4-a716-446655440000", "label": "rests_on", "weight": 0.4}
        ]);
        let got = parse_links(&raw, &vocab()).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(got[0], MemoryLink::new("supports", "mem-aaaaaaaa"));
        assert_eq!(got[1].target_id, "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(got[1].label.as_deref(), Some("rests_on"));
        assert_eq!(got[1].weight, Some(0.4));
    }

    #[test]
    fn a_link_is_refused_on_an_unknown_kind_a_bad_target_or_a_misplaced_label() {
        let no = |raw: Value| refusal(parse_links(&raw, &vocab()));
        assert_eq!(
            no(json!([{"kind": "related_to", "targetId": "mem-aaaaaaaa"}])),
            "links[0].kind must be one of: contradicts, corrects, elaborates, relation, supports"
        );
        assert_eq!(
            no(json!([{"kind": "supports", "targetId": "../etc"}])),
            "links[0].targetId must match mem-<hex> or canonical UUID"
        );
        assert_eq!(
            no(json!([{"kind": "relation", "targetId": "mem-aaaaaaaa"}])),
            "links[0].label is required on a relation link and refused on any other"
        );
        assert_eq!(
            no(json!([{"kind": "supports", "targetId": "mem-aaaaaaaa", "label": "x"}])),
            "links[0].label is required on a relation link and refused on any other"
        );
        assert_eq!(
            no(json!([{"kind": "supports", "targetId": "mem-aaaaaaaa", "weight": 1.5}])),
            "links[0].weight must be a number from 0 to 1"
        );
        assert_eq!(
            no(json!([
                {"kind": "supports", "targetId": "mem-aaaaaaaa"},
                {"kind": "supports", "targetId": "mem-aaaaaaaa"}
            ])),
            "links[1] repeats an earlier link"
        );
    }

    #[test]
    fn an_open_vocabulary_keeps_the_public_link_contract() {
        let vocab = Vocabulary::default();
        let link = |kind: &str| json!([{"kind": kind, "targetId": "mem-aaaaaaaa"}]);
        assert!(parse_links(&link("supports"), &vocab).is_ok());
        assert_eq!(
            refusal(parse_links(&link("rests_on"), &vocab)),
            "links[0].kind must be one of: contradicts, corrects, elaborates, relation, supports"
        );
        assert!(parse_links(&link("supersedes"), &vocab).is_err());
    }

    #[test]
    fn an_attribute_patch_splits_sets_from_removals() {
        let got = parse_attribute_patch(&json!({"owner": "ada", "draft": null}))
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(got.set, [("owner".to_owned(), "ada".to_owned())]);
        assert_eq!(got.removed, ["draft"]);
        assert_eq!(
            refusal(parse_attribute_patch(&json!({}))),
            "structuredAttributes takes 1 to 64 keys"
        );
        assert_eq!(
            refusal(parse_attribute_patch(&json!({"n": 3}))),
            "structuredAttributes.n must be a string or null"
        );
        assert_eq!(
            refusal(parse_attribute_patch(&json!(["a"]))),
            "structuredAttributes must be an object"
        );
    }
}
