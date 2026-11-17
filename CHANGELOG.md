# Changelog

All notable changes to BFM. Generated from conventional commits with `git cliff -o CHANGELOG.md`.

Changes before 0.1 are in [docs/history/changelog-pre-0.1.md](docs/history/changelog-pre-0.1.md).

## [0.2.0] - 2026-11-17

### Fixes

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

### Refactors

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

### Documentation

- Remove namespaces
- Drop mentions of the dashboard, editions and namespaces
- Correct install commands and remove the dashboard recording

### Tests

- **cli:** Refuse a bad embedding driver in the reconfigure test
- **store:** Log a left-behind test schema instead of printing it

### Chores

- **deps:** Ignore the chrono unmaintained advisory until 2027-02-01
- **scripts:** Delete the custom typescript checker
- **sdks:** Refresh the recorded contract commit
## [sdk-rs-v0.1.1] - 2026-11-15

### Features

- **sdk-rust:** Read the memory graph and show linking and ingest in the README

### Fixes

- **guards:** Count bfm-scrub as an internal shipped crate
- **deps:** Pin the bfm-scrub path dependency version for cargo-deny

### Refactors

- **scrub:** Keep bfm-scrub as an internal crate

### Documentation

- **libs:** Shorten the crate READMEs
- **api:** Show linking, ingest and the graph, not just one write
- **changelog:** Separate the package changelog sections

### Chores

- Apply biome formatting to the SDK docs and hook test
- **release:** Prepare bfm-reldate 0.1.1
- **release:** Prepare bfm-beam 0.1.1
- **release:** Prepare bfm-ctxpack 0.1.1
- **release:** Prepare bfm 0.1.1
## [0.1.0] - 2026-11-15

### Features

