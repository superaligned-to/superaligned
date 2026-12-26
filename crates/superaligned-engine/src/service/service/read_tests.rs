use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::MemoryService;
use super::read::{NodeQuery, NodeView};
use crate::core::access::{Access, GraphName, Permit, Read};
use crate::core::compat::Env;
use crate::core::graph::types::Node;
use crate::core::search::nodes::{is_replaced, is_visible, matches, order, parse_where};
use crate::service::config::parse_config;
use crate::service::service::{Clock, ServiceDeps};
use crate::store::port::{Candidates, StorageLike};
use crate::store::postgres::PostgresStorage;
use crate::store::testing::{TempDir, temp_dir};

const NODES: u64 = 700;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick(&mut self, xs: &[Value]) -> Value {
        xs[self.below(xs.len() as u64) as usize].clone()
    }
}

fn open_service(dir: &TempDir) -> MemoryService<PostgresStorage> {
    let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
    MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
}

fn values() -> Vec<Value> {
    vec![
        json!("alpha"),
        json!("Alpha"),
        json!("alpha beta"),
        json!("älpha"),
        json!("zeta"),
        json!(""),
        json!("10"),
        json!(9),
        json!(10),
        json!(-3),
        json!(2.5),
        json!(1e21),
        json!(true),
        json!(false),
        json!(null),
        json!(["alpha"]),
        json!({ "b": "alpha" }),
    ]
}

fn random_node(rng: &mut Rng) -> Node {
    let mut properties = Map::new();
    for key in ["a", "b", "a.b", "x\"y"] {
        if rng.below(100) < 70 {
            properties.insert(key.to_owned(), rng.pick(&values()));
        }
    }
    if rng.below(100) < 40 {
        properties.insert("status".to_owned(), json!("superseded"));
        properties.insert("supersededBy".to_owned(), json!("mem-next"));
    }
    Node {
        kind: ["person", "project"][rng.below(2) as usize].to_owned(),
        properties,
        invalid_at: (rng.below(100) < 10).then(|| "2026-05-01T00:00:00.000Z".to_owned()),
        ..Node::default()
    }
}

fn random_where(rng: &mut Rng) -> Value {
    let mut filter = Map::new();
    for path in ["a", "b", "a.b", "x\"y", "no\0such"] {
        if rng.below(100) < 25 {
            let op = ["$eq", "$ne", "$gt", "$gte", "$lt", "$lte"][rng.below(6) as usize];
            let want = if rng.below(20) == 0 {
                json!("a\0b")
            } else {
                rng.pick(&values())
            };
            filter.insert(path.to_owned(), json!({ op: want }));
        }
    }
    Value::Object(filter)
}

fn read_permit<'a>(access: &'a Access, graph: &'a GraphName) -> Permit<'a, Read> {
    access.permit(graph).unwrap_or_else(|e| panic!("{e}"))
}

async fn seeded(dir: &TempDir, rng: &mut Rng) -> (MemoryService<PostgresStorage>, i64) {
    let svc = open_service(dir);
    let mut ids = Vec::new();
    for _ in 0..NODES {
        let node = svc.storage.add_node(random_node(rng)).await;
        ids.push(node.unwrap_or_else(|e| panic!("{e}")).id);
    }
    let rev = svc.storage.graph_revision().await;
    let rev = rev.unwrap_or_else(|e| panic!("{e}")).unwrap_or_default();
    for id in ids.iter().step_by(3) {
        svc.storage
            .close_node(id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    (svc, rev)
}

#[tokio::test]
async fn a_query_returns_what_a_full_read_returns() {
    let dir = temp_dir("superaligned-query-same-");
    let mut rng = Rng(0x5eed_1234_9abc);
    let (svc, rev) = seeded(&dir, &mut rng).await;
    let (access, graph) = (Access::full("tester"), GraphName::default());
    for _ in 0..200 {
        let filter = random_where(&mut rng);
        let conditions = parse_where(filter.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_or_else(|e| panic!("{e}"));
        let order_by = (rng.below(3) > 0).then(|| {
            let by = ["a", "b", "a.b", "x\"y", "none"][rng.below(5) as usize];
            (by.to_owned(), rng.below(2) == 0)
        });
        let view = NodeView {
            revision: (rng.below(2) == 0).then_some(rev),
            as_of_ms: (rng.below(4) == 0).then_some(1_770_000_000_000.0),
        };
        let query = NodeQuery {
            kind: (rng.below(2) == 0).then(|| "person".to_owned()),
            conditions,
            order_by,
            replaced: rng.below(3) == 0,
            limit: [1, 7, 150, 5_000][rng.below(4) as usize],
        };
        let at = view.as_of_ms.unwrap_or(1_780_272_000_000.0);
        let nodes = svc.storage.nodes_at(view.revision).await;
        let mut want: Vec<Node> = nodes
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .filter(|n| {
                if query.replaced {
                    is_replaced(n, at)
                } else {
                    is_visible(n, at)
                }
            })
            .filter(|n| query.kind.as_ref().is_none_or(|k| n.kind == *k))
            .filter(|n| matches(&n.properties, &query.conditions))
            .collect();
        if let Some((by, descending)) = &query.order_by {
            want.sort_by(|a, b| order(a, b, by, *descending));
        }
        want.truncate(query.limit);
        let got = svc
            .query_nodes(read_permit(&access, &graph), view, &query, None)
            .await
            .unwrap_or_else(|e| panic!("{filter} {query:?}: {e}"));
        assert_eq!(got, want, "{filter} {query:?}");
    }
}

#[tokio::test]
async fn a_short_page_reads_few_nodes() {
    let dir = temp_dir("superaligned-query-few-");
    let mut rng = Rng(0x0dd_ba11);
    let (svc, _) = seeded(&dir, &mut rng).await;
    let ask = Candidates {
        order_by: Some(("a", true)),
        ..Candidates::default()
    };
    let (nodes, all) = svc
        .storage
        .candidate_nodes(ask, 20)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((nodes.len(), all), (20, false));
}
