#![recursion_limit = "256"]

use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, Booted, boot, runtime};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{exchange, parse, wire};
use bfm_tests::temp_dir;
use serde_json::{Value, json};

struct Daemon {
    live: Booted,
    _dir: bfm_tests::TempDir,
}

async fn start() -> Daemon {
    let dir = temp_dir("bfm-provenance-");
    let cfg = json!({
        "data_dir": dir.path().to_string_lossy(),
        "storage_driver": "postgres",
        "database_url": dir.database_url(),
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
    });
    let cfg = parse_config(&cfg, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    Daemon { live, _dir: dir }
}

struct Res {
    status: u16,
    body: Value,
}

async fn call(port: u16, method: &str, target: &str, body: Option<&Value>) -> Res {
    let host = format!("127.0.0.1:{port}");
    let mut spec = json!({"method": method, "target": target, "headers": [["Host", "{host}"]]});
    if let Some(b) = body {
        spec["headers"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("headers"))
            .push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    Res {
        status: res.status,
        body: serde_json::from_str(&res.body).unwrap_or(Value::Null),
    }
}

async fn get(port: u16, target: &str) -> Res {
    call(port, "GET", target, None).await
}

async fn post(port: u16, target: &str, body: &Value) -> Res {
    call(port, "POST", target, Some(body)).await
}

/// One MCP tool call: the tool's JSON result, or the JSON-RPC error.
async fn tool(port: u16, name: &str, args: &Value) -> Result<Value, Value> {
    let rpc = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let res = post(port, "/mcp", &rpc).await;
    if let Some(err) = res.body.get("error") {
        return Err(err.clone());
    }
    let text = res.body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result in {}", res.body));
    Ok(serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}")))
}

async fn write(port: u16, body: &Value) -> String {
    let res = post(port, "/v1/memories", body).await;
    assert_eq!(res.status, 200, "{}", res.body);
    res.body["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no id in {}", res.body))
        .to_owned()
}

fn fact(content: &str) -> Value {
    json!({"content": content, "category": "decision"})
}

fn with(mut base: Value, extra: Value) -> Value {
    if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
        b.extend(e.clone());
    }
    base
}

fn run<F: std::future::Future<Output = ()>>(test: impl FnOnce(u16) -> F) {
    let rt = runtime().unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(async {
        let d = start().await;
        test(d.live.port()).await;
        d.live.stop().await;
    });
}

const SOURCE: &str = r##"{"kind": "slack", "id": "C1/1712", "url": "https://example.test/archives/C1/p1712", "title": "Launch thread", "author": "ada", "channel": "#launch", "observedAt": "2026-03-01T10:00:00.000Z", "quote": "we ship the importer on Friday", "turnId": "t-7"}"##;

