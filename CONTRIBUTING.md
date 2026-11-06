# Contributing to memory by superaligned

`crates/` is the Rust engine, CLI and HTTP/MCP service. `apps/ui/` is the 3D
graph viewer. `apps/openclaw/` and `apps/hermes/` are agent integrations.
`fixtures/` holds recorded contracts; `vendor/` holds pinned upstream source.

## Toolchain

| Tool       | Pin                           | Recorded in                                  |
| ---------- | ----------------------------- | -------------------------------------------- |
| Node.js    | `26.11.1`                     | Root and OpenClaw `engines`, CI              |
| pnpm       | `10.30.3`                     | Root `packageManager`, CI                    |
| Rust       | `1.98.0`, `rustfmt`, `clippy` | `rust-toolchain.toml`                        |
| cargo-deny | `0.20.2`                      | CI, `deny.toml`                              |
| Python     | `3.11.15`                     | CI; Hermes uses the standard library         |
| Biome      | `2.6.4`                       | Root development dependency and `biome.json` |

```bash
cargo install cargo-deny --version 0.20.2 --locked
pnpm install --frozen-lockfile
```

## The gate

`pnpm check:all` is the one gate, locally and in CI. It needs disposable
services: PostgreSQL 18 with pgvector, PostgreSQL 18 without pgvector, and
Redis 8. CI pins all three by image digest.

```bash
export MEMORY_TEST_DATABASE_URL=postgres://postgres:test-only@127.0.0.1:5432/memory_test
export MEMORY_TEST_PORTABLE_DATABASE_URL=postgres://postgres:test-only@127.0.0.1:5433/memory_test
export MEMORY_TEST_REDIS_URL=redis://127.0.0.1:6379
pnpm check:all
```

It runs formatting and lint, type checks, builds, Rust docs, structural guards,
advisories, every test lane, and the Rust default, minimal and all-feature
suites against those services and embedded PostgreSQL. Run it as a normal user;
the embedded PostgreSQL tests need outbound HTTPS for the pinned downloads.
`pnpm format` applies the formatters; `pnpm check:format` never writes.

## Ceilings

| Ceiling                                  | Guard                            |
| ---------------------------------------- | -------------------------------- |
| 1,500 nonblank module lines              | `scripts/check-module-size.mjs`  |
| 25 direct and 270 locked runtime crates  | `scripts/check-crates.mjs`       |
| 9 UI and 0 OpenClaw runtime dependencies | `scripts/check-dependencies.mjs` |

A ceiling raise needs its reason and the rejected alternative beside the
constant. Ratchet baselines only shrink. Split a module at a meaningful
boundary rather than compressing it.

## Commits

Use `type(scope): summary`, with `!` for a breaking change, and keep one theme
per commit. Run the gate before review and report any check you could not run.
Add the test that would fail without the change. Never commit live
configuration, credentials or data directories. Contributions are accepted
under the [MIT License](LICENSE).
