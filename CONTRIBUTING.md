# Contributing to Superaligned

Thank you for your interest in contributing to Superaligned. Superaligned is built in the open by [Superaligned Srl](https://superaligned.to) under the [MIT License](LICENSE). All contributors are expected to follow our [Code of Conduct](CODE_OF_CONDUCT.md). For security issues, never open a public issue; report privately following [SECURITY.md](SECURITY.md).

## Repository Layout

- `crates/`: Rust memory graph engine (`superaligned-engine`), CLI (`superaligned`), ACLP hooks (`aclp-hooks`), and integration tests.
- `workers/default/`: Local BYOK extraction and context-injection worker (`superaligned-worker`).
- `sdks/`: Independent TypeScript (`@superaligned/sdk`) and Rust (`superaligned`) graph SDKs synced to `docs/openapi.json`.
- `plugins/`: Native memory plugin (`@superaligned/openclaw`).
- `fixtures/`: Recorded wire and contract fixtures.

## Toolchain

| Tool       | Pin                           | Recorded in                                  |
| ---------- | ----------------------------- | -------------------------------------------- |
| Node.js    | `26.11.1`                     | Root `engines`, CI                           |
| pnpm       | `10.30.3`                     | Root `packageManager`, CI                    |
| Rust       | `1.98.0`, `rustfmt`, `clippy` | `rust-toolchain.toml`                        |
| cargo-deny | `0.20.2`                      | CI, `deny.toml`                              |
| Biome      | `2.6.4`                       | Root development dependency and `biome.json` |

```bash
cargo install cargo-deny --version 0.20.2 --locked
pnpm install --frozen-lockfile
```

## Checks

`pnpm check:all` is the one check command, locally and in CI. It needs one
disposable PostgreSQL 18; CI pins the image by digest.

```bash
docker run -d --name superaligned-test -e POSTGRES_DB=superaligned_test -e POSTGRES_PASSWORD=superaligned-test-only \
  -p 127.0.0.1:5432:5432 postgres:18-alpine
export SUPERALIGNED_TEST_DATABASE_URL=postgres://postgres:superaligned-test-only@127.0.0.1:5432/superaligned_test
pnpm check:all
```

It runs formatting and lint, builds, Rust docs, structural guards, advisories
for the workspace and the worker, and the Rust tests against that database. Run
it as a normal user.
`pnpm format` applies the formatters; `pnpm check:format` never writes.

Three tests start the built-in local database and rename an old one. They need
the PostgreSQL 18 programs in a folder on your machine and are skipped without
it. Set `SUPERALIGNED_TEST_PG_PREFIX` to the folder that holds `bin/`. CI uses
the build pinned in `crates/superaligned-cli/src/pg/pins.rs`, and
`superaligned init` puts the same one in `~/.superaligned/postgres/dist/`. On a
Mac, Homebrew's `postgresql@18` is found without the variable.

The Hermes plugin has its own tests, which need only Python:
`python3 -m unittest discover plugins/hermes/tests`.

## SDKs

`sdks/typescript` and `sdks/rust` are independent projects, not
part of `check:all` or the root Cargo workspace. Run each check script from its own
directory: `pnpm install --frozen-lockfile && pnpm run check` for TypeScript,
`scripts/check` for Rust. Set `SUPERALIGNED_LIVE_BIN` to run the live lane against a server built
with `cargo build -p superaligned-cli --bin superaligned`. `docs/openapi.json` is the one contract: after a route change regenerate it from
`superaligned_engine::server::openapi::render()`, then run `node scripts/sync-sdk-contracts.mjs`.
`pnpm check:guards` fails when the SDK copies differ. See `sdks/README.md`.

## Releases

`node scripts/release-prepare.mjs X.Y.Z` bumps the workspace version in
`Cargo.toml` and `workers/default/Cargo.toml`, refreshes both `Cargo.lock`
files, regenerates `docs/openapi.json` and the SDK contract copies, and commits
`chore(release): prepare X.Y.Z`. It does not tag or push. A `vX.Y.Z` tag that
equals the workspace version runs `release.yml` and `image.yml`; both fail on a
mismatch. The SDKs version on their own with `sdk-<lang>-v` tags, such as
`sdk-ts-v`. See [RELEASING.md](RELEASING.md).

## Changelog

`git-cliff -o CHANGELOG.md` regenerates `CHANGELOG.md` from the commit history
and reads `cliff.toml`. The `type(scope): summary` commit title becomes the
changelog line. git-cliff is a developer tool (`brew install git-cliff` or
`cargo install git-cliff --locked`, tested with 2.14.2). It is not part of the
Cargo workspace or `package.json`.

## Adding a setting

`crates/superaligned-engine/src/service/config/schema.rs` owns every key. Add one `Field`
entry there with its default and validator. A typed key also needs its struct
field, its `from_object` line and its `to_json_value` line in
`config/parse.rs`. The invariant tests in `schema.rs` and `parse.rs` catch a
default its own validator refuses, a key listed twice, and a writer that drops
a field.

## Commits

Use `type(scope): summary`, with `!` for a breaking change, and keep one theme
per commit. Run the checks before review and report any check you could not run.
Add the test that would fail without the change. Never commit live
configuration, credentials or data directories. Contributions are accepted
under the [MIT License](LICENSE).

Enable the in-repo hooks once per clone:

```bash
git config core.hooksPath .githooks
```

Setting a repo-local `core.hooksPath` overrides any global `core.hooksPath`. Teams using shared global hooks can chain `.githooks` via `hooks.originalHooksPath` instead.

`commit-msg` requires a single conventional title line with no body or
trailers. `pre-push` requires branches named `<type>/<description>` with type
`feature`, `feat`, `bugfix`, `fix`, `hotfix`, `release` or `chore`; `main` is
exempt.