- **oss:** Split memory engine, CLI, and 3D graph
- **ui:** Graph viewer on file routes with Effect boundaries and local controls
- **cli:** Remove client sign-in, stored credentials and bearer forwarding
- **server:** Remove the /auth/status route and hosted auth fixtures
- **config:** Drop tokenStorePath and publicUrl and the token-store alias
- **cli:** Remove the former-install cleanup for nevermem hooks, plugins and MCP keys
- **store:** PostgreSQL trigger, function, savepoint and lock keys use memory names
- **server:** Editions plug a gate, backend and boot policy into the shared pipeline
- **server:** Editions reuse the conversion and search helpers and see boot-time settings
- **cli:** Remove the ui command and serve --ui-dir; memory-ui serves the dashboard
- **server:** The server is HTTP/MCP only and no longer serves static files
- **ui:** Memory-ui serves the dashboard and forwards only read routes to the server
- **ui:** Read-only dashboard with overview, memories, activity and ingestion views
- Memory speaks HTTP ACLP
- Remove the janitor and maintain
- **ui:** Remove the janitor views
- **backup:** Pluggable backup sink with scheduled snapshots and journal archive (END-2336)
- **api:** Reshape /v1 into resource routes with one error and page envelope
- **mcp:** Ingest\_queue, system\_diagnostics and route-backed parity tools
- **cli:** Memory ingest-queue replaces memory journal and reads a bounded tail
- **ui:** Read the reshaped /v1 API and show the ingest queue
- **server:** Export capabilities so each edition generates its own
- **store:** Store the graph next to each memory and assemble views from it
- **recall:** Fill to the token budget, fuse seeds by rank, seed named entities, pack adjacent turns with dates
- **ingest:** Take observedAt on turns, resolve dates against it, keep one fact per detail
- **recall:** Default the recall token budget to 4000
- **doctor:** Warn when Ollama will unload the embedding model within the hour
- **recall:** WithMemories returns the packed memories, so the ACLP hook recalls in one call
- **ingest:** Date time phrases in code against the turn that said them
- **recall:** List packed memories by day under date headings
- **config:** Read memory.toml with snake\_case keys instead of memory.json
- **agent:** Add the bounded tool loop and backend session seam
- **agent:** Add the chat backend adapter and a tool-calling doctor check
- **bench:** Add the coding extraction fixture and scorer
- **alias:** Stage, commit and remove entity aliases with history
- **graph:** Store entity-to-entity relations
- **entity:** Resolve entity subtypes from a vocabulary
- **category:** Validate categories against a vocabulary
- **profile:** Load and resolve namespace profiles
- **agent:** Add the codex backend adapter over app-server
- **profile:** Ship the coding, product and org presets and the judge and rerank fragments
- **agent:** Add the extraction tools and the tool-driven runner
- **service:** Extract observed turns through the tools and store relations, links and aliases
- **profile:** Append the namespace profile's judge and rerank fragments at their call sites
- **correction:** Apply tool corrections to the exact note id
- **service:** Import through the extraction tools, drop the JSON extraction path and rebuild the bench arms
- **llm:** Chatgpt sign-in oauth, token store and provider
- **llm:** Chatgpt responses transport, login and logout commands and doctor check
- **install:** Strip aclp-ts runtime hooks and the old registry entry, flag them in doctor
- **store:** Drop one vector space of a namespace
- **embeddings:** Wait out Retry-After on a refused call
- **cli:** Memory embeddings rebuild moves a store to a new embedding model
- **install:** Install harness hooks through aclp and register memory as an aclp server
- **openclaw:** Serve memory search over the provider runtime and flush before compaction
- **doctor:** Probe each installed aclp hook with a synthetic event
- **aclp:** Recall follows the session's workspace and a short follow-up recalls with the last meaningful prompt
- **aclp:** Memories record their workspace, recall prefers the caller's and replies are captured from model.finished
- **ingest:** Keep each observed turn as a source record and link facts to it
- **cli:** Memory sources backfill rebuilds source turns from the ingest journal
- **recall:** IncludeSource packs source turns beside the memories that cite them
- **recall:** IncludeSource is on by default after it won at equal budget
- **settings:** Store runtime settings as TOML and convert settings.json once
- **install:** Write harness.toml and convert harness.json once
- **desktop:** Add the Tauri 2 shell with tray, quick recall and embedded dashboard server
- **desktop:** Add the offline, settings, recall, log and gpu pages
- **ui:** Website design system, light and dark themes, dithered art and a top header
- **ui:** Onboarding checklist, live recalls and sparklines on the overview
- **observe:** Make turn ingestion idempotent
- **cli:** Add replay-transcripts to backfill Claude Code and Codex transcripts
- **ui:** Hand-built icon set, logo mark, wordmark, favicon and app icon sources
- **ui:** Sidebar shell, desktop title strip and focus, skeletons, first-load motion and measured contrast
- **ui:** Overview pulse widgets for keep rate, daily pace, recall use and latency
- **store:** Split a queue or recall log held whole into one row per line on open, and add in-place row rewrites
- **store:** Fold a time window page by page and measure a large split on postgres
- **store:** Add the ingest queue table with leased claims, retries and depth limits on postgres and sqlite
- **config:** Add the ingest queue depth, worker, attempt, lease and retention settings
- **api:** Show and manage the ingest queue from the cli, rest, mcp and dashboard
- **service:** Queue ingest envelopes and work facts and documents from the ingest queue
- **server:** Serve POST /v1/ingest, an NDJSON ingest stream and the ingest MCP tool
- **cli:** Add memory ingest to send JSON or NDJSON items to the daemon
- **brand:** New dithered banner, app icon and mark
- **ui:** Show BFM as the product name in the title, sidebar and onboarding
- **desktop:** Name BFM in window titles, tray tooltip, menu and status text
- **cli:** Name BFM in help, status and setup messages
- **core:** Resolve BFM\_ and MEMORY\_ env, ~/.bfm state dir, bfm.toml and x-bfm headers through one module
- **cli:** Build the bfm binary next to the memory alias
- **apps:** Read BFM\_ env names and x-bfm headers with the old names as fallback
- **store:** Open a store under schema memory until it is renamed to bfm
- **cli:** Create embedded clusters as bfm and still open memory role and database
- **cli:** Name the launchd agent and systemd unit bfm and still manage the memory ones
- **cli:** Register aclp and MCP servers as bfm and accept memory entries as ours
- **cli:** Add bfm upgrade for data dir, service, registrations, desktop folders and database
- **desktop:** Use the to.superaligned.bfm identifier and find the bfm binary first
- **server:** Generate an OpenAPI document from the route table with a drift test
- **cli:** Add bfm openapi to print or write the generated document
- **client:** Add the Effect client with memories, recalls, turns and ingest
- **client:** Add the client, transport, typed errors, paging and health
- **memories:** Add namespaces and the memory write, list, search, get and forget calls
- **recalls:** Add recall, recall history and feedback, turns and ingest calls
- **contract:** Pin the BFM OpenAPI document with its commit and hash
- **errors:** Add the BfmError hierarchy with safe messages
- **models:** Add the response models and the Page type
- **core:** Add the sans-io request building and response decoding
- **transport:** Add the sync and async httpx transports behind one interface
- **client:** Add the async client and generate the sync client from it
- **config:** Lower the hook recall floor default to 0.55
- **store:** Support sslrootcert for verified PostgreSQL TLS
- **server:** Add readyz and report database state in health
- **server:** Expose prometheus metrics on a separate listener
- **server:** Add bfm-server binary configured from BFM\_\* env on Postgres only
- **core:** Move the leveled JSON logger into bfm-core and add log\_level
- **server:** Serve the built UI from BFM\_UI\_DIR
- **image:** Add Dockerfile, compose stack and gated GHCR publish workflow
- **server:** Add request id and access log line
- **cli:** Discover harnesses, Ollama and endpoint models in init
- **llm:** Route extraction and judge jobs to per-job provider and model
- **cli:** Choose a local embedding model in setup
- **cli:** Guide setup through per-job inference, embeddings and review
- **cli:** Verify setup routes with consented synthetic probes
- **release:** Add workspace version release model
- **release:** Version publishable crates independently of internal ones
- **reldate:** Extract relative\_date into the bfm-reldate crate
- **beam:** Extract the best-first traversal into the bfm-beam crate
- **scrub:** Extract the log scrubber into the bfm-scrub crate
- **ctxpack:** Extract the context packer into the bfm-ctxpack crate

