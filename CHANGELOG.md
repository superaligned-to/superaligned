# Changelog

All notable changes to BFM. Generated from conventional commits with `git cliff -o CHANGELOG.md`.

## [Unreleased]

### Features

- **server:** Let a host process supply the model transport and embeddings at boot
- **api:** Add links to a stored memory with POST /v1/memories/{id}/links

### Fixes

- **aclp:** Bound recall embedding time
- **cli:** Start embedded Postgres tools with a fixed locale

## [0.2.0] - 2026-11-18

### Features

- **sdk-rust:** Read the memory graph and show linking and ingest in the README
- **api:** Accept sources and links on writes, patch attributes in place and keep replaced memories readable

### Fixes

- **guards:** Count bfm-scrub as an internal shipped crate
- **deps:** Pin the bfm-scrub path dependency version for cargo-deny
- **service:** Answer 503 unavailable when the extraction model refuses the key
- **store:** Refuse a store that holds data under an old namespace
- **server:** Accept a null namespace argument and run queued jobs in the one pool
- **server:** Time out stalled headers and long requests
- **server:** Keep panic, 500 and readiness detail out of responses
- **server:** Refuse a non-loopback listen address without allow\_open\_network
- **server:** Take ACLP and background access from the auth
- Require a dry-run count to apply a purge, check model names, keep metrics on loopback
- **config:** Renumber the read-only settings after the merges
- **server:** Write whole numbers as integers in serialised responses
- **store:** Merge every old namespace in the printed statements with one update per table
- **server:** Hide internal failure text from mcp callers and code the timeout as unavailable

### Refactors

- **scrub:** Keep bfm-scrub as an internal crate
- **sdk-ts:** Rename the npm scope to @superaligned
- Rename gate to auth, checks and locks
- Remove namespaces from the engine, server and CLI
- **sdks:** Remove namespaces and sync contracts
- Remove the dashboard and desktop app
- **settings:** Stop converting stored namespace entries
- **scripts:** Drop dashboard rules from the typescript check
- Drop the transfer service, dead namespace parameters and stale namespace texts
- **server:** Inline the edition trait into boot
- Drop the namespace arguments, log field, metric label and fake route
- Share the json helpers, drop the s3 backup value and the unused libc dependency
- **server:** Remove dashboard-only routes, browser origins and non-http model urls
- **llm:** Keep the openai-compatible provider only
- **store:** Drop the sqlite engine and the migrate-store command
- **store:** Run every test on postgres and drop the sqlite dependency
- **config:** Turn 22 tuning settings into constants
- **cli:** Reduce init to endpoint, key, models, embeddings and storage
- **store:** Drop the earlier log key names and their one-time rename
- **settings:** Stop seeding a stored settings document from the config file

### Documentation

- **libs:** Shorten the crate READMEs
- **api:** Show linking, ingest and the graph, not just one write
- **changelog:** Separate the package changelog sections
- Remove namespaces
- Drop mentions of the dashboard, editions and namespaces
- Correct install commands and remove the dashboard recording

### Tests

- **cli:** Refuse a bad embedding driver in the reconfigure test
- **store:** Log a left-behind test schema instead of printing it
- **curation:** Share the memory-ops helper from the test library without a dead-code allowance
- **sdk-ts:** Give the live server a temporary home instead of the real one
- **settings:** Expect no stored document until one is written

### Chores

- Apply biome formatting to the SDK docs and hook test
- **release:** Prepare bfm-reldate 0.1.1
- **release:** Prepare bfm-beam 0.1.1
- **release:** Prepare bfm-ctxpack 0.1.1
- **release:** Prepare bfm 0.1.1
- **deps:** Ignore the chrono unmaintained advisory until 2027-02-01
- **scripts:** Delete the custom typescript checker
- **sdks:** Refresh the recorded contract commit
- **release:** Prepare 0.2.0
- **release:** Regenerate the api contract and changelog for 0.2.0
- **release:** Let the changelog repeat section headings per release
- **release:** Regenerate the changelog for 0.2.0
- **release:** Regenerate the 0.2.0 changelog