fn source() -> Value {
    serde_json::from_str(SOURCE).unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn an_http_write_stores_its_sources_and_links_on_the_memory() {
    run(|port| async move {
        let base = write(port, &fact("The importer ships on Friday.")).await;
        let body = with(
            fact("Ada confirmed the Friday ship date in the launch thread."),
            json!({
                "sessionKey": "thread-9",
                "sources": [source()],
                "links": [
                    {"kind": "supports", "targetId": base},
                    {"kind": "relation", "label": "rests_on", "targetId": base, "weight": 0.4}
                ]
            }),
        );
        let id = write(port, &body).await;
        let fm = get(port, &format!("/v1/memories/{id}")).await.body["frontmatter"].clone();
        assert_eq!(
            fm["sources"],
            json!([with(json!({"sessionKey": "thread-9"}), source())]),
            "{fm}"
        );
        assert_eq!(
            fm["links"],
            json!([
                {"kind": "supports", "targetId": base},
                {"kind": "relation", "targetId": base, "label": "rests_on", "weight": 0.4}
            ])
        );
        assert_eq!(fm["threadId"], "thread-9");
    });
}

#[test]
fn an_mcp_write_stores_its_sources_and_links_on_the_memory() {
    run(|port| async move {
        let base = write(port, &fact("The importer ships on Friday.")).await;
        let args = with(
            fact("Grace disputes the Friday ship date."),
            json!({
                "sources": [{"quote": "Friday is not happening", "author": "grace"}],
                "links": [{"kind": "contradicts", "targetId": base, "weight": 0.9}]
            }),
        );
        let out = tool(port, "memory_write", &args)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out["duplicate"], false, "{out}");
        let got = tool(port, "memory_get", &json!({"id": out["id"]}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let fm = &got["frontmatter"];
        assert_eq!(fm["sources"][0]["quote"], "Friday is not happening");
        assert_eq!(fm["sources"][0]["author"], "grace");
        assert_eq!(fm["sources"][0]["sessionKey"], "direct");
        assert!(fm["sources"][0]["observedAt"].is_string(), "{fm}");
        assert_eq!(
            fm["links"],
            json!([{"kind": "contradicts", "targetId": base, "weight": 0.9}])
        );
    });
}

#[test]
fn a_write_with_invalid_provenance_is_refused_whole() {
    run(|port| async move {
        let base = write(port, &fact("The importer ships on Friday.")).await;
        let cases = [
            (
                json!({"links": [{"kind": "supports", "targetId": "mem-00000000deadbeef"}]}),
                "links[0].targetId names no stored memory: mem-00000000deadbeef",
            ),
            (
                json!({"links": [{"kind": "related_to", "targetId": base}]}),
                "links[0].kind must be one of: supports, contradicts, elaborates, corrects, relation",
            ),
            (
                json!({"links": [{"kind": "relation", "targetId": base}]}),
                "links[0].label is required on a relation link and refused on any other",
            ),
            (
                json!({"sources": [{"quote": "q".repeat(2001)}]}),
                "sources[0].quote takes at most 2000 characters",
            ),
            (
                json!({"sources": [{"title": "untraceable"}]}),
                "sources[0] needs a quote, an id or a url",
            ),
        ];
        for (extra, message) in cases {
            let body = with(fact("A claim that must not be stored."), extra);
            let res = post(port, "/v1/memories", &body).await;
            assert_eq!(res.status, 400, "{}", res.body);
            assert_eq!(res.body["error"]["message"], message, "{}", res.body);
            let err = tool(port, "memory_write", &body)
                .await
                .err()
                .unwrap_or_else(|| panic!("mcp accepted {body}"));
            assert_eq!(err["code"], -32602, "{err}");
            assert_eq!(err["message"], message);
        }
        let listed = get(port, "/v1/memories").await;
        assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));
    });
}

#[test]
fn a_replayed_idempotency_key_stores_the_provenance_once() {
    run(|port| async move {
        let base = write(port, &fact("The importer ships on Friday.")).await;
        let body = with(
            fact("Ada confirmed the Friday ship date."),
            json!({
                "idempotencyKey": "evidence-1",
                "sources": [source()],
                "links": [{"kind": "supports", "targetId": base}]
            }),
        );
        let id = write(port, &body).await;
        let again = post(port, "/v1/memories", &body).await;
        assert_eq!(again.status, 200, "{}", again.body);
        assert_eq!(again.body["duplicate"], true);
        let mcp = tool(port, "memory_write", &body)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(mcp["duplicate"], true, "{mcp}");
        let listed = get(port, "/v1/memories").await;
        assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(2));
        let fm = get(port, &format!("/v1/memories/{id}")).await.body["frontmatter"].clone();
        assert_eq!(fm["links"].as_array().map(Vec::len), Some(1));
        assert_eq!(fm["sources"].as_array().map(Vec::len), Some(1));
    });
}