### Fixes

- **store:** SQLite state reads accept TEXT and BLOB bodies
- **llm:** Claude CLI results parse as one JSON document
- **server:** HTTP connections are bounded and drain on shutdown
- **vendor:** Aclp-rust packages memory-provenance.json
- **cli:** Dispatch, usage and serve drop the removed ui command and ui-dir option
- **store:** Postgres tests drop their schema after the store and its index build have closed
- **service:** Rule-proposals accepts a query-string limit
- **recall:** Fuse seeds by summed scores, keep neighbours inside the rerank set, re-record parity and sweep fixtures
- **api:** GET /v1/memories answers the one page envelope {items,total,nextCursor}
- **pg-embedded:** Keep each install's cluster under its dataDir, share only the binaries
- **cli:** Memory postgres reads dataDir from the config and prints the cluster directory
- **store:** A lock or pool that cannot be had fails the request with 503 instead of panicking the worker
- **store:** A recall's use counters do not make a move or promotion see a changed memory
- **vectors:** Keep stored vectors as written and normalize only the cached copies
- **recall:** A setup that outlasts the semantic budget still degrades with the embedding overlapped
- **category:** Add catIndex to the UI and satisfy fmt, biome and clippy
- **profile:** Name the item parser type and format the doctor check
- **profile:** Give the doctor profile tests their own temp dir helper
- **tests:** Give the note correction tests the judge fragment field
- **ui:** Drop the type assertion in the payload test and format the bench fixture
- **agent:** Harden alias, correct and recall tools against poisoned or oversized input
- **llm:** Contain codex home, bound reads, redact urls and refuse linked profile files
- **bench:** Compare a profile arm with the tool loop and record the decisions taken
- **settings:** Rename legacy camelCase stored settings and drop the stale JSON extraction override
- **ingest:** An unknown fact category maps to the nearest one instead of failing the batch
- **store:** Bump the vector revision at commit, and stop locking the vector\_spaces row per write
- **cli:** Memory embeddings rebuild counts identical text once
- **doctor:** Do not flag the aclp-managed opencode plugin
- **server:** The routed transport forwards tool sessions to the selected provider
- **recall:** Abstain on prompt-time recall when no stored memory is close to the prompt
- **recall:** Lower the prompt recall similarity floor to 0.6
- **service:** Recover pending batches on boot and back off a failing idle flush
- **ingest:** Cap a kept source turn at 8000 characters
- **sources:** Forgetting or purging a memory removes the source turns only it cited
- **recall:** The source-turn test module keeps its own import list
- **openclaw:** Read search hits and test server ports without type assertions
- **ui:** Default memory-ui to port 8790 so it runs beside the ACLP endpoint on 8788
- **desktop:** Show the dock icon and focus the main window at launch
- **service:** Run extraction without the state lock or a pooled connection
- **recall:** The HTTP recalls route is not a prompt-time surface unless the request says so
- **recall:** Parse test bodies without expect
- **ui:** Use the activity entry point and typed guards instead of assertions
- **store:** Cap stream\_seek at its limit and test the queue rename and seek reads on postgres
- **desktop:** Store the 32, 128 and 256 px icons as RGBA so the shell builds
- **backup:** Write pg\_dump output to the dump file instead of a discarded pipe
- **upgrade:** Keep env and extra fields and migrate project-scoped claude code mcp entries
- **upgrade:** Stop before the agent swap on config or db failure and keep the old plist until bootstrap works
- **store:** Refuse to open when both the bfm and memory schemas exist
- **upgrade:** Print a runnable embedded undo and drop a stray bfm\_upgrade role on rerun
- **server:** Identify as bfm in mcp serverInfo, aclp discovery and healthz while the probe still accepts memory
- **transport:** Send content-type on every mutation, as the server requires
- **lint:** Elide a lifetime and document the mock test crate
- **lint:** Use expect in the live test helpers
- **server:** Require Content-Type only when a request carries a body
- **service:** Answer a duplicate write with the first memory and duplicate true
- **service:** Answer search 503 unavailable when the embedding provider is not ready
- **core:** Prefer the bfm dir only when it holds a store, else keep the memory dir
- **cli:** Stop an embedded postgres left running by an interrupted upgrade before the rename
- **cli:** Resume the agent swap after an interrupted upgrade and size the disk check by the dump
- **desktop:** Reserve the titlebar inset only under the macOS overlay and give local pages a drag strip
- **ui:** Keep the collapsed sidebar usable, mark drag regions and stop persisting health
- **ui:** Show no-data and loading states honestly and apply the copy, motion and hover rules
- **server:** Own the ingest stream pump so a dropped response cancels it
- **recall:** Count source turns in the hook abstain floor
- **tests:** Raise the recursion limit for three test crates under the size-optimized dev profile
- **server:** Refuse an invalid listen address or public URL at boot
- **store:** Pass pool\_max in the schema\_version test options
- **server:** Log overview stats refresh failures through the JSON logger
- **config:** Give log\_level its own read-only registry slot
- **cli:** Hide endpoint credentials and ask before sending API keys in discovery
- **cli:** Satisfy clippy in discovery test
- **cli:** Name the embedding host before re-embedding memories
- **cli:** Keep env-sourced llm api key out of bfm.toml on reconfigure
- **cli:** Disclose chatgpt route as remote before consent
- **sdk-rust:** Package the crate archive the release job uploads

