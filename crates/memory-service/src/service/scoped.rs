use std::collections::BTreeMap;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::js_text::{js_length, js_to_lowercase, js_trim, js_utf16_slice};
use memory_core::pagination::{page_window, paginate};
use memory_core::temporal::{is_current, iso_instant, parse_instant};
use memory_core::types::{MemoryFile, MemoryFrontmatter};
use memory_store::port::{ListQuery, StorageLike};

use crate::fault::Fault;
use crate::request_filters::{request_instant, request_text};
use crate::rule_proposals::{
    RuleProposalsRequest, RuleProposalsResponse, page_rule_proposals, read_rule_proposals,
};

use super::MemoryService;
use super::read::{CountRequest, ListRequest};

pub const TITLE_MAX: usize = 80;
pub const COUNT_GROUPS_MAX: usize = 100;
const COUNT_GROUPINGS: [&str; 8] = [
    "category",
    "entityRef",
    "source",
    "tag",
    "subject",
    "threadId",
    "day",
    "week",
];

struct Item {
    id: String,
    title: String,
    namespace: String,
    content: String,
    category: String,
    importance: f64,
    created: String,
    agent: Option<String>,
    entity_ref: Option<String>,
}

impl Item {
    fn json(&self) -> JsonValue {
        let s = |v: &str| JsonValue::String(v.to_owned());
        let mut out = vec![
            ("id".to_owned(), s(&self.id)),
            ("title".to_owned(), s(&self.title)),
            ("namespace".to_owned(), s(&self.namespace)),
            ("kind".to_owned(), s("memory")),
            ("content".to_owned(), s(&self.content)),
            ("category".to_owned(), s(&self.category)),
            ("importance".to_owned(), JsonValue::Number(self.importance)),
            ("created".to_owned(), s(&self.created)),
        ];
        if let Some(agent) = &self.agent {
            out.push(("agent".to_owned(), s(agent)));
        }
        if let Some(entity) = &self.entity_ref {
            out.push(("entityRef".to_owned(), s(entity)));
        }
        JsonValue::Object(out)
    }
}

#[must_use]
pub fn title_of(content: &str) -> String {
    let line = content
        .split('\n')
        .find(|l| !js_trim(l).is_empty())
        .map_or("", js_trim);
    if js_length(line) > TITLE_MAX {
        format!("{}…", js_utf16_slice(line, 0, TITLE_MAX - 1))
    } else {
        line.to_owned()
    }
}

fn text_of(fm: &MemoryFrontmatter, key: &str) -> Option<String> {
    fm.get(key).and_then(JsonValue::as_str).map(str::to_owned)
}

fn effective_instant(fm: &MemoryFrontmatter) -> Option<f64> {
    let raw = text_of(fm, "observedAt").or_else(|| text_of(fm, "created"))?;
    parse_instant(&raw).filter(|ms| ms.is_finite())
}

fn week_key(ms: f64) -> String {
    use chrono::{Datelike, Duration, NaiveDate};
    let Some(at) = chrono::DateTime::from_timestamp_millis(ms as i64) else {
        return String::new();
    };
    let day = at.date_naive();
    let weekday = i64::from(day.weekday().number_from_monday());
    let thursday = day + Duration::days(4 - weekday);
    let start = NaiveDate::from_ymd_opt(thursday.year(), 1, 1).unwrap_or(thursday);
    let days = (thursday - start).num_days();
    let week = (days + 1 + 6) / 7;
    format!("{}-W{week:02}", thursday.year())
}

