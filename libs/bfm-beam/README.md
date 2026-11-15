# bfm-beam

Best-first graph traversal with a bounded frontier. You implement `Graph` for
your own node ids and edge labels; `search` walks it from a set of scored seeds
and returns the nodes it reached, best first.

Selection is the beam (`beam_width`) and the score floor (`min_score`), not
depth. `max_hops` and `max_nodes` only bound worst-case work. A path scores
`seed score * edge weight * hop_decay` per hop, and a `Telemetry` sink records
whether the floor, the beam, the node budget or the graph itself ended the
walk.

The crate has no dependencies.

## Guarantees

- Deterministic: the same graph and seeds give the same result, whatever order
  `Graph::edges` yields edges in. Ties break on id.
- Bounded: at most `max_nodes` nodes are expanded and at most `max_nodes`
  non-seed nodes are returned. Seeds are never dropped.
- Terminating on cycles and self-loops.

## Example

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

## Releases

Versioned on its own, currently 0.1.0. Tags use the prefix `bfm-beam-v`.
