# Contributing

Run `scripts/check` before you commit. It runs formatting, Clippy with warnings denied, the tests, the docs build, a package listing, the contract hash check, `cargo deny` when installed, and a check on the minimum supported Rust version.

## Live tests

The live lane starts a real server on a temporary SQLite store. Point it at a `bfm` binary:

```sh
BFM_LIVE_BIN=/path/to/bfm cargo test --test live -- --ignored
```

`scripts/check` runs it when `BFM_LIVE_BIN` is set.

## Contract

`contracts/openapi.json` is the server's generated OpenAPI document. `contracts/bfm.json` records the server commit and the file hash. To update it, copy the new file, update both fields and run the tests: the contract tests fail until every route in the document has a method or is listed as a gap.

## Commits

One line, `type(scope): description`, one theme per commit.