### Performance

- **service:** Ingest health reads only its baseline window
- **store:** Bump recall access counts in one narrow statement per recall, without reading content
- **recall:** Record access counts and the recall journal after the answer, drained at shutdown
- **boot:** Listen before warming projections and vectors, recall lexical and graph meanwhile, log startup phases
- **vectors:** Store unit vectors, score by f32 dot, patch the SQLite cache in place
- **projection:** Refresh by the ids each commit changed, patching records, BM25 and the graph
- **journals:** Cap journal rows outside the text window and read alarm windows from the tail
- **vectors:** Score with a lane-zipped dot product that vectorizes
- **vectors:** Take the dot product's lanes as fixed-size chunks
- **state:** List stream keys by walking the key index, not every row
- **recall:** Embed the query while the projection loads and lexical search runs
- **server:** Opt-in single-flight response cache for heavy admin reads and a slim recalls view
- **ui:** Stale-ok reads, a persisted query cache, a slim recents read and a 24 hour activity default
- **store:** Seek queue reads to their time window and read stream tails from the end
- **service:** Rebuild the ingest rollup without holding the window and sweep small streams whole
- **service:** Read the ingest log only back to the oldest fresh pending file when importing
- **store:** Keep a bounded top-k and scan large vector sets on several threads
- **core:** Find an entity's memories through a per-projection index instead of scanning the corpus
- **service:** Build the recall log entry on the recorder task instead of the request
- **core:** Intersect interned sorted token ids in diversify instead of hashing strings
- **core:** Rank only the documents a query touched and clone ids for the kept results
- **service:** Cache single-text query embeddings in a bounded in-process map

