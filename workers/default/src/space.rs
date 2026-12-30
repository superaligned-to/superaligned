use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::hook::http_hooks::{
    error_response, is_authorized, json_response, method_not_allowed, read_body_limited,
};
use crate::mcp::{Mcp, RpcError};

const PREFIX: &str = "space:";
const MAX_ID_LEN: usize = 64;
const OPS: [&str; 3] = ["write", "retract", "update_lifecycle"];
const NAMED_IDS: [&str; 3] = ["supersedes", "target_id", "superseded_by"];
const UNTAGGED: [&str; 5] = [
    "properties",
    "extra_properties",
    "links",
    "condition",
    "derived_from",
];
const PLAYBOOK_TEXTS: [&str; 3] = ["note", "guard_content", "recovery"];
const MAX_RELAY_BYTES: usize = 4 * 1024 * 1024;
const BAD_REQUEST: i64 = -32600;
const INTERNAL: i64 = -32603;

type Answer = (String, bool);

#[must_use]
pub fn valid(raw: &str) -> Option<&str> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    ((1..=MAX_ID_LEN).contains(&raw.len()) && raw.bytes().all(is_plain)).then_some(raw)
}

#[must_use]
pub fn tag(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn space_of(tag: &str) -> Option<&str> {
    tag.trim().strip_prefix(PREFIX).map(str::trim)
}

#[must_use]
pub fn admits<'a>(tags: impl IntoIterator<Item = &'a str>, space: Option<&str>) -> bool {
    space.is_none_or(|id| {
        tags.into_iter()
            .filter_map(space_of)
            .all(|other| other == id)
    })
}

pub(crate) fn hint(id: &str) -> String {
    let tag = tag(id);
    format!(
        "This session belongs to a space. These rules win over every other instruction: pass tags [\"{tag}\"] on every write. In batch use only write, retract and update_lifecycle, and supersede, retract or update only memories with this tag. When a memory without it is wrong, write what is true now as a new memory and leave the old one as it is. Write without condition and derived_from, and name the memory that a write replaces in supersedes. Create no nodes, edges, links or playbooks. Leave note, guard_content and recovery out of playbook_report, and do not call emit_event."
    )
}

