# Contributing to BFM by superaligned

`crates/` is the Rust engine, CLI and HTTP/MCP service. `apps/ui/` is the 3D
graph viewer. `apps/openclaw/` is the OpenClaw agent integration.
`fixtures/` holds recorded contracts.

## Toolchain

| Tool       | Pin                           | Recorded in                                  |
| ---------- | ----------------------------- | -------------------------------------------- |
| Node.js    | `26.11.1`                     | Root and OpenClaw `engines`, CI              |
| pnpm       | `10.30.3`                     | Root `packageManager`, CI                    |
| Rust       | `1.98.0`, `rustfmt`, `clippy` | `rust-toolchain.toml`                        |
| cargo-deny | `0.20.2`                      | CI, `deny.toml`                              |
| Biome      | `2.6.4`                       | Root development dependency and `biome.json` |

```bash
cargo install cargo-deny --version 0.20.2 --locked
pnpm install --frozen-lockfile
```

## Checks

`pnpm check:all` is the one check command, locally and in CI. It needs disposable
services: PostgreSQL 18 with pgvector and PostgreSQL 18 without pgvector. CI
pins both by image digest.

```bash
export BFM_TEST_DATABASE_URL=postgres://postgres:bfm-test-only@127.0.0.1:5432/bfm_test
export BFM_TEST_PORTABLE_DATABASE_URL=postgres://postgres:bfm-test-only@127.0.0.1:5433/bfm_test
pnpm check:all
```

It runs formatting and lint, type checks, builds, Rust docs, structural guards,
advisories, every test lane, and the Rust default, minimal and all-feature
suites against those services and embedded PostgreSQL. Run it as a normal user;
the embedded PostgreSQL tests need outbound HTTPS for the pinned downloads.
`pnpm format` applies the formatters; `pnpm check:format` never writes.

`apps/desktop` is its own Cargo project with its own `Cargo.lock` and is not
part of `check:all`. `pnpm check:desktop` runs its fmt, clippy and tests; CI
should run it as a separate macOS job, not in the Linux checks. The updater
stays behind the `updater` cargo feature until a signing key and endpoint
exist. Never commit the key: pass it through `TAURI_SIGNING_PRIVATE_KEY`.

## SDKs

`sdks/typescript`, `sdks/rust` and `sdks/python` are independent projects, not
part of `check:all` or the root Cargo workspace. Run each check script from its own
directory: `pnpm install --frozen-lockfile && pnpm run check` for TypeScript,
`scripts/check` for Rust and for Python. Add `--live` to the Python checks, or set
`BFM_LIVE_BIN` for the other two, to run the live lane against a server built
with `cargo build -p bfm-cli --bin bfm`. `docs/openapi.json` is the one
contract: after a route change run `bfm openapi --write docs/openapi.json`,
then `node scripts/sync-sdk-contracts.mjs`. `pnpm check:guards` fails when the
SDK copies differ. See `sdks/README.md`.

## Releases

`node scripts/release-prepare.mjs X.Y.Z` bumps the one workspace version in
`Cargo.toml`, refreshes `Cargo.lock` and commits `chore(release): prepare
X.Y.Z`. It does not tag or push. A `vX.Y.Z` tag that equals the workspace
version runs `release.yml` and `image.yml`; both fail on a mismatch. The
publishable packages in `libs/` and the SDKs version on their own with
`<name>-v` tags, such as `sdk-ts-v`. See [RELEASING.md](RELEASING.md).

## Changelog

`git cliff -o CHANGELOG.md` regenerates `CHANGELOG.md` from the commit history
and reads `cliff.toml`. The `type(scope): summary` commit title becomes the
changelog line. git-cliff is a developer tool (`brew install git-cliff` or
`cargo install git-cliff --locked`, tested with 2.14.2). It is not part of the
Cargo workspace or `package.json`.

## Adding a setting

`crates/bfm-service/src/config/schema.rs` owns every key. Add one `Field`
entry there with its default, validator, scope and mutability order, and the
config file, the settings API (stored as TOML in `state/settings.toml`), the secret and read-only registries and the
editable list all follow. A typed key also needs its struct field, its
`from_object` line and its `to_json_value` line in `config/parse.rs`. The
invariant tests in `schema.rs`, `settings/schema.rs` and `parse.rs` catch a
missed registry, a default its own validator refuses, a key listed twice, a key
that is both live and legacy, and a writer that drops a field.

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
per commit. Run the checks before review and report any check you could not run.
Add the test that would fail without the change. Never commit live
configuration, credentials or data directories. Contributions are accepted
under the [MIT License](LICENSE).

Enable the in-repo hooks once per clone:

```bash
git config core.hooksPath .githooks
```

`commit-msg` requires a single conventional title line with no body or
trailers. `pre-push` requires branches named `<type>/<description>` with type
`feature`, `feat`, `bugfix`, `fix`, `hotfix`, `release` or `chore`; `main` is
exempt.
