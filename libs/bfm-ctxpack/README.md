# bfm-ctxpack

Packs titled sections of text into one string that fits a character budget and
a token budget at the same time. It has no dependencies.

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

## Format

Each non-empty section renders as `## <title>`, a blank line and its body.
Sections are joined by `\n\n---\n\n` in the order given. An empty section costs
nothing, not even a separator. A heading and a separator count against the
budget of the section they belong to.

## Never partial

An `Atomic` item is included whole or not at all. An item that does not fit is
skipped and a later, smaller one may still fit. `Packed::truncated` is set
whenever something was left out. When any item of an `Atomic` section has a
`Group`, the section lists items under a `### <label>` heading per group,
sorted by group key; a heading counts against the budget when its group is
first used. `Packed::included` lists the admitted items in admission order as
`(section key, item index)`.

A `Truncate` section joins its items and cuts the text, ending it with
`…(trimmed)`.

## Limits

A zero character or token budget omits every section. `Section::cap` bounds
the characters of one section. A section with `reserve` set holds back room, in
the sections before it, for its first item that fits the whole budget, so that
one whole item survives however large the earlier sections are.

## Estimator

Tokens are estimated, not counted. `Heuristic` charges one token per four
Latin characters and one per CJK or fullwidth character. Pass any
`Fn(&str) -> usize` to use another estimate.

## Releases

Tags use the prefix `bfm-ctxpack-v`, such as `bfm-ctxpack-v0.1.0`.