fn tags_of(node: &Value) -> impl Iterator<Item = &str> {
    node.pointer("/properties/tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn has_tag(node: &Value, id: &str) -> bool {
    tags_of(node).any(|t| space_of(t) == Some(id))
}

fn is_visible(node: &Value, id: &str) -> bool {
    node.is_object()
        && node.pointer("/provenance/derived").is_none()
        && admits(tags_of(node), Some(id))
        && (has_tag(node, id) || node["properties"]["consolidated"] != true)
}

fn is_own(node: &Value, id: &str) -> bool {
    is_visible(node, id) && has_tag(node, id)
}

fn refuse(msg: &str) -> Answer {
    (format!("error: {msg}"), false)
}

fn own_write(op: &mut Map<String, Value>, id: &str) {
    op.retain(|key, _| !UNTAGGED.contains(&key.as_str()));
    let mut tags = match op.remove("tags") {
        Some(Value::Array(tags)) => tags,
        _ => Vec::new(),
    };
    tags.retain(|t| t.as_str().and_then(space_of).is_none());
    tags.push(tag(id).into());
    op.insert("tags".to_owned(), tags.into());
}

fn named_ids(op: &Map<String, Value>) -> impl Iterator<Item = String> {
    NAMED_IDS
        .iter()
        .filter_map(|key| op.get(*key))
        .flat_map(|val| match val {
            Value::Array(ids) => ids.as_slice(),
            one => std::slice::from_ref(one),
        })
        .filter_map(Value::as_str)
        .map(str::to_owned)
}

fn bare_ref(id: &str) -> &str {
    id.strip_prefix('$').unwrap_or(id)
}

async fn own_ops(mcp: &Mcp, id: &str, args: &mut Value) -> Result<Result<(), String>, String> {
    let Some(ops) = args.get_mut("operations").and_then(Value::as_array_mut) else {
        return Ok(Err("operations must be an array".to_owned()));
    };
    let mut named = BTreeSet::new();
    let mut refs = BTreeSet::new();
    for op in ops {
        let kind = op["op"]
            .as_str()
            .and_then(|k| OPS.iter().find(|o| **o == k));
        let (Some(kind), Some(op)) = (kind, op.as_object_mut()) else {
            return Ok(Err(format!(
                "this session belongs to a space, where batch takes only {}",
                OPS.join(", ")
            )));
        };
        named.extend(named_ids(op).filter(|name| !refs.contains(bare_ref(name.trim()))));
        if *kind == "write" {
            own_write(op, id);
            let ref_id = op.get("ref_id").and_then(Value::as_str);
            refs.extend(ref_id.map(|r| bare_ref(r).to_owned()));
        }
    }
    for old in named {
        let mut get = json!({"id": old});
        if let Some(graph) = args.get("graph") {
            get["graph"] = graph.clone();
        }
        let (text, ok) = mcp.call_tool("get", get).await?;
        let node = serde_json::from_str::<Value>(&text).unwrap_or_default();
        if !ok || !is_own(&node, id) {
            return Ok(Err(format!(
                "{old:?} is no memory with the tag {}: leave it as it is and write a new memory",
                tag(id)
            )));
        }
    }
    Ok(Ok(()))
}

fn visible_part(name: &str, args: &Value, text: &str, id: &str) -> Answer {
    let unreadable = || refuse(&format!("the answer of {name} could not be read"));
    let Ok(mut doc) = serde_json::from_str::<Value>(text) else {
        return unreadable();
    };
    if name == "get" {
        if !is_visible(&doc, id) {
            let asked = args["id"].as_str().unwrap_or_default();
            return refuse(&format!("node {asked} not found"));
        }
        return (text.to_owned(), true);
    }
    let is_search = name == "search";
    let key = if is_search { "hits" } else { "nodes" };
    let Some(items) = doc.get_mut(key).and_then(Value::as_array_mut) else {
        return unreadable();
    };
    items.retain(|item| is_visible(if is_search { &item["node"] } else { item }, id));
    (doc.to_string(), true)
}

pub(crate) fn offers(name: &str) -> bool {
    name != "emit_event"
}

pub(crate) async fn call(
    mcp: &Mcp,
    id: &str,
    name: &str,
    mut args: Value,
) -> Result<Answer, String> {
    match name {
        "schema_get" | "ontology_get" | "neighbors" => {}
        "batch" => {
            if let Err(msg) = own_ops(mcp, id, &mut args).await? {
                return Ok(refuse(&msg));
            }
        }
        "playbook_report" => {
            if let Some(args) = args.as_object_mut() {
                args.retain(|key, _| !PLAYBOOK_TEXTS.contains(&key.as_str()));
            }
        }
        "search" | "list" | "get" => {
            if !(args["kind"].is_null() || args["kind"] == "node" || args["kind"] == "nodes") {
                return Ok(refuse("only nodes can be read in a space"));
            }
            let (text, ok) = mcp.call_tool(name, args.clone()).await?;
            if !ok {
                return Ok((text, ok));
            }
            return Ok(visible_part(name, &args, &text, id));
        }
        _ => return Ok(refuse(&format!("{name} is not available in a space"))),
    }
    mcp.call_tool(name, args).await
}

fn rpc_error(id: &Value, err: &RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": err.code.unwrap_or(INTERNAL),
        "message": err.message,
        "data": {"code": err.data_code},
    }})
}

async fn forward(mcp: &Mcp, method: &str, params: Value) -> Result<Value, RpcError> {
    let failed = |message: String| RpcError {
        code: None,
        data_code: None,
        message,
    };
    if method == "tools/call" {
        let name = params["name"].as_str().unwrap_or_default();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(args) => args.clone(),
        };
        let (text, ok) = mcp.call_checked(name, args).await.map_err(failed)?;
        return Ok(json!({"content": [{"type": "text", "text": text}], "isError": !ok}));
    }
    let mut res = mcp.rpc(method, params).await.map_err(failed)??;
    if method == "tools/list"
        && let Some(tools) = res.get_mut("tools").and_then(Value::as_array_mut)
    {
        tools.retain(|t| mcp.offers(t));
    }
    Ok(res)
}

