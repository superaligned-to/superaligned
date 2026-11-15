# Changelog

All notable changes to `bfm`. Generated with git-cliff from commits under `sdks/rust`.

## [0.1.0] - 2026-11-15

### Features

- **server:** Add readyz and report database state in health

### Refactors

- **sdk:** Make the SDKs independent projects with this repository as their source
- **server:** Remove enterprise route stubs and not\_available\_on\_edition

### Documentation

- **sdk:** Describe the duplicate write as a 200 with the existing id

### Tests

- **sdk:** Assert the duplicate write and lexical search against a real server

### Build and CI

- **sdk:** Sync the SDK contracts from docs/openapi.json and fail the guards on drift

### Chores

- **sdk:** Re-vendor openapi.json after the server and spec fixes
- **rust:** Use low-disk development profiles
- Remove stale Node-server, alarm and memory\_bin leftovers
- **sdk-rust:** Prepare bfm for crates.io publishing