fn grouping_keys(group: &str, fm: &MemoryFrontmatter) -> Vec<String> {
    match group {
        "category" => text_of(fm, "category").into_iter().collect(),
        "entityRef" => text_of(fm, "entityRef").into_iter().collect(),
        "source" => text_of(fm, "source").into_iter().collect(),
        "tag" => fm
            .get("tags")
            .and_then(JsonValue::as_array)
            .map(|t| {
                t.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        "subject" => text_of(fm, "subject").into_iter().collect(),
        "threadId" => text_of(fm, "threadId").into_iter().collect(),
        _ => match effective_instant(fm) {
            None => Vec::new(),
            Some(ms) if group == "day" => iso_instant(ms)
                .map(|iso| iso[..10].to_owned())
                .into_iter()
                .collect(),
            Some(ms) => vec![week_key(ms)],
        },
    }
}

fn item_of(file: &MemoryFile, ns: &str) -> Item {
    let fm = &file.frontmatter;
    Item {
        id: text_of(fm, "id").unwrap_or_default(),
        title: title_of(&file.content),
        namespace: ns.to_owned(),
        content: file.content.clone(),
        category: text_of(fm, "category").unwrap_or_default(),
        importance: fm
            .get("importance")
            .and_then(|i| i.get("score"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.5),
        created: text_of(fm, "created").unwrap_or_default(),
        agent: text_of(fm, "agent").filter(|a| !a.is_empty()),
        entity_ref: text_of(fm, "entityRef").filter(|e| !e.is_empty()),
    }
}

fn list_json(
    primary: &str,
    read: &[String],
    items: &[&Item],
    total: usize,
    next: Option<&str>,
    counts: &[usize],
) -> JsonValue {
    let s = |v: &str| JsonValue::String(v.to_owned());
    let n = |v: usize| JsonValue::Number(v as f64);
    let namespace_counts = read
        .iter()
        .zip(counts)
        .map(|(name, c)| {
            JsonValue::Object(vec![
                ("name".to_owned(), s(name)),
                ("count".to_owned(), n(*c)),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        ("namespace".to_owned(), s(primary)),
        (
            "namespaces".to_owned(),
            JsonValue::Array(read.iter().map(|r| s(r)).collect()),
        ),
        (
            "memories".to_owned(),
            JsonValue::Array(
                items
                    .iter()
                    .map(|i| {
                        JsonValue::Object(vec![
                            ("id".to_owned(), s(&i.id)),
                            ("title".to_owned(), s(&i.title)),
                            ("namespace".to_owned(), s(&i.namespace)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "items".to_owned(),
            JsonValue::Array(items.iter().map(|i| i.json()).collect()),
        ),
        ("total".to_owned(), n(total)),
        ("nextCursor".to_owned(), next.map_or(JsonValue::Null, s)),
        (
            "summary".to_owned(),
            JsonValue::Object(vec![(
                "namespaceCounts".to_owned(),
                JsonValue::Array(namespace_counts),
            )]),
        ),
    ])
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn list_memories(
        &self,
        access: &AccessContext<'_>,
        req: &ListRequest,
    ) -> Result<JsonValue, Fault> {
        let read = access.read_namespaces;
        if let Some(search) = &req.search {
            match search {
                JsonValue::String(s) if js_length(s) <= 2000 => {}
                _ => return Err(Fault::range("search must be at most 2000 characters")),
            }
        }
        if let Some(entity) = &req.entity_ref {
            match entity {
                JsonValue::String(s) if !s.is_empty() => {}
                _ => return Err(Fault::range("entityRef must be a non-empty string")),
            }
        }
        let now = (self.clock.wall_ms)();
        let needle = req
            .search
            .as_ref()
            .and_then(JsonValue::as_str)
            .map_or(String::new(), |s| js_to_lowercase(js_trim(s)));
        let entity_filter = req.entity_ref.as_ref().and_then(JsonValue::as_str);
        let s = |v: &str| JsonValue::String(v.to_owned());
        let fingerprint = JsonValue::Array(vec![
            s(access.token_id),
            JsonValue::Array(read.iter().map(|r| s(r)).collect()),
            s(&needle),
            JsonValue::Null,
            entity_filter.map_or(JsonValue::Null, s),
        ])
        .to_json_string();
        if needle.is_empty() {
            let window = page_window(&req.page, &fingerprint, 100)?;
            if let Some(p) = self
                .storage
                .list_page(ListQuery {
                    namespaces: read,
                    scope: read,
                    entity_ref: entity_filter,
                    after: window.after.as_deref(),
                    limit: window.limit,
                    now_ms: now,
                })
                .await?
            {
                let items: Vec<Item> = p.items.iter().map(|(ns, f)| item_of(f, ns)).collect();
                let next = match items.last() {
                    Some(last) if p.has_more => {
                        Some(window.cursor(&format!("{}:{}", last.created, last.id)))
                    }
                    _ => None,
                };
                let counts: Vec<usize> = read
                    .iter()
                    .map(|name| {
                        p.counts
                            .iter()
                            .find(|(ns, _)| ns == name)
                            .map_or(0, |(_, n)| *n)
                    })
                    .collect();
                let refs: Vec<&Item> = items.iter().collect();
                return Ok(list_json(
                    access.write_namespace,
                    read,
                    &refs,
                    p.matched,
                    next.as_deref(),
                    &counts,
                ));
            }
        }
        let mut memories: Vec<Item> = Vec::new();
        for ns in read {
            for file in self.storage.read_all_memories(Some(ns)).await? {
                if is_current(&file.frontmatter, now) {
                    memories.push(item_of(&file, ns));
                }
            }
        }
        let matched: Vec<&Item> = memories
            .iter()
            .filter(|item| {
                entity_filter.is_none_or(|e| item.entity_ref.as_deref() == Some(e))
                    && js_to_lowercase(&format!(
                        "{} {} {} {}",
                        item.id,
                        item.content,
                        item.category,
                        item.agent.as_deref().unwrap_or("")
                    ))
                    .contains(&needle)
            })
            .collect();
        let page = paginate(
            &matched,
            &req.page,
            &fingerprint,
            |item| format!("{}:{}", item.created, item.id),
            true,
            100,
        )?;
        let counts: Vec<usize> = read
            .iter()
            .map(|name| memories.iter().filter(|i| &i.namespace == name).count())
            .collect();
        Ok(list_json(
            access.write_namespace,
            read,
            &page.items,
            page.total,
            page.next_cursor.as_deref(),
            &counts,
        ))
    }

    pub async fn count_memories(
        &self,
        access: &AccessContext<'_>,
        req: &CountRequest,
    ) -> Result<JsonValue, Fault> {
        let group = match req.group_by.as_str() {
            Some(g) if COUNT_GROUPINGS.contains(&g) => g.to_owned(),
            _ => {
                return Err(Fault::range(format!(
                    "groupBy must be one of {}",
                    COUNT_GROUPINGS.join(", ")
                )));
            }
        };
        let namespace = request_text("namespace", req.namespace.as_ref())?;
        let category = request_text("category", req.category.as_ref())?;
        let entity_ref = request_text("entityRef", req.entity_ref.as_ref())?;
        let since = request_instant("since", req.since.as_ref())?;
        let until = request_instant("until", req.until.as_ref())?;
        let read = access.read_namespaces;
        if let Some(ns) = &namespace
            && !access.can_read(ns)
        {
            return Err(Fault::service(
                crate::fault::ServiceCode::Forbidden,
                "Requested namespace is outside this read scope",
            ));
        }
        let since_ms = since.as_deref().and_then(parse_instant);
        let until_ms = until.as_deref().and_then(parse_instant);
        let now = (self.clock.wall_ms)();
        let scan: Vec<String> = match namespace {
            Some(ns) => vec![ns],
            None => read.to_vec(),
        };
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut total = 0usize;
        for ns in &scan {
            for file in self.storage.read_all_memories(Some(ns)).await? {
                let fm = &file.frontmatter;
                if !is_current(fm, now) {
                    continue;
                }
                if category
                    .as_deref()
                    .is_some_and(|c| text_of(fm, "category").as_deref() != Some(c))
                {
                    continue;
                }
                if entity_ref
                    .as_deref()
                    .is_some_and(|e| text_of(fm, "entityRef").as_deref() != Some(e))
                {
                    continue;
                }
                if since_ms.is_some() || until_ms.is_some() {
                    let Some(at) = effective_instant(fm) else {
                        continue;
                    };
                    if since_ms.is_some_and(|s| at < s) || until_ms.is_some_and(|u| at > u) {
                        continue;
                    }
                }
                total += 1;
                for key in grouping_keys(&group, fm) {
                    if key.is_empty() {
                        continue;
                    }
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
        }
        let mut groups: Vec<(String, usize)> = counts.into_iter().collect();
        groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        groups.truncate(COUNT_GROUPS_MAX);
        Ok(JsonValue::Object(vec![
            ("groupBy".to_owned(), JsonValue::String(group)),
            ("total".to_owned(), JsonValue::Number(total as f64)),
            (
                "groups".to_owned(),
                JsonValue::Array(
                    groups
                        .into_iter()
                        .map(|(key, count)| {
                            JsonValue::Object(vec![
                                ("key".to_owned(), JsonValue::String(key)),
                                ("count".to_owned(), JsonValue::Number(count as f64)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]))
    }

    pub async fn rule_proposals(
        &self,
        access: &AccessContext<'_>,
        req: &RuleProposalsRequest,
    ) -> Result<RuleProposalsResponse, Fault> {
        let proposals = read_rule_proposals(&self.data_dir).await?;
        page_rule_proposals(
            &proposals,
            req,
            access.read_namespaces,
            access.capabilities.admin,
        )
        .map_err(|e| Fault::range(e.message))
    }
}

pub struct ChangesScope {
    pub read: Vec<String>,
    pub namespace: Option<String>,
    pub memories: Vec<memory_core::types::MemoryFile>,
    pub corrections: Vec<crate::correction_ledger::CorrectionRecord>,
    pub now: String,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn changes_scope(
        &self,
        access: &AccessContext<'_>,
        namespace: Option<&JsonValue>,
    ) -> Result<ChangesScope, Fault> {
        let namespace = match namespace {
            None => None,
            Some(JsonValue::String(ns)) if !ns.is_empty() => Some(ns.as_str()),
            Some(_) => {
                return Err(Fault::range("namespace must be a non-empty string"));
            }
        };
        let read = access.read_namespaces;
        if let Some(ns) = namespace
            && !access.can_read(ns)
        {
            return Err(Fault::service(
                crate::fault::ServiceCode::Forbidden,
                "Requested namespace is outside this read scope",
            ));
        }
        let mut memories = Vec::new();
        let scan: Vec<String> = match namespace {
            Some(ns) => vec![ns.to_owned()],
            None => read.to_vec(),
        };
        for ns in &scan {
            memories.extend(self.storage.read_all_memories(Some(ns)).await?);
        }
        let corrections = crate::correction_ledger::read_corrections(&self.data_dir).await?;
        Ok(ChangesScope {
            read: read.to_vec(),
            namespace: namespace.map(str::to_owned),
            memories,
            corrections,
            now: self.now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_the_first_non_blank_line_cut_at_eighty_units() {
        assert_eq!(title_of("\n  \n  hello there \nsecond"), "hello there");
        assert_eq!(title_of(""), "");
        let long = "x".repeat(120);
        let title = title_of(&long);
        assert_eq!(js_length(&title), TITLE_MAX);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn iso_weeks_follow_the_thursday_rule() {
        let ms = |iso: &str| parse_instant(iso).unwrap_or(0.0);
        assert_eq!(week_key(ms("2025-12-31T23:30:00.000Z")), "2026-W01");
        assert_eq!(week_key(ms("2021-01-03T00:00:00.000Z")), "2020-W53");
        assert_eq!(week_key(ms("2026-02-16T00:00:00.000Z")), "2026-W08");
    }
}
