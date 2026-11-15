# bfm-ctxpack

Packs titled sections of text into one Markdown string under a character budget
and a token budget at once. No dependencies.

Items are whole or absent, never cut mid-sentence: an item that doesn't fit is
skipped, and a later, smaller one may still get in. Tokens are estimated (one
per four Latin characters, one per CJK character) unless you pass your own
`Fn(&str) -> usize`. It is not a tokenizer.

```rust
use bfm_ctxpack::{Budget, Fill, Heuristic, Item, Section, pack};

let sections = [Section {
    key: "facts",
    title: "Facts".to_owned(),
    fill: Fill::Atomic,
    cap: None,
    reserve: false,
    items: vec![Item::new("- the port is 3000"), Item::new("- x".repeat(500))],
}];
let out = pack(&sections, Budget { chars: 200, tokens: 100 }, &Heuristic);

assert_eq!(out.text, "## Facts\n\n- the port is 3000");
assert!(out.truncated);
assert_eq!(out.included, [("facts", 0)]);
```

`Fill::Truncate` cuts a section's text instead. `cap` bounds one section, and
`reserve` keeps room for at least one item of a later section. BFM uses this to
build the context a recall returns.

Tags: `bfm-ctxpack-vX.Y.Z`.