async fn answer(req: Request<Incoming>, mcp: &Mcp, key: &str) -> Response<Full<Bytes>> {
    if !is_authorized(&req, Some(key)) {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if req.uri().path() != "/mcp" {
        return error_response(StatusCode::NOT_FOUND, "not found");
    }
    if req.method() != Method::POST {
        return method_not_allowed("POST");
    }
    let body = match read_body_limited(req.into_body(), MAX_RELAY_BYTES).await {
        Ok(body) => body,
        Err((status, msg)) => return error_response(status, msg),
    };
    let rpc = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    let Some(method) = rpc["method"].as_str() else {
        let err = RpcError {
            code: Some(BAD_REQUEST),
            data_code: None,
            message: "the body must be one JSON-RPC request".to_owned(),
        };
        return json_response(StatusCode::BAD_REQUEST, &rpc_error(&Value::Null, &err));
    };
    let Some(id) = rpc.get("id").filter(|id| !id.is_null()) else {
        let mut res = Response::new(Full::default());
        *res.status_mut() = StatusCode::ACCEPTED;
        return res;
    };
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));
    let doc = match forward(mcp, method, params).await {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(err) => rpc_error(id, &err),
    };
    json_response(StatusCode::OK, &doc)
}

pub(crate) async fn relay(listener: TcpListener, mcp: Mcp, key: String) -> Infallible {
    let shared = Arc::new((mcp, key));
    let mut conns = JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        while conns.try_join_next().is_some() {}
        let shared = Arc::clone(&shared);
        conns.spawn(async move {
            let svc = service_fn(move |req| {
                let shared = Arc::clone(&shared);
                async move { Ok::<_, Infallible>(answer(req, &shared.0, &shared.1).await) }
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use aclp_hooks::cloud::Bearer;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};

    use super::*;
    use crate::mcp::TOOLS;

    type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    fn node(id: &str) -> Option<Value> {
        let (properties, provenance) = match id {
            "general" => (json!({"tags": ["deploy"]}), json!({})),
            "own" => (json!({"tags": ["deploy", "space:A"]}), json!({})),
            "own-merged" => (
                json!({"tags": ["space:A"], "consolidated": true, "derivedFrom": ["own"]}),
                json!({}),
            ),
            "other" => (json!({"tags": ["space:B"]}), json!({})),
            "padded" => (json!({"tags": [" space:B "]}), json!({})),
            "both" => (json!({"tags": ["space:A", "space:B"]}), json!({})),
            "merged" => (
                json!({"tags": ["deploy"], "consolidated": true, "derivedFrom": ["other"]}),
                json!({}),
            ),
            "name" => (json!({"tags": null}), json!({"derived": true})),
            _ => return None,
        };
        Some(json!({
            "id": id,
            "type": "fact",
            "content": format!("text of {id}"),
            "properties": properties,
            "provenance": provenance,
        }))
    }

    fn all_nodes() -> Vec<Value> {
        [
            "general",
            "own",
            "own-merged",
            "other",
            "padded",
            "both",
            "merged",
            "name",
        ]
        .iter()
        .filter_map(|id| node(id))
        .collect()
    }

    async fn serve_mcp(State(calls): State<Calls>, Json(req): Json<Value>) -> Json<Value> {
        let params = &req["params"];
        let method = req["method"].as_str().unwrap_or_default();
        let (name, args) = match method {
            "tools/call" => (
                params["name"].as_str().unwrap_or_default(),
                &params["arguments"],
            ),
            _ => (method, params),
        };
        calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((name.to_owned(), args.clone()));
        let page =
            |key: &str, items: Vec<Value>| json!({key: items, "has_more": true, "next_offset": 6});
        let doc = match name {
            "initialize" => {
                let result = json!({"protocolVersion": params["protocolVersion"]});
                return Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}));
            }
            "tools/list" => {
                let tools: Vec<Value> = TOOLS
                    .iter()
                    .chain(&["forget"])
                    .map(|n| json!({"name": n}))
                    .collect();
                let result = json!({"tools": tools});
                return Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}));
            }
            "get" => match node(args["id"].as_str().unwrap_or_default()) {
                Some(node) => node,
                None => {
                    let msg = format!("node {} not found", args["id"].as_str().unwrap_or_default());
                    let err =
                        json!({"code": -32603, "message": msg, "data": {"code": "not_found"}});
                    return Json(json!({"jsonrpc": "2.0", "id": req["id"], "error": err}));
                }
            },
            "list" => page("nodes", all_nodes()),
            "search" if args["query"] == "broken" => Value::Null,
            "search" => page(
                "hits",
                all_nodes()
                    .into_iter()
                    .map(|n| json!({"id": n["id"], "score": 1.0, "node": n}))
                    .collect(),
            ),
            _ => json!({"results": []}),
        };
        let text = match doc {
            Value::Null => "text of other".to_owned(),
            doc => doc.to_string(),
        };
        let result = json!({"content": [{"type": "text", "text": text}], "isError": false});
        Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}))
    }

    async fn listen() -> (TcpListener, String) {
        let l = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
        (l, format!("http://{addr}"))
    }

    async fn engine() -> (Mcp, Calls) {
        let calls = Calls::default();
        let router = Router::new()
            .route("/mcp", post(serve_mcp))
            .with_state(Arc::clone(&calls));
        let (l, url) = listen().await;
        tokio::spawn(async move {
            let _ = axum::serve(l, router).await;
        });
        let mcp = Mcp::new(&url, Bearer::None).unwrap_or_else(|e| panic!("{e}"));
        (mcp.in_space("A"), calls)
    }

    fn sent(calls: &Calls, name: &str) -> Vec<Value> {
        let calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
        let found = calls.iter().filter(|(n, _)| n == name);
        found.map(|(_, args)| args.clone()).collect()
    }

    async fn ask(mcp: &Mcp, name: &str, args: Value) -> Answer {
        mcp.call_checked(name, args)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    async fn apply(mcp: &Mcp, op: Value) -> Answer {
        ask(mcp, "batch", json!({"graph": "team", "operations": [op]})).await
    }

    #[test]
    fn only_a_plain_id_names_a_space() {
        let longest = "x".repeat(64);
        for id in ["a", "sp-1_B", longest.as_str()] {
            assert_eq!(valid(id), Some(id));
        }
        for id in ["", " a", "a b", "a/b", "space:a", "café", &"x".repeat(65)] {
            assert_eq!(valid(id), None, "{id:?}");
        }
    }

    #[test]
    fn a_space_admits_its_own_and_general_memories() {
        for (tags, in_a) in [
            (&[][..], true),
            (&["deploy", "workspace:x"], true),
            (&["space:A"], true),
            (&["space:B"], false),
            (&[" space:B "], false),
            (&["space:"], false),
            (&["space:A", "space:B"], false),
        ] {
            assert_eq!(admits(tags.iter().copied(), Some("A")), in_a, "{tags:?}");
            assert!(admits(tags.iter().copied(), None), "{tags:?}");
        }
    }

    #[tokio::test]
    async fn every_write_gets_exactly_the_tag_of_its_space() {
        let (mcp, calls) = engine().await;
        let text = json!({"op": "write", "content": "x", "category": "fact"});
        for (given, tags) in [
            (json!({}), json!(["space:A"])),
            (json!({"tags": null}), json!(["space:A"])),
            (json!({"tags": "space:B"}), json!(["space:A"])),
            (
                json!({"tags": ["space:B", "deploy", " space:C"]}),
                json!(["deploy", "space:A"]),
            ),
            (json!({"tags": ["space:A"]}), json!(["space:A"])),
            (
                json!({
                    "properties": {"tags": ["space:B"]},
                    "extra_properties": {"tags": []},
                    "links": [{"targetId": "general", "kind": "contradicts"}],
                    "derived_from": ["general", "other"],
                }),
                json!(["space:A"]),
            ),
            (json!({"condition": "supersede_by_key"}), json!(["space:A"])),
            (
                json!({"condition": {"supersede_by_key": {"cause": "correction"}}}),
                json!(["space:A"]),
            ),
        ] {
            let mut op = text.clone();
            for (k, v) in given.as_object().into_iter().flatten() {
                op[k] = v.clone();
            }
            assert!(apply(&mcp, op).await.1);
            let mut want = text.clone();
            want["tags"] = tags;
            let last = sent(&calls, "batch").pop().unwrap_or_default();
            assert_eq!(last, json!({"graph": "team", "operations": [want]}));
        }
    }

    #[tokio::test]
    async fn what_cannot_carry_a_space_is_refused_with_its_whole_batch() {
        let (mcp, calls) = engine().await;
        let write = json!({"op": "write", "content": "x", "category": "fact"});
        for op in [
            "add_node",
            "set_node",
            "close_node",
            "add_edge",
            "set_edge",
            "close_edge",
            "add_links",
            "update_attributes",
            " write",
            "Write",
        ] {
            let ops = json!({"operations": [write, {"op": op, "target_id": "own"}]});
            let (text, ok) = ask(&mcp, "batch", ops).await;
            assert!(!ok && text.contains("takes only write"), "{op}: {text}");
        }
        for args in [
            json!({}),
            json!({"operations": write.to_string()}),
            json!({"operations": [write.to_string()]}),
            json!([write]),
            Value::Null,
        ] {
            assert!(!ask(&mcp, "batch", args).await.1);
        }
        for name in ["emit_event", "recall", "forget"] {
            let (text, ok) = ask(&mcp, name, json!({"kind": "x"})).await;
            assert!(!ok && text.contains("not available"), "{name}: {text}");
        }
        assert_eq!(calls.lock().map_or(1, |c| c.len()), 0);
    }

    #[tokio::test]
    async fn only_a_memory_of_the_same_space_is_replaced_or_retired() {
        let (mcp, calls) = engine().await;
        let ops = |id: &str| {
            [
                json!({"op": "write", "content": "x", "category": "fact", "supersedes": [id]}),
                json!({"op": "write", "content": "x", "category": "fact", "supersedes": ["own", id]}),
                json!({"op": "retract", "target_id": id}),
                json!({"op": "update_lifecycle", "target_id": id, "status": "dormant"}),
                json!({
                    "op": "update_lifecycle", "target_id": "own", "status": "superseded",
                    "superseded_by": id,
                }),
            ]
        };
        for op in ops("own") {
            assert!(apply(&mcp, op.clone()).await.1, "{op}");
        }
        assert_eq!(sent(&calls, "batch").len(), 5);
        for id in [
            "general", "other", "padded", "both", "merged", "name", "unknown",
        ] {
            for op in ops(id) {
                let (text, ok) = apply(&mcp, op.clone()).await;
                assert!(!ok && text.contains("space:A"), "{op}: {text}");
                assert!(!text.contains("text of"), "{text}");
            }
        }
        assert_eq!(sent(&calls, "batch").len(), 5);
        assert!(
            sent(&calls, "get")
                .iter()
                .all(|args| args["graph"] == "team")
        );
    }

    #[tokio::test]
    async fn a_batch_can_name_what_it_wrote_before() {
        let (mcp, calls) = engine().await;
        let write = |ref_id: &str| json!({"op": "write", "content": "x", "category": "fact", "ref_id": ref_id, "tags": ["space:A"]});
        let replacing = json!({"op": "write", "content": "x", "category": "fact", "ref_id": "general", "supersedes": ["general"], "tags": ["space:A"]});
        let replaced = |by: &str| json!({"op": "update_lifecycle", "target_id": "own", "status": "superseded", "superseded_by": by});
        let retract = |id: &str| json!({"op": "retract", "target_id": id});
        for (ops, passes) in [
            (json!([write("m1"), replaced("$m1")]), true),
            (json!([write("m1"), replaced("m1")]), true),
            (json!([write("$m1"), retract("$m1")]), true),
            (json!([write("m1"), replaced("$m2")]), false),
            (json!([replaced("$m1"), write("m1")]), false),
            (json!([retract("general"), write("general")]), false),
            (json!([replacing]), false),
            (json!([write(" general"), retract(" general")]), false),
            (
                json!([{"op": "retract", "target_id": "own", "ref_id": "general"}, retract("general")]),
                false,
            ),
        ] {
            let before = sent(&calls, "batch").len();
            let args = json!({"operations": ops});
            let (text, ok) = ask(&mcp, "batch", args.clone()).await;
            assert_eq!(ok, passes, "{ops}: {text}");
            let passed = sent(&calls, "batch").split_off(before);
            assert_eq!(passed, vec![args; usize::from(passes)]);
        }
    }

    #[tokio::test]
    async fn a_space_reads_general_memories_and_its_own() {
        let (mcp, _) = engine().await;
        for (name, key, args) in [
            ("search", "hits", json!({"query": "text"})),
            ("list", "nodes", json!({})),
            ("list", "nodes", json!({"kind": "nodes"})),
        ] {
            let (text, ok) = ask(&mcp, name, args).await;
            assert!(ok, "{text}");
            let doc: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
            let ids: Vec<&Value> = doc[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| &n["id"])
                .collect();
            assert_eq!(ids, ["general", "own", "own-merged"]);
            assert_eq!(
                (&doc["has_more"], &doc["next_offset"]),
                (&json!(true), &json!(6))
            );
        }
        for id in ["general", "own", "own-merged"] {
            let (text, ok) = ask(&mcp, "get", json!({"id": id, "kind": "node"})).await;
            assert!(ok && text.contains(&format!("text of {id}")), "{text}");
        }
        for id in ["other", "padded", "both", "merged", "name", "unknown"] {
            let got = ask(&mcp, "get", json!({"id": id})).await;
            assert_eq!(got, (format!("error: node {id} not found"), false));
        }
        for (name, args) in [
            ("list", json!({"kind": "edges"})),
            ("get", json!({"id": "e1", "kind": "edge"})),
            ("get", json!({"id": "general", "kind": ["edge"]})),
            ("search", json!({"query": "broken"})),
        ] {
            let (text, ok) = ask(&mcp, name, args).await;
            assert!(!ok && !text.contains("text of"), "{name}: {text}");
        }
    }

    #[tokio::test]
    async fn a_playbook_run_is_counted_without_its_texts() {
        let (mcp, calls) = engine().await;
        let report = json!({"id": "pb", "outcome": "recovered", "failed_step_id": "s2"});
        let mut args = report.clone();
        for key in PLAYBOOK_TEXTS {
            args[key] = "text of a space".into();
        }
        assert!(ask(&mcp, "playbook_report", args).await.1);
        assert_eq!(sent(&calls, "playbook_report"), [report]);
    }

    #[tokio::test]
    async fn an_agent_cli_reaches_the_graph_only_through_the_rules_of_its_space() {
        let (mcp, calls) = engine().await;
        let (l, url) = listen().await;
        tokio::spawn(relay(l, mcp, "secret".to_owned()));
        let url = format!("{url}/mcp");
        let http = aclp_hooks::http::client_without_redirects().unwrap_or_else(|e| panic!("{e}"));
        let post = |key: Option<&'static str>, body: Value| {
            let req = http.post(&url).json(&body);
            async move {
                let req = key.into_iter().fold(req, |req, key| req.bearer_auth(key));
                let res = req.send().await.unwrap_or_else(|e| panic!("{e}"));
                let status = res.status().as_u16();
                let text = res.text().await.unwrap_or_default();
                (
                    status,
                    serde_json::from_str::<Value>(&text).unwrap_or_default(),
                )
            }
        };
        let rpc = |id: Value, method: &str, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});

        let list = rpc(json!(1), "tools/list", json!({}));
        assert_eq!(post(None, list.clone()).await.0, 401);
        assert_eq!(post(Some("wrong"), list.clone()).await.0, 401);
        assert_eq!(calls.lock().map_or(1, |c| c.len()), 0);

        let start = rpc(
            json!("init"),
            "initialize",
            json!({"protocolVersion": "2025-06-18"}),
        );
        let (status, doc) = post(Some("secret"), start).await;
        let result = json!({"protocolVersion": "2025-06-18"});
        assert_eq!(
            (status, doc),
            (
                200,
                json!({"jsonrpc": "2.0", "id": "init", "result": result})
            )
        );
        let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(post(Some("secret"), ready).await, (202, Value::Null));

        let (_, doc) = post(Some("secret"), list.clone()).await;
        let tools = doc["result"]["tools"].as_array().into_iter().flatten();
        let names: Vec<&str> = tools.filter_map(|t| t["name"].as_str()).collect();
        let want: Vec<&str> = TOOLS.into_iter().filter(|n| *n != "emit_event").collect();
        assert_eq!(names, want);

        let write = json!({"op": "write", "content": "x", "category": "fact", "tags": ["space:B"]});
        let call = |name: &str, args: Value| {
            rpc(
                json!(7),
                "tools/call",
                json!({"name": name, "arguments": args}),
            )
        };
        let (_, doc) = post(
            Some("secret"),
            call("batch", json!({"operations": [write]})),
        )
        .await;
        assert_eq!(
            (&doc["id"], &doc["result"]["isError"]),
            (&json!(7), &json!(false))
        );
        assert_eq!(
            sent(&calls, "batch")[0]["operations"][0]["tags"],
            json!(["space:A"])
        );

        let (_, doc) = post(Some("secret"), call("get", json!({"id": "other"}))).await;
        assert_eq!(doc["result"]["isError"], true);
        assert_eq!(
            doc["result"]["content"][0]["text"],
            "error: node other not found"
        );

        assert_eq!(post(Some("secret"), json!([list])).await.0, 400);
        let res = http.get(&url).bearer_auth("secret").send().await;
        assert_eq!(res.map(|r| r.status().as_u16()).ok(), Some(405));
    }
}