### Refactors

- **rust:** Delete unused helpers
- **store:** PostgreSQL state adapter lives in postgres/state.rs
- **server:** Route inventory lists only the 41 served routes
- **cli:** Private file writes and clock helpers live outside the credential module
- **cli:** Export writes its file through the shared private-file writer
- **ui:** The graph explorer reads through shared request, error and query modules
- **repo:** Move the bench crate out to superaligned-to/membench
- **cli:** Remove memory hook, the native host and its bundled plugins
- **service:** Remove rule proposals, their route, MCP tool, export stream and purge handling
- **ui:** Remove the rule proposals panel from the ingestion page
- **tiers:** Remove tier and private scope handling, to be reimplemented in memory-ee
- **mcp:** Fold eight redundant tools into their neighbours
- **alarms:** Remove Telegram delivery and the alarm engine, keeping extraction error journaling
- **cache:** Remove the Redis cache and its client, keeping the in-process cache
- **legacy:** Remove the janitor schema cleanup, the camelCase settings migration and the old native-hook cleanup
- **config:** Replace hand-counted key tests with table invariants
- Remove pub items nothing references, including the dead summarize\_memories duplicate
- **cli:** Rename the native harness module to aclp, fix usage text and stale wording
- **config:** Remove graph\_enabled, the graph is always on
- **recall:** Remove the optional LLM rerank
- **service:** Remove the decision model module and its settings
- **core:** Remove unused quality\_eval and digest recall\_feedback
- Remove uncalled helpers in random, ingest\_queue and temporal
- **core:** Remove the never-populated summaries recall section
- **cli:** Drop the decision endpoint from the backup restore allow-list
- **store:** Drop the filesystem store, keep postgres and sqlite
- **store:** Rename the journals to the ingest queue and recall log, with a one-time key migration
- **service:** Sweep the queue and the recall log by sequence window instead of rewriting them whole
- Rename the ingest history to the ingest log and move stored names, settings and routes with it
- **service:** Feed extraction from the leased ingest queue instead of pending buffer files
- **service:** Apply the ingest side effects after the batch is queued
- **crates:** Rename memory-\* crates to bfm-\*
- **packages:** Rename memory-ui and memory-openclaw to bfm-ui and bfm-openclaw
- **openclaw:** Name the product BFM in the plugin messages, banner and package text
- **desktop:** Rename the crate, bundle product name and tray id to bfm
- **doctor:** Say BFM service and bfm doctor in the down message and the hook probe prompt
- **sdk:** Make the SDKs independent projects with this repository as their source
- **ingest:** Type verdicts and reasons, require a queued timestamp and drop dead record\_dropped params
- **core:** Narrow internal constants and modules and drop the source-scanning env test
- **service:** Move the ingest log sweep into its own module and name its result
- **cli:** Split the upgrade run into dry run and apply and name its mode
- **server:** Name the route and field in openapi build errors
- **service:** Parse each pending buffer once on import and split session restore
- **store:** Close the rename connection on every path through one helper
- **cli:** Remove the memory binary and its env, header and archive fallbacks
- **server:** Drop BFM\_AUTH\_EXPOSURE\_ACKNOWLEDGED
- **cli:** Remove bfm upgrade and the legacy memory compatibility
- **cli:** Remove bfm container command
- **config:** One env table drives env\_config and file overrides
- **server:** Remove enterprise route stubs and not\_available\_on\_edition
- **core:** Drop Node text semantics for native char counting and trimming
- **core:** Replace the hand-written pattern matcher with the regex crate
- **core:** Replace JsonValue with serde\_json::Value
- **store:** Replace JsonValue with serde\_json::Value
- **service:** Replace JsonValue with serde\_json::Value
- **server:** Replace JsonValue with serde\_json::Value
- **cli:** Replace JsonValue with serde\_json::Value
- **tests:** Replace JsonValue with serde\_json::Value

