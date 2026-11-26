# Releasing

Only a maintainer cuts a tag.

## Product

One SemVer product version lives in `[workspace.package]` in `Cargo.toml`.

1. Run `node scripts/release-prepare.mjs X.Y.Z`. It bumps the version,
   refreshes `Cargo.lock` and commits `chore(release): prepare X.Y.Z`.
2. Generate the changelog with `git-cliff -o CHANGELOG.md`.
3. Tag `vX.Y.Z`. GitHub Actions is disabled on the repository, so nothing runs
   on the tag: build the static binaries with `cargo zigbuild`, assemble the
   image from them, then publish the GitHub release and the image by hand.

## Packages

Publishable packages version on their own: the crates in `libs/` and the SDKs.
Each has a tag prefix: `<crate>-v` for a crate, and `sdk-rs-v`, `sdk-ts-v` or
`sdk-py-v` for an SDK.

1. Bump the version in the package manifest.
2. Generate its changelog from the package directory:
   `git-cliff --include-path '<path>/**' --tag-pattern '<prefix>[0-9].*' -o <path>/CHANGELOG.md`
3. Commit `chore(release): prepare <name> X.Y.Z`.
4. Tag `<prefix>X.Y.Z`.

| Package       | Path               | Tag prefix      |
| ------------- | ------------------ | --------------- |
| `bfm-reldate` | `libs/bfm-reldate` | `bfm-reldate-v` |
| `bfm-beam`    | `libs/bfm-beam`    | `bfm-beam-v`    |
| `bfm-ctxpack` | `libs/bfm-ctxpack` | `bfm-ctxpack-v` |
| `bfm`         | `sdks/rust`        | `sdk-rs-v`      |

## Internal crates

`bfm-core`, `bfm-store`, `bfm-service`, `bfm-memory`, `bfm-worker`, `bfm-server`,
`bfm-cli` and `bfm-tests` set `publish = false` and keep the workspace version. They are
never published.
