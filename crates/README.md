# The Memory Rust workspace

Five shipped crates plus two unpublished tool crates, one lockfile, one
toolchain pin (KTD-2, KTD-3):

```
crates/memory-core/    pure domain: types, formats, recall/search/graph math
crates/memory-store/   StorageLike/StateStore/Cache ports; filesystem, postgres, redis
crates/memory-service/ config, settings, auth, pipelines, LLM clients, background work
crates/memory-server/  HTTP + MCP surfaces, static UI handler, boot
crates/memory-cli/     bin `memory`: commands, serve/container/daemon, hook, mcp-bridge, install
crates/memory-bench/   publish = false; workload generator and measurement driver
crates/memory-tests/   publish = false; cross-crate lanes under tests/<lane>/
```

Boundaries: `core` <- `store` <- `service` <- `server` <- `cli`; `core` never
imports `tokio`. The full design is in
`docs/research/`.

## Running the gate

```sh
pnpm check:rust    # or: node scripts/check-rust.mjs
```

One command, fixed order, first failure stops it:

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets --locked -- -D warnings`
3. `node scripts/check-crates.mjs` — the supply-chain ceiling (runtime crates,
   locked crates, `build.rs`/proc-macro allowlists); the counting rule and the
   reasons live in that file
4. `node scripts/check-module-size.mjs` — the 1500-line ceiling across
   `apps/`, `crates/` and `scripts/` (blank and comment lines do not count)
5. `cargo test --workspace --locked` — one compile: the test profile builds
   every target, so no separate `cargo build`
6. `cargo deny check` — advisories, licences, duplicate bans, source pinning
   (`deny.toml`)

Local prerequisites: `rustup` (the channel is pinned in `rust-toolchain.toml`
and rustup installs it on first use) and `cargo-deny`
(`cargo install cargo-deny --locked`). CI installs both in
`.github/workflows/rust.yml`.

## Discipline

- `Cargo.lock` is committed; every build and CI run uses `--locked`. The gate's
  `cargo metadata --locked` fails when the lockfile is stale (KTD-3).
- The toolchain pin in `rust-toolchain.toml` is the MSRV; `[workspace.lints]`
  forbids `unsafe_code`, denies `clippy::all` and warns on `unwrap`/`expect`
  (the written debt list lives in the root `Cargo.toml`).
- Versions live in `[workspace.dependencies]`; the ceilings that bound them
  live in `scripts/check-crates.mjs`, and a raise is made there, in writing.
- The contract lanes spawn `node` (the U4 bidirectional contract drives the
  real Node implementation through `apps/server/scripts/generate-store-fixture.mjs`
  and `check-store-fixture.mjs`, and the wire lanes boot the Node fixture
  servers); `cargo test --workspace` therefore needs a `node` on PATH, which
  the gate already requires. `NODE=` overrides the binary. The config, settings,
  journal and costs lanes read their own writes back with the Rust readers.
- The U5 PostgreSQL/Redis lanes talk to real services and are env-gated exactly
  as the Node suites are: `MEMORY_TEST_DATABASE_URL` and
  `MEMORY_TEST_REDIS_URL`. `ci.yml`'s validation job sets both against PostgreSQL 18 and
  Redis 8, where the bidirectional and schema-drift checks run for real;
  without them each test prints what did not run and returns. The PostgreSQL
  bidirectional lane drives the same Node scripts named above
  (`generate-store-pg-fixture.mjs`, `check-store-pg-fixture.mjs`). The same
  URL gates the PostgreSQL legs of `contract_pg_vectors`,
  `service_vectors_by_driver` and `contract_migrate_store`;
  `MEMORY_TEST_PG_VECTOR_MODE=native|portable` makes `contract_pg_vectors`
  assert which mode the database gives (pgvector image or plain PostgreSQL).
- `MEMORY_TEST_EMBEDDED_PG=1` runs the embedded PostgreSQL lane, which
  downloads PostgreSQL into a temporary home; CI runs it nightly, not per PR.
- Lanes whose Node script imports a module that pulls a workspace dependency
  (the config lane needs `zod`) also need `pnpm install` to have run; the Rust
  gate in CI installs dependencies for exactly that reason.
