# Releasing

Only a maintainer cuts a tag.

## Product

One SemVer product version lives in `[workspace.package]` in `Cargo.toml` and is mirrored in `workers/superaligned-worker/Cargo.toml`.

1. Run `node scripts/release-prepare.mjs X.Y.Z`. It bumps `[workspace.package]` in
   `Cargo.toml` and `workers/superaligned-worker/Cargo.toml`, refreshes both `Cargo.lock`
   files, regenerates `docs/openapi.json` and the SDK contract copies
   (`sdks/*/contracts/*`), and commits `chore(release): prepare X.Y.Z`.
2. Generate the changelog for the release tag with
   `git-cliff --tag vX.Y.Z -o CHANGELOG.md` and commit the updated `CHANGELOG.md`.
3. Tag `vX.Y.Z`. `.github/workflows/release.yml` verifies both `Cargo.toml` and
   `workers/superaligned-worker/Cargo.toml` match the tag, builds and smokes `superaligned`,
   `aclp-hook`, and `superaligned-worker` across `darwin-arm64`, `darwin-x86_64`,
   `linux-x86_64`, `linux-aarch64`, `windows-x86_64`, and `windows-aarch64`,
   packages native installers (`.pkg` on macOS, `.deb` and `.rpm` on Linux,
   `-setup.exe`, `.msi`, and `.zip` on Windows) alongside `.tar.gz` archives,
   and uploads all artifacts with `checksums.txt` and `latest.json` (used by
   `superaligned update` to discover the latest version and per-target SHA-256
   digests). `.github/workflows/image.yml` builds and publishes the container
   image.

## Packages

The SDKs and native harness plugins version independently of the product. Each
has its own tag prefix.

1. Bump the version in the package manifest.
2. Generate its changelog from the package directory:
   `git-cliff --include-path '<path>/**' --tag-pattern '<prefix>[0-9].*' --tag <prefix>X.Y.Z -o <path>/CHANGELOG.md`
3. Commit `chore(release): prepare <name> X.Y.Z`.
4. Tag `<prefix>X.Y.Z`.

| Package                  | Path               | Tag prefix          |
| ------------------------ | ------------------ | ------------------- |
| `superaligned`           | `sdks/rust`        | `sdk-rs-v`          |
| `@superaligned/sdk`      | `sdks/typescript`  | `sdk-ts-v`          |
| `superaligned`           | `sdks/python`      | `sdk-py-v`          |
| `@superaligned/openclaw` | `plugins/openclaw` | `openclaw-plugin-v` |
| `superaligned-hermes`    | `plugins/hermes`   | `hermes-plugin-v`   |

`@superaligned/openclaw` publishes with a `^` range on the `@superaligned/sdk`
version in `sdks/typescript/package.json`, and its publish job fails if that
version is not on npm yet. When a plugin release needs a new SDK, push the
`sdk-ts-v` tag first and wait for its release to finish before pushing the
`openclaw-plugin-v` tag. If the plugin job already failed on that check, re-run
it once the SDK is published.

The Python packages repeat their version outside `pyproject.toml`: bump
`__version__` in `sdks/python/src/superaligned/__init__.py` and `USER_AGENT` in
`sdks/python/src/superaligned/_core.py` with the SDK, and `PLUGIN_VERSION` in
`plugins/hermes/superaligned_hermes/provider.py` and `version` in
`plugins/hermes/plugin.yaml` with the Hermes plugin. Their tests fail on a
mismatch.

`superaligned-hermes` depends on `superaligned` and `superaligned-aclp` from
PyPI. `superaligned-aclp` is released from `superaligned-to/aclp-sdk` with a
`py-v` tag. Publish both before pushing the `hermes-plugin-v` tag. The plugin
publish job fails if the minimum versions it requires from either package are
not on PyPI yet; re-run it once they are.

## Internal crates

`superaligned-engine`, `aclp-hooks`, `superaligned-cli`, `superaligned-worker`, and `superaligned-tests` set `publish = false`
and keep the workspace version.
They are never published.
