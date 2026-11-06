use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_core::access::AccessContext;
use memory_core::base64url::{base64_url_decode, base64_url_encode};
use memory_core::js_json::JsonValue;
use memory_core::pagination::{PageRequest, paginate};
use memory_core::temporal::parse_instant;
use memory_core::types::MemoryFile;
use memory_service::fault::{Fault, ServiceCode};
use memory_service::memory_fields::memory_fields;
use memory_service::random::{os_randomness, random_id};
use memory_service::request_filters::{request_instant, request_text};
use memory_service::service::{MemoryService, SearchRequest};
use memory_store::port::StorageLike;

use super::agent_conv::{n, obj, s};

const TTL_MS: u128 = 600_000;
const CAP: usize = 100;

pub struct SearchPageReq {
    pub cursor: Option<JsonValue>,
    pub text: JsonValue,
    pub limit: Option<JsonValue>,
    pub verbose: Option<JsonValue>,
    pub entity_ref: Option<JsonValue>,
    pub category: Option<JsonValue>,
    pub subject: Option<JsonValue>,
    pub thread_id: Option<JsonValue>,
    pub since: Option<JsonValue>,
    pub until: Option<JsonValue>,
    pub sort: Option<JsonValue>,
}

pub struct SearchPage {
    pub items: Vec<JsonValue>,
    pub total: usize,
    pub limit: usize,
    pub next_cursor: Option<String>,
}

impl SearchPage {
    pub fn into_json(self) -> JsonValue {
        obj(vec![
            ("items", JsonValue::Array(self.items)),
            ("total", n(self.total as f64)),
            ("limit", n(self.limit as f64)),
            (
                "nextCursor",
                self.next_cursor.as_deref().map_or(JsonValue::Null, s),
            ),
        ])
    }
}

struct Snap {
    id: String,
    scope: String,
    ids: Vec<String>,
    dups: BTreeMap<String, Vec<String>>,
    expires: u128,
}

static SNAPS: LazyLock<Mutex<HashMap<usize, Vec<Snap>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

struct Filters {
    entity_ref: Option<String>,
    category: Option<String>,
    subject: Option<String>,
    thread_id: Option<String>,
    since: Option<String>,
    until: Option<String>,
}

fn invalid() -> Fault {
    Fault::range("Invalid search cursor")
}

fn matches(file: &MemoryFile, f: &Filters) -> bool {
    if f.entity_ref.is_none()
        && f.category.is_none()
        && f.subject.is_none()
        && f.thread_id.is_none()
        && f.since.is_none()
        && f.until.is_none()
    {
        return true;
    }
    let fm = &file.frontmatter;
    let eq = |k: &str, want: &Option<String>| {
        want.as_deref()
            .is_none_or(|w| fm.get(k).and_then(JsonValue::as_str) == Some(w))
    };
    if !eq("entityRef", &f.entity_ref)
        || !eq("category", &f.category)
        || !eq("subject", &f.subject)
        || !eq("threadId", &f.thread_id)
    {
        return false;
    }
    let observed = fm.get("observedAt").and_then(JsonValue::as_str);
    let at = observed.map(|o| parse_instant(o).unwrap_or(f64::NAN));
    if let Some(since) = &f.since {
        let lim = parse_instant(since).unwrap_or(f64::NAN);
        match at {
            None => return false,
            Some(a) if a < lim => return false,
            _ => {}
        }
    }
    if let Some(until) = &f.until {
        let lim = parse_instant(until).unwrap_or(f64::NAN);
        match at {
            None => return false,
            Some(a) if a > lim => return false,
            _ => {}
        }
    }
    true
}

fn truthy(v: &JsonValue) -> bool {
    match v {
        JsonValue::Null => false,
        JsonValue::Bool(b) => *b,
        JsonValue::Number(x) => *x != 0.0 && !x.is_nan(),
        JsonValue::String(t) => !t.is_empty(),
        _ => true,
    }
}

fn decode(raw: &JsonValue) -> Result<(String, usize), Fault> {
    let JsonValue::String(text) = raw else {
        return Err(invalid());
    };
    if text.len() > 4096 {
        return Err(invalid());
    }
    let decoded = base64_url_decode(text).map_err(|_| invalid())?;
    let value = JsonValue::from_json_str(&decoded).map_err(|_| invalid())?;
    let id = value
        .get("id")
        .and_then(JsonValue::as_str)
        .ok_or_else(invalid)?;
    let offset = value
        .get("offset")
        .and_then(JsonValue::as_f64)
        .filter(|o| o.fract() == 0.0 && *o >= 0.0 && *o <= 9_007_199_254_740_991.0)
        .ok_or_else(invalid)?;
    Ok((id.to_owned(), offset as usize))
}

fn at_of(file: &MemoryFile) -> f64 {
    match file
        .frontmatter
        .get("observedAt")
        .and_then(JsonValue::as_str)
    {
        None => f64::NEG_INFINITY,
        Some(o) => parse_instant(o).unwrap_or(f64::NAN),
    }
}

