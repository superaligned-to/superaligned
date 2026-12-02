# SDKs

Clients for the Superaligned HTTP API. Each one is an independent project with its own toolchain, lockfile, checks and version.

| SDK        | Directory         | Package            | Checks                                |
| ---------- | ----------------- | ------------------ | ------------------------------------- |
| TypeScript | `sdks/typescript` | `@superaligned/sdk` | `pnpm run check`                      |
| Rust       | `sdks/rust`       | crate `superaligned` | `scripts/check`                      |
| Python     | `sdks/python`     | `superaligned`     | `scripts/check` (`--live` for live)   |

Registry availability (verified read-only; no `END-3871` registry publishing performed):

- **crates.io**: `superaligned` and `superaligned-sdk` are available (`404`); `bfm@0.2.0` remains published as the legacy crate.
- **npm**: `@superaligned/sdk` is available (`404`) under the `@superaligned` organization (alongside `@superaligned/baton` and `@superaligned/aclp`).
- **PyPI**: `superaligned` and `superaligned-sdk` are available (`404`).

Run the checks from the SDK's own directory. Side-by-side examples are in [docs/sdks.md](../docs/sdks.md); each SDK's README has the full guide.

## Layout and why

- **Independent projects.** The Rust SDK is not a member of the root Cargo workspace (its manifest has an empty `[workspace]`), so the crate and dependency ceilings and the server build are untouched. The TypeScript SDK has its own `pnpm-workspace.yaml`, so `pnpm install` at the root never sees it and its lockfile stays separate. The Python SDK is a `uv` project. Each toolchain moves on its own schedule.
- **Independent versions.** Each SDK uses semver and its own release tag: `sdk-ts-vX.Y.Z`, `sdk-rs-vX.Y.Z`, `sdk-py-vX.Y.Z`. Every release names the server versions it supports in its README. All three are `0.x` while the API is young, so a minor release may change them.
- **One contract.** `docs/openapi.json` is the single source of truth. It is generated from the server's route table (`bfm_engine::server::openapi::render()`). `scripts/sync-sdk-contracts.mjs` copies it into `sdks/*/contracts/openapi.json` and writes `sdks/*/contracts/bfm.json` (source, file, commit, hash). The repository checks run `node scripts/sync-sdk-contracts.mjs --check` and fails when a copy differs, so a spec change cannot land without the SDKs being re-synced. Each SDK's contract tests then fail until every changed route has a method.
- **Live tests use this tree's server.** Build the binary once with `cargo build -p superaligned-cli --bin superaligned` and point `BFM_LIVE_BIN` at it, and `BFM_LIVE_DATABASE_URL` at a PostgreSQL database. The live lane starts the server on a schema of its own in that database and a random port, and is skipped when either variable is unset.

## CI

Each SDK has a path-filtered workflow (`sdk-typescript.yml`, `sdk-rust.yml`, `sdk-python.yml`) with a `check` job that runs the SDK checks and a `live` job that builds the server once and runs the live lane. Python runs on 3.11, 3.13 and 3.14.

## Releases

The release workflows (`sdk-release-*.yml`) run on a tag, check that the tag matches the version, run the checks, build the package and upload it as a workflow artifact. They publish nothing. Publishing to npm, crates.io or PyPI is a separate step that needs an explicit approval, name validation and trusted publishing configured for the registry. Do not add a publish token to the repository.

## Compatibility

| SDK release | Server     |
| ----------- | ---------- |
| 0.1.x       | 0.1 and up |
