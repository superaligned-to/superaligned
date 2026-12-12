# Contributing

Run `scripts/check` from `sdks/rust` before you commit. It runs formatting, Clippy with warnings denied, the tests, the docs build, a package listing, the contract hash check, `cargo deny` when installed, and a check on the minimum supported Rust version.

## Live tests

The live lane starts a real server on a schema of its own in a PostgreSQL database. Build the server binary once from the repository root with `cargo build -p superaligned-cli --bin superaligned`, then point the lane at it and at a database:

```sh
SUPERALIGNED_LIVE_BIN="$PWD/../../target/debug/superaligned" SUPERALIGNED_LIVE_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/superaligned_test cargo test --test live -- --ignored
```

`scripts/check` runs it when both variables are set, and says so when the database is missing.

## Contract

`contracts/openapi.json` is a copy of the server's `docs/openapi.json`. `contracts/superaligned.json` records the server commit and the file hash. Do not edit either by hand: run `node scripts/sync-sdk-contracts.mjs` from the repository root, then run the tests. The contract tests fail until every route in the document has a method or is listed as a gap.

## Commits

One line, `type(scope): description`, one theme per commit.
