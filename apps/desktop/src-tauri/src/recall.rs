use serde::Serialize;
use serde_json::{Value, json};
use url::form_urlencoded;

const LIMIT: u64 = 8;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hit {
    pub id: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Abstained {
    pub similarity: f64,
    pub floor: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recall {
    pub context: String,
    pub hits: Vec<Hit>,
    pub abstained: Option<Abstained>,
    pub searched: bool,
}

pub fn body(prompt: &str) -> String {
    json!({"prompt": prompt, "withMemories": true, "limit": LIMIT}).to_string()
}

fn hits_of(list: Option<&Value>, key: &str) -> Vec<Hit> {
    list.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| {
                    Some(Hit {
                        id: m.get("id")?.as_str()?.to_owned(),
                        content: m.get(key)?.as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn shape(answer: &Value) -> Recall {
    let abstained = answer.get("abstained").and_then(|a| {
        Some(Abstained {
            similarity: a.get("similarity")?.as_f64()?,
            floor: a.get("floor")?.as_f64()?,
        })
    });

    Recall {
        context: answer
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        hits: hits_of(answer.get("memories"), "content"),
        abstained,
        searched: false,
    }
}

pub fn with_search(mut recall: Recall, page: &Value) -> Recall {
    recall.hits = hits_of(page.get("items"), "content");
    recall.searched = true;

    recall
}

fn query(prompt: &str, namespace: &str, extra: &[(&str, &str)]) -> String {
    let mut q = form_urlencoded::Serializer::new(String::new());

    for (k, v) in extra {
        q.append_pair(k, v);
    }

    q.append_pair("q", prompt);

    if !namespace.is_empty() {
        q.append_pair("namespace", namespace);
    }

    q.finish()
}

pub fn run(
    agent: &ureq::Agent,
    api: &str,
    namespace: &str,
    prompt: &str,
) -> Result<Recall, String> {
    let prompt = prompt.trim();

    if prompt.is_empty() {
        return Err("type something to recall".to_owned());
    }

    let url = if namespace.is_empty() {
        format!("{api}/v1/recalls")
    } else {
        format!(
            "{api}/v1/recalls?{}",
            form_urlencoded::Serializer::new(String::new())
                .append_pair("namespace", namespace)
                .finish()
        )
    };

    let mut res = agent
        .post(&url)
        .header("content-type", "application/json")
        .send(body(prompt))
        .map_err(|e| e.to_string())?;

    let code = res.status().as_u16();
    let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;

    if code != 200 {
        return Err(format!("memory answered {code}: {text}"));
    }

    let answer: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let recall = shape(&answer);

    if recall.abstained.is_none() && !recall.context.is_empty() {
        return Ok(recall);
    }

    let search = format!(
        "{api}/v1/memories?{}",
        query(prompt, namespace, &[("limit", &LIMIT.to_string())])
    );
    let page = crate::health::fetch_json(agent, &search)?;

    Ok(with_search(recall, &page))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_asks_for_memories_and_a_limit() {
        let v: Value = serde_json::from_str(&body("hi")).unwrap_or(Value::Null);

        assert_eq!(v["prompt"], "hi");
        assert_eq!(v["withMemories"], true);
        assert_eq!(v["limit"], LIMIT);
    }

    #[test]
    fn a_recall_answer_is_shaped_into_context_and_hits() {
        let r = shape(&json!({
            "context": "## Related\n- a",
            "memories": [{"id": "mem-1", "content": "a"}, {"id": "mem-2", "content": "b"}],
            "includedMemories": ["mem-1", "mem-2"]
        }));

        assert_eq!(r.context, "## Related\n- a");
        assert_eq!(r.hits.len(), 2);
        assert_eq!(r.hits[0].id, "mem-1");
        assert!(r.abstained.is_none());
        assert!(!r.searched);
    }

    #[test]
    fn an_abstained_answer_carries_its_similarity() {
        let r = shape(
            &json!({"context": "", "memories": [], "abstained": {"similarity": 0.31, "floor": 0.6}}),
        );

        assert_eq!(
            r.abstained,
            Some(Abstained {
                similarity: 0.31,
                floor: 0.6
            })
        );
        assert!(r.context.is_empty());
    }

    #[test]
    fn a_search_page_replaces_the_hits_and_marks_the_result_searched() {
        let r = with_search(
            shape(&json!({"context": "", "abstained": {"similarity": 0.3, "floor": 0.6}})),
            &json!({"items": [{"id": "mem-9", "content": "z"}], "total": 1}),
        );

        assert!(r.searched);
        assert_eq!(
            r.hits,
            vec![Hit {
                id: "mem-9".to_owned(),
                content: "z".to_owned()
            }]
        );
    }

    #[test]
    fn malformed_entries_are_skipped_not_fatal() {
        let r = shape(
            &json!({"context": "c", "memories": [{"id": "x"}, {"content": "y"}, {"id": "ok", "content": "fine"}]}),
        );

        assert_eq!(r.hits.len(), 1);
    }

    #[test]
    fn the_query_encodes_the_prompt_and_namespace() {
        let q = query("a b&c", "team", &[("limit", "8")]);

        assert_eq!(q, "limit=8&q=a+b%26c&namespace=team");
    }
}
