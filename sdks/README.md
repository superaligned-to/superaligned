# SDKs

Clients for the Superaligned HTTP API. Each one is an independent project with its own toolchain, lockfile, checks and version.

| SDK        | Directory         | Package              | Checks                              |
| ---------- | ----------------- | -------------------- | ----------------------------------- |
| TypeScript | `sdks/typescript` | `@superaligned/sdk`  | `pnpm run check`                    |
| Rust       | `sdks/rust`       | crate `superaligned` | `scripts/check`                     |
| Python     | `sdks/python`     | `superaligned`       | `scripts/check` (`--live` for live) |

Run the checks from the SDK's own directory. Side-by-side examples are in [docs/sdks.md](../docs/sdks.md); each SDK's README has the full guide.

## Layout and why

- **Independent projects.** The Rust SDK is not a member of the root Cargo workspace (its manifest has an empty `[workspace]`), so the crate and dependency ceilings and the server build are untouched. The TypeScript SDK has its own `pnpm-workspace.yaml`, so `pnpm install` at the root never sees it and its lockfile stays separate. The Python SDK is a `uv` project. Each toolchain moves on its own schedule.
- **Independent versions.** Each SDK uses semver and its own release tag: `sdk-ts-vX.Y.Z`, `sdk-rs-vX.Y.Z`, `sdk-py-vX.Y.Z`. Every release names the server versions it supports in its README. All three are `0.x` while the API is young, so a minor release may change them.
- **One contract.** `docs/openapi.json` is the single source of truth. It is generated from the server's route table (`superaligned_engine::server::openapi::render()`). `scripts/sync-sdk-contracts.mjs` copies it into `sdks/*/contracts/openapi.json` and writes `sdks/*/contracts/superaligned.json` (source, file, commit, hash). The repository checks run `node scripts/sync-sdk-contracts.mjs --check` and fails when a copy differs, so a spec change cannot land without the SDKs being re-synced. Each SDK's contract tests then fail until every changed route has a method.
- **Live tests use this tree's server.** Build the binary once with `cargo build -p superaligned-cli --bin superaligned` and point `SUPERALIGNED_LIVE_BIN` at it, and `SUPERALIGNED_LIVE_DATABASE_URL` at a PostgreSQL database. The live lane starts the server on a schema of its own in that database and a random port, and is skipped when either variable is unset.

## CI

Each SDK has a path-filtered workflow (`sdk-typescript.yml`, `sdk-rust.yml`, `sdk-python.yml`) with a `check` job that runs the SDK checks and a `live` job that builds the server once and runs the live lane. Python runs on 3.11, 3.13 and 3.14.

## Releases

The release workflows (`sdk-release-*.yml`) run on a tag, verify the tag matches the manifest version, run the checks, and build the package. `sdk-release-rust.yml` publishes `superaligned` to crates.io, `sdk-release-typescript.yml` publishes `@superaligned/sdk` to npm, and `sdk-release-python.yml` uploads the wheel and sdist as a workflow artifact.

## Compatibility

| SDK release | Server     |
| ----------- | ---------- |
| 0.4.x       | 0.5 and up |
| 0.2.x to 0.3.x | 0.2 and up |