#[test]
fn an_http_patch_merges_attributes_in_place_and_keeps_a_trail() {
    run(|port| async move {
        let body = with(
            fact("We chose SQLite for the desktop store."),
            json!({"structuredAttributes": {"owner": "ada", "draft": "yes"}}),
        );
        let id = write(port, &body).await;
        let path = format!("/v1/memories/{id}");
        let patch = json!({"structuredAttributes": {"owner": "grace", "rationale": "one file", "draft": null}});
        let res = call(port, "PATCH", &path, Some(&patch)).await;
        assert_eq!(res.status, 200, "{}", res.body);
        let fm = get(port, &path).await.body["frontmatter"].clone();
        assert_eq!(fm, res.body["frontmatter"]);
        assert_eq!(fm["id"], id.as_str());
        assert_eq!(fm["status"], "active");
        assert_eq!(
            fm["structuredAttributes"],
            json!({"owner": "grace", "rationale": "one file"})
        );
        let edits = fm["attributeEdits"].as_array().cloned().unwrap_or_default();
        assert_eq!(edits.len(), 1, "{fm}");
        assert_eq!(edits[0]["at"], fm["updated"]);
        assert_eq!(
            edits[0]["set"],
            json!({"owner": "grace", "rationale": "one file"})
        );
        assert_eq!(edits[0]["removed"], json!(["draft"]));
        assert_eq!(
            edits[0]["previous"],
            json!({"owner": "ada", "draft": "yes"})
        );
        let listed = get(port, "/v1/memories").await;
        assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));

        let same = call(port, "PATCH", &path, Some(&patch)).await;
        assert_eq!(same.status, 200, "{}", same.body);
        assert_eq!(same.body["frontmatter"], fm, "a patch that changes nothing");

        for (bad, status) in [
            (json!({"structuredAttributes": {"owner": 3}}), 400),
            (json!({"structuredAttributes": {}}), 400),
            (json!({}), 400),
        ] {
            let res = call(port, "PATCH", &path, Some(&bad)).await;
            assert_eq!(res.status, status, "{}", res.body);
        }
        let missing = call(
            port,
            "PATCH",
            "/v1/memories/mem-00000000deadbeef",
            Some(&patch),
        )
        .await;
        assert_eq!(missing.status, 404, "{}", missing.body);
    });
}

#[test]
fn the_mcp_update_tool_merges_attributes_in_place() {
    run(|port| async move {
        let id = write(port, &fact("We chose SQLite for the desktop store.")).await;
        let args = json!({"id": id, "structuredAttributes": {"owner": "ada"}});
        let out = tool(port, "memory_update", &args)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out["frontmatter"]["id"], id.as_str());
        assert_eq!(
            out["frontmatter"]["structuredAttributes"],
            json!({"owner": "ada"})
        );
        let args =
            json!({"id": id, "structuredAttributes": {"owner": null, "decidedAt": "2026-03-01"}});
        let out = tool(port, "memory_update", &args)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            out["frontmatter"]["structuredAttributes"],
            json!({"decidedAt": "2026-03-01"})
        );
        assert_eq!(
            out["frontmatter"]["attributeEdits"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        let bad = tool(
            port,
            "memory_update",
            &json!({"id": id, "structuredAttributes": {"owner": 3}}),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("a number was accepted"));
        assert_eq!(bad["code"], -32602, "{bad}");
        let listed = tool(port, "memory_list", &json!({}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(listed["items"].as_array().map(Vec::len), Some(1));
    });
}

fn edge<'a>(graph: &'a Value, from: &str, kind: &str) -> &'a Value {
    graph["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["from"] == from && e["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} edge from {from} in {graph}"))
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("no node {id} in {graph}"))
}

