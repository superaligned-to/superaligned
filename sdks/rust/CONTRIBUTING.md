# Contributing

Run `scripts/check` from `sdks/rust` before you commit. It runs formatting, Clippy with warnings denied, the tests, the docs build, a package listing, the contract hash check, `cargo deny` when installed, and a check on the minimum supported Rust version.

## Live tests

The live lane starts a real server on a temporary SQLite store. Build the server binary once from the repository root with `cargo build -p bfm-cli --bin bfm`, then point the lane at it:

```sh
BFM_LIVE_BIN="$PWD/../../target/debug/bfm" cargo test --test live -- --ignored
```

`scripts/check` runs it when `BFM_LIVE_BIN` is set.

## Contract

`contracts/openapi.json` is a copy of the server's `docs/openapi.json`. `contracts/bfm.json` records the server commit and the file hash. Do not edit either by hand: run `node scripts/sync-sdk-contracts.mjs` from the repository root, then run the tests. The contract tests fail until every route in the document has a method or is listed as a gap.

## Commits

One line, `type(scope): description`, one theme per commit.
