# Contributing to memory by superaligned

memory by superaligned is pre-1.0. The product tree is the Rust workspace in `crates/`; the
Node server in `apps/server/` is the frozen legacy engine and the oracle the
Rust engine is checked against. Read [ARCHITECTURE.md](ARCHITECTURE.md) before a
change that crosses crate boundaries.

## Toolchain pins

| Tool | Pin | Recorded in |
|---|---|---|
| Node.js | `>=22.12.0` (CI uses 22.12.0) | `package.json` `engines`, `.github/workflows/ci.yml` |
| pnpm | `10.30.3` | `packageManager`, CI's `pnpm/action-setup` |
| Rust | `1.98.0`, profile `minimal`, components `rustfmt` and `clippy` | `rust-toolchain.toml` |
| cargo-deny | installed separately | `.github/workflows/rust.yml`, `deny.toml` |

rustup installs the pinned channel on first use. Install the other two
prerequisites once:

```bash
cargo install cargo-deny --locked
corepack enable
```

Node is needed for the UI, the legacy server and the gate's Node scripts. The
`memory` binary does not need Node to serve; the Claude Code and Codex hook adapters do.

## The gate

```bash
pnpm install --frozen-lockfile
pnpm check:all
```

`check:all` runs three suites in order. CI splits them across two workflows so
the Rust gate is not paid for twice per pull request: `ci.yml` runs suites 1 and
2, `rust.yml` runs suite 3 and nothing else.

1. `apps/server`: types, build, dependency, status-literal and config ceilings,
   then the unit, golden, contract, acceptance and parity suites. This is the
   frozen legacy engine, exercised as the oracle until END-1137 deletes it.
2. `apps/ui`: types, dependency check, tests, build, bundle-size budgets.
3. `crates/`: `cargo fmt --all --check`, clippy with `-D warnings`, the crate
   ceiling, the 1500-line module ceiling over `apps/`, `crates/` and `scripts/`,
   `cargo test --workspace --locked`, then `cargo deny check`. This half is also
   `pnpm check:rust`.

A fresh worktree needs `pnpm install --frozen-lockfile` before the gate: without
it `tsc` is missing from `apps/server`'s links and the two Node round-trip lanes
fail on an unresolved `zod`.

A run without database services still exits 0 because the PostgreSQL and Redis
lanes print what they skipped and return. A **zero-skip run** needs PostgreSQL
18 and Redis 8 and these variables:

```bash
export MEMORY_TEST_DATABASE_URL=postgres://user:pass@127.0.0.1:5432/memory_test
export MEMORY_TEST_REDIS_URL=redis://127.0.0.1:6379
export MEMORY_TEST_PG_VECTOR_MODE=native   # when the database has pgvector
pnpm check:all
```

The database must be disposable: the lanes create and drop their own objects.
`MEMORY_TEST_PG_VECTOR_MODE=portable` asserts the non-pgvector path instead.
The embedded PostgreSQL lane is nightly-only in CI: `MEMORY_TEST_EMBEDDED_PG=1`
makes it download PostgreSQL into a temporary home, and it is not part of the
per-PR gate.

Some Rust contract lanes still spawn `node`, so `cargo test --workspace` needs
it on `PATH`; `NODE=` points them at a different binary. Those lanes are the
cross-engine oracle checks END-1137 removes with the legacy tree, not a design
property of the Rust crate.

## Which tree is authoritative

| Path | Status | What belongs there |
|---|---|---|
| `crates/*` | The product | `memory-core` (pure domain), `memory-store` (ports and drivers), `memory-service` (config, auth, pipelines), `memory-server` (HTTP, MCP, static UI), `memory-cli` (the `memory` binary). `memory-bench` and `memory-tests` are unpublished tool crates. |
| `apps/ui` | The graph viewer | The React/Vite browser app. It talks HTTP only and imports no server code. Active Node code. |
| `apps/server` | Frozen legacy engine | The Node implementation kept bootable as the fixture oracle. Do not add features here; changes are limited to keeping the oracle and its recorded fixtures honest. |
| `fixtures/` | Recorded contracts | Wire, config, store and CLI fixtures generated from the legacy engine. Do not hand-edit them; regenerate with the scripts named in their README or lane. |
| `scripts/`, `apps/*/scripts/` | Gate helpers | Ceilings and guards. A count that moves needs its guard and its written rule moved together. |
| `docs/` | Current docs and internal records | Start at [docs/README.md](docs/README.md). `docs/internal/` is history, not current documentation. `docs/marketing.md` is internal strategy. |
| `design/` | Brand source | Logos, banners and design tokens used by the UI and README. |