#[test]
fn the_graph_returns_edge_labels_and_weights_and_attributes_on_request() {
    run(|port| async move {
        let base = write(
            port,
            &with(
                fact("The importer ships on Friday."),
                json!({"entityRef": "project:importer", "structuredAttributes": {"owner": "ada"}}),
            ),
        )
        .await;
        let id = write(
            port,
            &with(
                fact("QA signed off on the importer."),
                json!({"links": [
                    {"kind": "supports", "targetId": base, "weight": 0.25},
                    {"kind": "relation", "label": "rests_on", "targetId": base},
                    {"kind": "elaborates", "targetId": base}
                ]}),
            ),
        )
        .await;
        let patch = json!({"structuredAttributes": {"chosen": "friday"}});
        let res = call(port, "PATCH", &format!("/v1/memories/{base}"), Some(&patch)).await;
        assert_eq!(res.status, 200, "{}", res.body);

        let plain = get(port, "/v1/graph").await.body;
        assert!(node(&plain, &base).get("structuredAttributes").is_none());
        let supports = edge(&plain, &id, "supports");
        assert_eq!(supports["to"], base.as_str());
        assert_eq!(supports["weight"], 0.25);
        assert!(supports.get("label").is_none(), "{supports}");
        let relation = edge(&plain, &id, "relation");
        assert_eq!(relation["label"], "rests_on");
        assert_eq!(relation["weight"], 0.5);
        assert_eq!(edge(&plain, &id, "elaborates")["weight"], 0.75);
        assert!(edge(&plain, &base, "about").get("label").is_none());

        let full = get(port, "/v1/graph?attributes=true").await.body;
        assert_eq!(
            node(&full, &base)["structuredAttributes"],
            json!({"owner": "ada", "chosen": "friday"})
        );
        assert!(node(&full, &id).get("structuredAttributes").is_none());
        assert_eq!(full["edges"], plain["edges"]);
    });
}

#[test]
fn links_added_to_a_stored_memory_close_a_cycle_and_repeat_as_a_no_op() {
    run(|port| async move {
        let a = write(port, &fact("The importer ships on Friday.")).await;
        let b = write(
            port,
            &with(
                fact("QA signed off on the importer."),
                json!({"links": [{"kind": "supports", "targetId": a}]}),
            ),
        )
        .await;
        let path = format!("/v1/memories/{a}/links");
        let back = json!({"kind": "relation", "label": "rests_on", "targetId": b, "weight": 0.4});
        let body = json!({"links": [back, {"kind": "elaborates", "targetId": b}]});
        let res = post(port, &path, &body).await;
        assert_eq!(res.status, 200, "{}", res.body);
        let fm = get(port, &format!("/v1/memories/{a}")).await.body["frontmatter"].clone();
        assert_eq!(fm, res.body["frontmatter"]);
        assert_eq!(fm["id"], a.as_str());
        assert_eq!(fm["links"], body["links"], "{fm}");

        let graph = get(port, "/v1/graph").await.body;
        assert_eq!(edge(&graph, &b, "supports")["to"], a.as_str());
        let relation = edge(&graph, &a, "relation");
        assert_eq!(relation["to"], b.as_str());
        assert_eq!(relation["label"], "rests_on");
        assert_eq!(relation["weight"], 0.4);
        assert_eq!(edge(&graph, &a, "elaborates")["to"], b.as_str());

        let again = json!({"links": [
            {"kind": "relation", "label": "other", "targetId": b, "weight": 0.9},
            {"kind": "elaborates", "targetId": b}
        ]});
        let same = post(port, &path, &again).await;
        assert_eq!(same.status, 200, "{}", same.body);
        assert_eq!(same.body["frontmatter"], fm, "a link already held");
        let listed = get(port, "/v1/memories").await;
        assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(2));

        for bad in [
            json!({}),
            json!({"links": {}}),
            json!({"links": [{"kind": "blocks", "targetId": b}]}),
            json!({"links": [{"kind": "relation", "targetId": b}]}),
            json!({"links": [{"kind": "supports", "targetId": a}]}),
            json!({"links": [{"kind": "corrects", "targetId": b}, {"kind": "supports", "targetId": "mem-00000000deadbeef"}]}),
        ] {
            let res = post(port, &path, &bad).await;
            assert_eq!(res.status, 400, "{bad} {}", res.body);
            assert_eq!(res.body["error"]["code"], "invalid_request");
        }
        let kept = get(port, &format!("/v1/memories/{a}")).await.body["frontmatter"].clone();
        assert_eq!(kept, fm, "a refused request adds nothing");

        let missing = post(port, "/v1/memories/mem-00000000deadbeef/links", &body).await;
        assert_eq!(missing.status, 404, "{}", missing.body);
        assert_eq!(missing.body["error"]["code"], "not_found");
    });
}