### Documentation

- **rust:** Intra-doc links resolve under -D warnings
- Changelog, fixture and plugin notes match the OSS split
- README is a short entry point and long-form docs move to the website
- Security policy and changelog describe the auth-free local service
- Changelog records the rename cleanup and drops the former monorepo's history
- README and changelog describe the API-only server
- **readme:** Memory-ui is the read-only dashboard started next to the server
- Describe the reshaped /v1 API and its breaking changes
- **readme:** The embedded cluster lives under dataDir
- **readme:** Realign the storage table
- **profiles:** Record the design, what was built and the first measurement
- **profiles:** Mark the coding preset as shipped
- **profiles:** Record the full benchmark results and the security review
- **install:** Document the aclp install path and keep the install smoke test hermetic
- **contributing:** Use the CI test database password
- **changelog:** Source turns
- **changelog:** Forgetting removes source turns and the multi-hop trade-off
- **desktop:** Add the desktop README, check:desktop script and changelog entry
- **ui:** Describe the sidebar, desktop adaptation and the faster reads
- **changelog:** Record the filesystem removal, the queue rename and the faster queue reads
- **readme:** Add the LoCoMo results table beside retrieval-only systems
- **readme:** Lead with the pitch, proof and quickstart
- **changelog:** Record the row-per-line queue and recall log, and extend the scale bench to a whole-body store
- **readme:** Add the dithered banner, galaxy demo, story and worked examples
- **ingest:** Describe the ingest API, its stream and its limits
- **brand:** Call the product BFM in the README, docs and changelog
- **repo:** Point repository links at superaligned-to/bfm and note the crate renames
- **repo:** Use the bfm command, server name and binary in the readme, help text and issue template
- **repo:** Give the readme code fences a language and allow the html banner as first line
- **changelog:** Record the OpenAPI document and keep biome off the generated file
- **readme:** Add the README with executed recall, Promise and failure examples
- **readme:** Add the quickstart with a recall example, errors, namespaces and ingest
- Add the README and the recall examples
- **sdk:** Describe the SDK layout, the contract flow and releases
- **openapi:** State the MIT license and document the namespace, content-type, duplicate and search errors
- **changelog:** Record the content-type, duplicate write, search 503 and OpenAPI fixes
- **sdk:** Describe the duplicate write as a 200 with the existing id
- **store:** State the queue lease, depth and retry contract and the sweep plan
- **repo:** Point the installer and docs at the renamed GitHub repositories
- **changelog:** Record the GitHub repository renames
- **readme:** Lead with any agent, add validity windows, a limits section and the upgrade note
- **brand:** Redraw the dithered banners as BFM, Blazingly Fast Memory for any agent
- **brand:** Add the works-with logo strips for light and dark
- **config:** Move the configuration, storage, ingest queue and backup tables out of the README
- **readme:** Lead with the benchmarks and the works-with strip, add philosophy and ACLP, show both install paths
- **readme:** Cut the prose, show without and with, a config cheatsheet and SDK examples
- **readme:** Link the renamed benchmark repository
- **backup:** Stop naming the removed enterprise repository in the s3 message
- **readme:** Lead with continuous memory and show a harness session without and with BFM
- **readme:** Use the generated team store for the date and abstain examples
- **brand:** Show the works-with logos in their real colors
- **config:** Explain profiles, the three presets, custom profiles and the recall caveat
- **sdks:** Add side-by-side connect, write and recall examples for the three SDKs
- **brand:** Put black and white marks on black tiles and show the OMP and GitHub Copilot logos
- **readme:** Cut the README to the essentials, add the size table and move the rest into docs
- **brand:** Replace the demo animation with a real capture on the generated team store
- Drop tracker ids and internal repo names from the changelog and fixtures readme
- **changelog:** Record the recall latency work with 30k measurements
- **readme:** Note the recall cpu drop at 30k
- **self-host:** Add the self-hosting guide
- **self-hosting:** Separate sslmode prefer fallback from require
- **self-hosting:** Limit BFM\_ names to the planned table
- **self-host:** Apply biome formatting to the env table
- **config:** Align backup\_dir table row
- **config:** Format the per-job routing table
- **changelog:** Regenerate with git-cliff
- **release:** List bfm-scrub and the Rust SDK in the package table

