# bfm-beam

Best-first graph walk with a bounded frontier. Implement `Graph` for your own
ids and edge labels; `search` expands from scored seeds and returns what it
reached, best first.

Deterministic (ties break on id, whatever order you yield edges in), bounded by
`max_nodes`, safe on cycles. A hop scores `parent * weight * hop_decay`. The beam
width and the score floor decide what you get, while `max_hops` and `max_nodes`
only cap the work. No dependencies. It is not a shortest-path library.

```rust
use bfm_beam::{Edge, Graph, Options, Seed, search};

struct Chain;

impl Graph for Chain {
    type Id = u32;
    type Label = ();

    fn edges(&self, from: &u32, out: &mut Vec<Edge<u32, ()>>) {
        if *from < 3 {
            out.push(Edge { to: from + 1, weight: 0.9, label: () });
        }
    }
}

let opts = Options { max_hops: 4, beam_width: 8, min_score: 0.01, max_nodes: 100, hop_decay: 1.0 };
let hits = search(&Chain, &[Seed { id: 0, score: 1.0 }], &opts, None);
assert_eq!(hits.iter().map(|h| h.id).collect::<Vec<_>>(), [0, 1, 2, 3]);
```

BFM uses it to walk from recalled memories to the entities and memories linked
to them.

Tags: `bfm-beam-vX.Y.Z`.
