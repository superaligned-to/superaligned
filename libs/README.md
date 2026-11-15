# Publishable crates

Crates in `libs/` are published on their own. Each one follows these rules.

- The name starts with `bfm-`, such as `bfm-reldate`.
- `[package]` sets its own literal `version`. It never uses
  `version.workspace = true`; `scripts/check-crates.mjs` fails if it does.
- A release tag is `<crate>-vX.Y.Z`, such as `bfm-reldate-v0.1.0`.

The internal crates in `crates/` are `publish = false` and keep the workspace
version. See [RELEASING.md](../RELEASING.md).