### Tests

- Test data and recorded fixtures use memory names and a neutral sample project
- **ui:** The overview test waits for the system panel before asserting on it
- **bench:** Graph-bench times recall and the graph view on any driver
- **store:** The vector ladder test expects the core schema version
- **openclaw:** Wait for the daemon to exit before removing its home
- **bench:** Graph-bench can embed queries through a real endpoint and prints every recall stage
- **ingest:** The recorded extraction cases cover category mapping
- **store:** The redis cache round trip allows a 1000 ms connect under load
- **store:** The version three migration test expects the current schema version
- **llm:** Give the oversized stream test a timeout that cannot race the transfer
- **settings:** Count the recall\_prompt\_min\_similarity key in the registry tests
- **config:** The schema has the recallIncludeSource setting
- **cli:** Sources backfill dates, orders and links turns and is idempotent
- **service:** Persist requests in curation tests carry no source turns
- **config:** The schema counts include recall\_include\_source
- **server:** Keep the new tests clippy-clean
- **wire:** Size the ingest bench from the environment and fix its ack accounting
- **upgrade:** Check the pre-upgrade dump against a real database
- **wire:** Check live responses and examples against the documented schemas
- **client:** Cover every method, the error mapping, timeouts, cancellation and the vendored contract
- **package:** Pack, install in a clean consumer and import every export
- **live:** Write, recall, read back and forget against an ephemeral SQLite server
- **live:** Run the README examples against the server
- **contract:** Check every method against the vendored OpenAPI document and its examples
- **live:** Write and recall against a real server on a temporary SQLite store
- Cover requests, errors, contract, parity, README and the live lane
- **sdk:** Assert the duplicate write and lexical search against a real server
- **store:** Pin the bounded vector scan to a full sort below and above the parallel threshold
- **core:** Pin the indexed entity section to the corpus scan
- **config:** Restore the non-legacy config parse tests
- **config:** Restore the env\_config default namespace test
- **cli:** Keep the key-consent discovery test off the real Ollama port
- **release:** Assert check-tag names both versions
- **crates:** Assert raised runtime crate ceiling of 24