pub async fn search_page<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    access: &AccessContext<'_>,
    req: &SearchPageReq,
) -> Result<SearchPage, Fault> {
    let limit = paginate::<String>(
        &[],
        &PageRequest {
            limit: req.limit.clone(),
            cursor: None,
        },
        "validate",
        String::clone,
        true,
        100,
    )?
    .limit;
    if let Some(v) = &req.verbose
        && !matches!(v, JsonValue::Bool(_))
    {
        return Err(Fault::range("verbose must be a boolean"));
    }
    let filters = Filters {
        entity_ref: request_text("entityRef", req.entity_ref.as_ref())?,
        category: request_text("category", req.category.as_ref())?,
        subject: request_text("subject", req.subject.as_ref())?,
        thread_id: request_text("threadId", req.thread_id.as_ref())?,
        since: request_instant("since", req.since.as_ref())?,
        until: request_instant("until", req.until.as_ref())?,
    };
    let recent = match &req.sort {
        None => false,
        Some(JsonValue::String(t)) if t == "relevance" => false,
        Some(JsonValue::String(t)) if t == "recent" => true,
        Some(_) => return Err(Fault::range("sort must be relevance or recent")),
    };
    let opt = |v: &Option<String>| v.as_deref().map_or(JsonValue::Null, s);
    let scope_key = JsonValue::Array(vec![
        s(access.token_id),
        JsonValue::Array(access.read_namespaces.iter().map(|n| s(n)).collect()),
        s(access.write_namespace),
        JsonValue::Bool(access.capabilities.admin),
        JsonValue::Bool(access.capabilities.maintain),
        req.text.clone(),
        opt(&filters.entity_ref),
        opt(&filters.category),
        opt(&filters.subject),
        opt(&filters.thread_id),
        opt(&filters.since),
        opt(&filters.until),
        s(if recent { "recent" } else { "relevance" }),
    ])
    .to_json_string();
    let key = std::ptr::from_ref(svc) as usize;
    {
        let mut all = SNAPS.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = all.entry(key).or_default();
        let now = now_ms();
        cache.retain(|snap| snap.expires > now);
    }
    let (id, mut offset) = match req.cursor.as_ref().filter(|c| truthy(c)) {
        Some(raw) => decode(raw)?,
        None => {
            let found = svc
                .search(
                    access,
                    &SearchRequest {
                        text: req.text.clone(),
                        limit: Some(100.0),
                        subject: filters.subject.clone().map(JsonValue::String),
                        thread_id: filters.thread_id.clone().map(JsonValue::String),
                    },
                )
                .await?;
            let mut rows: Vec<(String, String, String, f64)> = Vec::new();
            for (found_id, _) in &found {
                match svc.get(access, &s(found_id)).await {
                    Ok(file) => {
                        if !matches(&file, &filters) {
                            continue;
                        }
                        let ns = file
                            .frontmatter
                            .get("namespace")
                            .and_then(JsonValue::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        rows.push((found_id.clone(), file.content.clone(), ns, at_of(&file)));
                    }
                    Err(Fault::Service(e)) if e.code == ServiceCode::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            if recent {
                rows.sort_by(|a, b| {
                    let d = b.3 - a.3;
                    if d > 0.0 {
                        std::cmp::Ordering::Greater
                    } else if d < 0.0 {
                        std::cmp::Ordering::Less
                    } else {
                        a.0.encode_utf16().cmp(b.0.encode_utf16())
                    }
                });
            }
            let triples: Vec<(String, String, String)> = rows
                .iter()
                .map(|r| (r.0.clone(), r.1.clone(), r.2.clone()))
                .collect();
            let groups = svc.duplicate_groups(&triples).await?;
            let absorbed: HashSet<&String> = groups.values().flatten().collect();
            let mut ids = Vec::new();
            let mut dups = BTreeMap::new();
            for r in &rows {
                if absorbed.contains(&r.0) {
                    continue;
                }
                ids.push(r.0.clone());
                if let Some(g) = groups.get(&r.0) {
                    dups.insert(r.0.clone(), g.clone());
                }
            }
            let id = random_id(&*os_randomness());
            let mut all = SNAPS.lock().unwrap_or_else(PoisonError::into_inner);
            let cache = all.entry(key).or_default();
            while cache.len() >= CAP {
                cache.remove(0);
            }
            cache.push(Snap {
                id: id.clone(),
                scope: scope_key.clone(),
                ids,
                dups,
                expires: now_ms() + TTL_MS,
            });
            (id, 0)
        }
    };
    let (ids, dups) = {
        let all = SNAPS.lock().unwrap_or_else(PoisonError::into_inner);
        let snap = all
            .get(&key)
            .and_then(|c| c.iter().find(|x| x.id == id))
            .filter(|x| x.scope == scope_key)
            .ok_or_else(|| {
                Fault::range("Search cursor expired or filters changed; start a new search")
            })?;
        (snap.ids.clone(), snap.dups.clone())
    };
    if offset > ids.len() {
        return Err(invalid());
    }
    let verbose = req.verbose == Some(JsonValue::Bool(true));
    let mut items = Vec::new();
    while offset < ids.len() && items.len() < limit {
        let memory_id = &ids[offset];
        offset += 1;
        match svc.get(access, &s(memory_id)).await {
            Ok(file) => {
                let mut f = vec![
                    ("id".to_owned(), s(memory_id)),
                    ("content".to_owned(), s(&file.content)),
                ];
                if let Some(g) = dups.get(memory_id) {
                    f.push((
                        "duplicates".to_owned(),
                        JsonValue::Array(g.iter().map(|d| s(d)).collect()),
                    ));
                }
                if verbose
                    && let JsonValue::Object(extra) =
                        memory_fields(&file.frontmatter, access.capabilities.admin)
                {
                    f.extend(extra);
                }
                items.push(JsonValue::Object(f));
            }
            Err(Fault::Service(e)) if e.code == ServiceCode::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let next_cursor = (offset < ids.len()).then(|| {
        let raw = obj(vec![("id", s(&id)), ("offset", n(offset as f64))]).to_json_string();
        base64_url_encode(raw.as_bytes())
    });
    Ok(SearchPage {
        items,
        total: ids.len(),
        limit,
        next_cursor,
    })
}