`crates/README.md` has the crate-by-crate detail. The short rule is: new
behaviour lands in `crates/`; the UI consumes it over HTTP; the legacy server
does not grow.

## Commit conventions

- Subject: `type(scope): imperative summary`, for example
  `fix(janitor): keep one-letter tokens apart in entity name matching`.
- Types in use: `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `build`,
  `ci`, `chore`.
- Scope names the crate, app or area: `core`, `store`, `service`, `server`,
  `cli`, `ui`, `harness`, `docs`, `config`.
- Append `!` after the scope for a breaking change:
  `refactor(server)!: drop the legacy name`.
- The body carries the why, the measured before and after for a performance
  claim, and the migration path for a stored-format or wire change. A ticket id
  goes at the end of the body, not in the subject.
- One logical change per commit. Do not commit `Cargo.lock` drift on one side of
  a dependency change; every build and test uses `--locked`.

## Pull requests

- Title in the same form as the commit subject. Fill in
  `.github/pull_request_template.md`: what changed, why, how it was verified,
  and what could break.
- Run `pnpm check:all`. If a lane skipped, say which service was missing; a
  green run with skipped database lanes is not a zero-skip run.
- Add or update the test that would fail without the change. Regenerate recorded
  fixtures rather than editing them.
- Visible UI changes need screenshots at desktop and mobile widths.
- A new dependency changes the crate ceilings in `scripts/check-crates.mjs`;
  state the reason and the replacement or removal in the PR.
- A breaking wire, config or stored-format change needs the migration path in
  the PR and a `CHANGELOG.md` line.
- Do not include secrets, config files, token stores or data directories in a
  commit. Do not report a vulnerability in an issue; use
  [SECURITY.md](SECURITY.md).

## Published budgets

These counts are fixed. They are ceilings, and the swap rules below are how a
change stays inside them.

| Kind | Today | Guarded or recorded in |
|---|---:|---|
| Storage drivers (`storageDriver` values) | 4 | `crates/memory-service/src/config/schema.rs` (`STORAGE_DRIVERS`) |
| Config keys | 69 | `apps/server/scripts/check-config-ceiling.mjs` |
| `MEMORY_*` names in `crates/` | 47 | counted with `grep -rhoE 'MEMORY_[A-Z0-9_]+' crates \| sort -u \| wc -l` |
| MCP tools | 21 | `crates/memory-server/src/mcp/tools.json`, `apps/server/src/mcp.ts` |
| GitHub workflows | 7 | `.github/workflows/` |

The rules:

- No new storage driver without deleting one.
- No new config key without removing one.
- No new GitHub workflow without folding one.
- No new MCP tool without removing one.

The 18 legacy MCP aliases do not count; `tools/list` advertises the 21
canonical tools. Four `storageDriver` values cover three store implementations:
PostgreSQL (external or CLI-managed embedded), SQLite and filesystem. The
config guard prints the count it measured: 68 of the 69 keys are in use today
(66 fields, with `namespaces` counting its three properties).

A raise is a written change, not a silent constant edit: edit the rule and the
count in this section, change the guard where one exists
(`check-config-ceiling.mjs`, or the enum and its tests), and add a
`CHANGELOG.md` line in the same PR. A count that moves without those three is a
review blocker.

## Documentation

- [README.md](README.md): what memory does, install, harnesses, storage.
- [ARCHITECTURE.md](ARCHITECTURE.md): crate boundaries, storage port, read path.
- [docs/README.md](docs/README.md): the documentation index.
- [CHANGELOG.md](CHANGELOG.md): unreleased changes and current state.
- `docs/internal/`: historical plans, reviews and raw measurements. Not current
  documentation and not supported.

Update the docs in the same change as the behaviour. A doc that describes a
surface which no longer exists is a bug.

## Licence

Contributions are accepted under the [MIT License](LICENSE).