### Build and CI

- One local and CI gate covers every lane against real services
- Every workflow pins actions to reviewed release commits
- **deps:** Rusqlite 0.41 for the bundled SQLite fix in RUSTSEC-2026-0459
- **sdk:** Sync the SDK contracts from docs/openapi.json and fail the guards on drift
- **guards:** Scan the SDK trees for module size and lint their READMEs, leave their formatters to them
- **sdk:** Add path-filtered SDK workflows with live lanes and release stubs that publish nothing

### Chores

- **tooling:** Biome, markdownlint and exact pins own formatting and installs
- Apply Biome and Prettier formatting and safe lint fixes
- **brand:** Remove retired logo assets
- **fixtures:** Delete recorded fixtures no test reads
- **deps:** Drop the crypto crates authentication needed and cap direct crates at 25
- **fixtures:** Keep only sections a test reads and map each corpus to its test
- Rustfmt the shorter sample entity name
- **ingest:** Format the category test
- **scripts:** Remove the demo script that drove the old node hook
- **repo:** Remove the profiles doc and the Hermes provider
- **tests:** Order the source-turns test imports
- **deps:** Drop getrandom and base64 from memory-cli and chrono from memory-store, which never use them
- **ui:** Order the activity entry exports
- **tests:** Satisfy clippy in the queue scale bench
- **wire:** Satisfy clippy in the ingest tests
- **docs:** Format the ingest tables with biome
- **install:** Install bfm with a memory alias and use BFM\_ names in CI, scripts and docs
- **install:** Run bfm upgrade from install.sh when an earlier install is found
- **repo:** Rename the ci database, temp dir prefixes and test data dir to bfm and ignore bfm.toml
- **repo:** Reformat the openclaw readme table and the ui serve test
- **desktop:** Format main and sort the renamed crate in the lockfile
- **repo:** Set up the pnpm package, strict TypeScript, Biome and the vendored OpenAPI contract
- Scaffold the bfm crate with a pinned toolchain and the lint baseline
- **gate:** Add the check script, cargo deny policy, MSRV and contributing guide
- **repo:** Scaffold the bfm package, license and tooling
- **check:** Add the gate script and the installed-wheel check
- **sdk:** Re-vendor openapi.json after the server and spec fixes
- **logs:** Prefix stderr log lines with bfm
- **assets:** Drop the unreferenced demo video and poster from the tree
- **ui:** Use a neutral project name in the sample data
- Drop tracker ids and porting notes from comments and fixtures, use neutral sample names in Rust tests
- Apply rustfmt and give the integration recall deps an entity index slot
- **rust:** Use low-disk development profiles
- Apply biome formatting to two markdown files
- **docs:** Format the metrics table
- Remove stale Node-server, alarm and memory\_bin leftovers
- **git:** Add in-repo commit-msg and pre-push hooks
- **core:** Delete js\_json
- **release:** Move the prose changelog to docs/history
- **release:** Generate the CHANGELOG with git-cliff
- **sdk-rust:** Prepare bfm for crates.io publishing
- **release:** Prepare 0.1.0
- **release:** Prepare bfm-reldate 0.1.0
- **release:** Prepare bfm-beam 0.1.0
- **release:** Prepare bfm-scrub 0.1.0
- **release:** Prepare bfm-ctxpack 0.1.0
- **release:** Prepare bfm 0.1.0
- **libs:** Ship the MIT license text with each crate
