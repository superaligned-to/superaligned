# Changelog

All notable changes to `bfm`. Generated with git-cliff from commits under `sdks/rust`.

## [Unreleased]

### Features

- **sdk-rust:** Write sources and links, patch attributes with `update`, and read graph attributes and edge labels
- **sdk-rust:** Add links to a stored memory with `link`

## [0.2.0] - 2026-11-17

### Features

- **server:** Add readyz and report database state in health
- **sdk-rust:** Read the memory graph and show linking and ingest in the README

### Fixes

- Require a dry-run count to apply a purge, check model names, keep metrics on loopback

### Refactors

- **sdk:** Make the SDKs independent projects with this repository as their source
- **server:** Remove enterprise route stubs and not\_available\_on\_edition
- Remove namespaces from the engine, server and CLI
- **sdks:** Remove namespaces and sync contracts
- Drop the transfer service, dead namespace parameters and stale namespace texts
- **server:** Remove dashboard-only routes, browser origins and non-http model urls
- **store:** Run every test on postgres and drop the sqlite dependency

### Documentation

- **sdk:** Describe the duplicate write as a 200 with the existing id
- **api:** Show linking, ingest and the graph, not just one write
- Correct install commands and remove the dashboard recording

### Tests

- **sdk:** Assert the duplicate write and lexical search against a real server

### Build and CI

- **sdk:** Sync the SDK contracts from docs/openapi.json and fail the guards on drift

### Chores

- **sdk:** Re-vendor openapi.json after the server and spec fixes
- **rust:** Use low-disk development profiles
- Remove stale Node-server, alarm and memory\_bin leftovers
- **sdk-rust:** Prepare bfm for crates.io publishing
- **release:** Prepare bfm 0.1.0
- **release:** Prepare bfm 0.1.1
- **sdks:** Refresh the recorded contract commit
