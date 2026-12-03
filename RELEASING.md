# Releasing

Only a maintainer cuts a tag.

## Product

One SemVer product version lives in `[workspace.package]` in `Cargo.toml`.

1. Run `node scripts/release-prepare.mjs X.Y.Z`. It bumps `[workspace.package]` in
   `Cargo.toml` and `workers/bfm-worker/Cargo.toml`, refreshes both `Cargo.lock`
   files, and commits `chore(release): prepare X.Y.Z`.
2. Regenerate the OpenAPI contract and SDK copies so `info.version` matches
   `X.Y.Z`:
   `cargo run -p bfm-engine --example openapi > docs/openapi.json && node scripts/sync-sdk-contracts.mjs`
3. Generate the changelog with `git-cliff -o CHANGELOG.md`.
4. Tag `vX.Y.Z`. `.github/workflows/release.yml` builds and smokes `superaligned`,
   `bfm`, and `bfm-worker` across `darwin-arm64`, `linux-x86_64`,
   `linux-aarch64`, and `windows-x86_64`, uploads `superaligned-<target>.tar.gz`
   and `checksums.txt`, and `.github/workflows/image.yml` builds and publishes
   the container image.

## Packages

The SDKs are the only published packages and version on their own. Each has a
tag prefix: `sdk-rs-v`, `sdk-ts-v` or `sdk-py-v`.

1. Bump the version in the package manifest.
2. Generate its changelog from the package directory:
   `git-cliff --include-path '<path>/**' --tag-pattern '<prefix>[0-9].*' -o <path>/CHANGELOG.md`
3. Commit `chore(release): prepare <name> X.Y.Z`.
4. Tag `<prefix>X.Y.Z`.

| Package             | Path              | Tag prefix |
| ------------------- | ----------------- | ---------- |
| `superaligned`      | `sdks/rust`       | `sdk-rs-v` |
| `@superaligned/sdk` | `sdks/typescript` | `sdk-ts-v` |
| `superaligned`      | `sdks/python`     | `sdk-py-v` |

## Internal crates

`bfm-engine`, `superaligned-cli` and `bfm-tests` set `publish = false` and keep the
workspace version.
They are never published.