async fn replaced_pair(port: u16) -> (String, String) {
    let keyed =
        json!({"entityRef": "project:importer", "structuredAttributes": {"field": "ship_day"}});
    let old = write(
        port,
        &with(fact("The importer ships on Friday."), keyed.clone()),
    )
    .await;
    let new = write(port, &with(fact("The importer ships on Monday."), keyed)).await;
    (old, new)
}

fn ids(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["id"].as_str())
        .collect()
}

#[test]
fn a_replaced_memory_is_readable_over_http_and_stays_out_of_lists_and_search() {
    run(|port| async move {
        let (old, new) = replaced_pair(port).await;
        let res = get(port, &format!("/v1/memories/{old}")).await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert_eq!(res.body["content"], "The importer ships on Friday.");
        assert_eq!(res.body["frontmatter"]["status"], "superseded");
        assert_eq!(res.body["frontmatter"]["supersededBy"], new.as_str());

        let many = get(port, &format!("/v1/memories?ids={old},{new}")).await;
        assert_eq!(ids(&many.body), [old.as_str(), new.as_str()]);
        assert_eq!(many.body["items"][0]["supersededBy"], new.as_str());
        assert_eq!(many.body["items"][0]["status"], "superseded");
        assert!(many.body["items"][1].get("status").is_none());

        assert_eq!(ids(&get(port, "/v1/memories").await.body), [new.as_str()]);
        let found = get(port, "/v1/memories?q=importer%20ships").await;
        assert_eq!(found.status, 200, "{}", found.body);
        assert_eq!(ids(&found.body), [new.as_str()]);

        let gone = call(port, "DELETE", &format!("/v1/memories/{new}"), None).await;
        assert_eq!(gone.status, 200, "{}", gone.body);
        let res = get(port, &format!("/v1/memories/{new}")).await;
        assert_eq!(res.status, 404, "a forgotten memory stays missing");
    });
}

#[test]
fn a_replaced_memory_is_readable_over_mcp_and_stays_out_of_lists_and_search() {
    run(|port| async move {
        let (old, new) = replaced_pair(port).await;
        let one = tool(port, "memory_get", &json!({"id": old}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(one["frontmatter"]["supersededBy"], new.as_str());
        let many = tool(
            port,
            "memory_get",
            &json!({"ids": [old, "mem-00000000deadbeef"]}),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(many["items"][0]["supersededBy"], new.as_str());
        assert_eq!(many["missing"], json!(["mem-00000000deadbeef"]));
        let listed = tool(port, "memory_list", &json!({}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&listed), [new.as_str()]);
        let found = tool(port, "memory_search", &json!({"text": "importer ships"}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&found), [new.as_str()]);
    });
}

#[test]
fn a_contradiction_change_names_both_memories_and_the_edge() {
    run(|port| async move {
        let base = write(port, &fact("The importer ships on Friday.")).await;
        let against = write(
            port,
            &with(
                fact("The importer cannot ship before the audit."),
                json!({"links": [{"kind": "contradicts", "targetId": base, "weight": 0.6}]}),
            ),
        )
        .await;
        let expect = json!({"from": against, "to": base, "kind": "contradicts", "weight": 0.6});
        let pick = |page: &Value| -> Value {
            page["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["kind"] == "contradicted")
                .cloned()
                .unwrap_or_else(|| panic!("no contradicted change in {page}"))
        };
        let mcp = tool(
            port,
            "memory_list",
            &json!({"since": "2020-01-01T00:00:00.000Z"}),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let change = pick(&mcp);
        assert_eq!(change["id"], base.as_str());
        assert_eq!(change["contradictedBy"], json!([against]));
        assert_eq!(change["edge"], expect);
        let graph = get(port, "/v1/graph").await.body;
        assert_eq!(edge(&graph, &against, "contradicts")["weight"], 0.6);
    });
}
