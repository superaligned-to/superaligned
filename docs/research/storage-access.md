# Nevermem grounding dossier — storage, access, auth, namespaces, server

Repo: /Users/rhighs/repos/remnic. Core = `packages/remnic-core` (~355k LOC of the ~600k).
All 30+ satellite packages depend on `@remnic/core`; none is depended on by core (verified via package.json scan).

## 1. Storage — filesystem-first, but not filesystem-only

**Primary store is markdown + YAML frontmatter.** `StorageManager` is the single persistence engine:
- `packages/remnic-core/src/storage.ts:1757` — `export class StorageManager extends TombstoneBlockedCaptureIndexHost` (305 KB file)
- `storage.ts:311` `serializeFrontmatter()`, `storage.ts:614` `parseFrontmatter()`, `storage.ts:1239` `parseEntityFile()`, `storage.ts:1428` `serializeEntityFile()`
- Layout is `facts/<date>/*.md`, `entities/*.md`, `profile.md` (see AGENTS.md tree).
- Sealed write path: `write-envelope.ts` `composeMemoryEnvelope()` → `storage.writeSealedMemory()` → `writeMemory()`.

**Also on disk (all under `memoryDir`), by kind:**
- JSONL sidecars (mandatory-ish, plain fs): `state/namespaces.jsonl` (`namespaces/catalog.ts:137` `CATALOG_FILE`), `memory-lifecycle-ledger.jsonl`, `tombstones.jsonl`, `state/buffer.json`, `session-namespace-bindings.json`, `session-toggles.json`, `behavior-signals.jsonl`, `policy-runtime.json`.
- **SQLite (better-sqlite3 ^12.6.2)** — five consumers, all optional/derived:
  - `src/memory-projection-store.ts:145,512` (read model over the md corpus; opened `fileMustExist: true` → derived/rebuildable)
  - `src/lcm/{engine,archive,dag}.ts` — gated by `lcmEnabled` (`config.ts:3618`, default `true` at `config.ts:663`; surface entry `config.ts:4369`)
  - `src/activity/store.ts` (screen-activity, desktop capture; `store.ts:1-12` header)
  - `packages/coding-graph/src/graph-store.ts`, `packages/capture-{audio,screen}/src/spool.ts`
  - Loader is lazy + throws a hint: `src/runtime/better-sqlite.ts:10 loadBetterSqlite3()`, `openBetterSqlite3()`
- **Search index backends are pluggable and default to an external CLI, not to an embedded DB.**
  `src/search/factory.ts:29 resolveNonQmdBackend()` + `src/search/port.ts:22`:
  `backend: "qmd" | "remote" | "meilisearch" | "orama" | "lancedb"` (+ `noop`).
  Default is `qmd` (`factory.ts:30 config.searchBackend ?? "qmd"`; validated at `config.ts:3161`).
  Files: `search/orama-backend.ts` (33 KB), `search/lancedb-backend.ts` (24 KB), `search/meilisearch-backend.ts` (12 KB), `search/remote-backend.ts`, `search/noop-backend.ts`.
  Core `package.json` hard-depends on `@lancedb/lancedb`, `@orama/orama`, `apache-arrow`, `meilisearch`, `better-sqlite3`, `@node-rs/argon2`, `openai`, `undici`, `@honcho-ai/sdk` — i.e. they are NOT optional peer deps today.

**Mandatory vs optional:** markdown corpus + JSONL state = mandatory. Everything else (SQLite projection, LCM, activity, and 4 of 5 search backends) is derived or config-gated. `storage-contract/` is not a store — it is a shared conformance test harness (`storage-contract/harness.ts` + 9 `.test.ts` suites: atomicity, cache-coherence, content-hash, failure-semantics, namespace-routing, round-trip, versioning, surface).

## 2. Access surfaces — one service, three thin transports (plus a lot of sprawl)

`EngramAccessService` is the single service layer. All three transports hold a reference to it:
- `src/access-service.ts:1247` — `export class EngramAccessService extends SupportPassportAccessServiceBase` (231 KB, ~133 methods)
- MCP: `src/access-mcp.ts:483` — `private readonly service: EngramAccessService` (112 KB)
- HTTP: `src/access-http.ts:392` — `protected readonly service: EngramAccessService` (176 KB)
- CLI: `src/access-cli.ts:508` — `service: new EngramAccessService(new Orchestrator(config))` (30 KB)

So there is **no triplicated business logic** — but each transport carries substantial transport-specific logic (schemas, idempotency, auth, batching). Supporting modules around them: `access-schema.ts`, `access-mcp-output-schemas.ts` (19 KB), `access-operations-batch.ts` (66 KB), `access-observe-write-surface.ts` (50 KB), `access-recall-surface.ts` (62 KB), `access-lcm-surface.ts`, `access-admin-ops-surface.ts` (33 KB), `access-surface-catalog.ts`, `access-boundary.ts`, `access-idempotency.ts`, `access-token-capabilities.ts`.

**Counts (grep-derived):**
- MCP tools: **77** `name: "engram.*"` literals in `access-mcp.ts`; **124** repo-wide across core (`access-mcp-admin-tools.ts`, `deep-recall-mcp-tools.ts`, `standup/mcp-tools.ts`, `external-wiki-mcp-tools.ts`, `access-wearables-meetings-surface.ts`, …). 171 distinct `engram.*`/`remnic.*` tool-name strings total (includes aliases). Every tool has a `remnic.` alias (`access-mcp-tool-names.ts`, `emit-legacy-tools.ts`).
- HTTP routes: **83 distinct `/engram/v1/...` paths** in `access-http.ts` (111 literal path strings once `/remnic/v1` duplicates are counted). Routing is a long `if (req.method === X && pathname === Y)` chain starting `access-http.ts:824`. Plus `/mcp` GET/POST/DELETE (Streamable HTTP) at `access-http.ts:892-902`.

## 3. Auth — static bearer tokens + a JSON token store; argon2 is only for the encrypted secure-store

Flow:
1. Token minting/persistence: `src/tokens.ts` — store at `~/.remnic/tokens.json` (`tokens.ts:59`; legacy `~/.engram/tokens.json` at `tokens.ts:63`). `buildTokenEntry()` at `tokens.ts:224` mints `prefix + randomBytes(24).toString("hex")` (`tokens.ts:226`) — **tokens are stored in plaintext, not hashed**. API: `loadTokenStore`, `saveTokenStore`, `commitTokenEntry:251`, `generateToken:258`, `listTokens`, `revokeToken`, `getAllValidTokens:289`, `getAllValidTokensCached:321`, `resolveConnectorFromToken:325` (5s TTL cache, `tokens.ts:294`).
2. Config-supplied token: `src/resolve-auth-token.ts` — `resolveAgentAccessAuthToken()` accepts a plain string or a host-resolved `SecretRef`; core never scans a host keychain itself.
3. HTTP verification: `access-http.ts:3759 private isAuthorized(req, pathname)`, `access-http.ts:3889 resolveAuthorizedEntry()`; compares with `timingSafeEqual` (`access-http.ts:2`). Constructor refuses to start without a token: `access-http.ts:479-480` `throw new Error("engram access HTTP requires authToken or authTokens")`. 401 emits a `www-authenticate` bearer challenge (`access-http.ts:855-858`).
4. Per-token capability scoping: `src/access-token-capabilities.ts` — `TokenCapabilities` (`:47`), `capabilityAllowsOp:247`, `assertOperationAllowed:302`, `assertNamespaceAllowed:317`, `resolveEffectiveNamespace:340`, `enforceNamespaceAllowList:371`, `assertFleetWideOperationAllowed:404`, and an `AsyncLocalStorage` carrier `tokenCapabilityStore:429`.
5. OAuth facade (server-only, for ChatGPT dev-mode apps): `packages/remnic-server/src/oauth.ts`.

**argon2 (`@node-rs/argon2`) is unrelated to request auth** — it is the KDF for the at-rest encrypted memory store: `src/secure-store/kdf.ts:37-56` (`KdfAlgorithm = "scrypt" | "argon2id"`), `secure-store/metadata.ts`, `secure-store/cipher.ts`, `secure-store/secure-fs.ts` (32 KB). CLI flag `--kdf` at `cli.ts:8782`.

## 4. Namespaces — resolver names

- Authenticated principal → namespace: `src/namespaces/principal.ts` — `resolvePrincipal:16`, `canReadNamespace:54`, `canWriteNamespace:66`, `isNamespacePolicyCovered:90`, `defaultNamespaceForPrincipal:108`, `recallNamespacesForPrincipal:117`, `citationAuthorizedNamespaces:145`.
- **The read/write plan is `src/scopes/scope-plan.ts`**: `resolveScopePlan():194` (the one entry both read and write paths use), `getConfiguredNamespaces:356`, `resolveNamespaceFromStorageDir:403`, `resolveWritableNamespaceValue:467`, `resolveScopedWritableNamespaceValue:518`, `resolveNamespacePreflight:575`. Callers: `orchestrator.ts`, `access-service.ts`, `access-admin-ops-surface.ts`, `admin/admin-surfaces.ts`, `orchestration/recall-internal.ts`, `orchestration/recall-introspection.ts`.
- Directory routing: `src/namespaces/storage.ts` — `resolveDefaultNamespaceRoot:147`, `resolveNamespaceStorageRoot:212`, `class NamespaceStorageRouter:256` (constructed once at `orchestrator.ts:1425`).
- Registry: `src/namespaces/catalog.ts` (110 KB) — append-and-compact `<memoryDir>/state/namespaces.jsonl` (`catalog.ts:34,137`).
- Search fan-out: `src/namespaces/search.ts` (25 KB), `src/access-memory-search-fanout.ts` (20 KB), `src/cross-namespace-budget.ts`.
- Per-scope config: `namespaces/scope-profiles.ts`, `scope-profile-config.ts`.
- **Off by default**: `config.ts:2930` `namespacesEnabled: cfg.namespacesEnabled === true`; default namespace at `config.ts:2967`.
- HTTP always drives authorization from the authenticated principal, never a client-supplied actor: `access-http.ts:702,729,1004-1018 resolveRequestPrincipal()`.

## 5. "Shared memory across agents" — what's real

- **Real and load-bearing: namespaces + token capabilities + the HTTP/MCP server.** That is the multi-agent story: many agents hold different bearer tokens, each token scoped to namespaces/operations, all hitting one `remnic-server` over one `memoryDir`. Everything in §3–§4 serves this.
- `src/shared-context/` (~30 files, `manager.ts` 33 KB) — real, wired into the orchestrator (`orchestrator.ts:496 SharedContextManager`). Envelope-based claims with authority/precedence/supersession/TTL for context shared between agents. This is the closest thing to a purpose-built multi-agent primitive.
- `src/spaces/` (38 KB) — personal/project/team memory dirs with push/pull + promotion (`spaces/index.ts:1-9`). Uses `spawnSync` (git). Feature-y, standalone, not referenced by the orchestrator.
- `src/peers/` (`peers/index.ts:1-12`) — a *peer registry* of people/agents you know (`peers/self/identity.md`), with a profile reasoner. It is a memory subject model, **not** a replication mechanism.
- `src/relay/` — `mission.ts` (66 KB) is a JSONL mission/event log with file locks; an agent-coordination experiment, not memory sharing.
- `src/sync/` — a single 9.6 KB file (`sync/index.ts:1-6`): "diff-aware sync" = hash-based re-ingestion of a watched source dir. Not device sync.
- Actual replication lives elsewhere and is heavy: `src/offline-sync.ts` (90 KB), `src/replica-divergence.ts` (43 KB), `src/replica-peers-config.ts`, `src/corpus-watermark.ts`, `src/transfer/`, `src/converge*` in the CLI. This is multi-*device*, not multi-agent.

**Verdict:** keep namespaces + token capabilities + shared-context. `spaces/`, `peers/`, `relay/`, `sync/`, `offline-sync`/`replica-*` are all cut candidates for an internal single-deployment fork.

## 6. Deployment modes — three, plus an MCP-stdio-ish fourth

1. **Standalone daemon/server** — `packages/remnic-server` (2.7k LOC). Entrypoint `packages/remnic-server/src/index.ts:1-13` ("Standalone Remnic memory server… no OpenClaw required"), bins `remnic-server` / `engram-server` (`remnic-server/package.json:15-18`). Loads `remnic.config.json`, builds `Orchestrator` → `EngramAccessService` → `EngramAccessHttpServer`, serves HTTP + `/mcp` Streamable HTTP. Deps: express, express-rate-limit, `@modelcontextprotocol/sdk`.
2. **In-process host plugin** — `packages/plugin-openclaw` (8.7k LOC, incl. `bridge.ts` that can delegate to the daemon), plus `plugin-codex`, `plugin-claude-code`, `plugin-hermes`, `plugin-pi`.
3. **CLI-only / embedded** — `packages/remnic-cli` (`bin: remnic`, `engram`; `index.ts` is 491 KB) and core's own `src/cli.ts` (386 KB), which also has an `mcp-serve` command (`cli.ts:6855`) and a `daemon-service.ts` in the CLI package.

No `StdioServerTransport` in core/server — MCP is served over the HTTP `/mcp` endpoint.

## 7. Cut-list candidates (one line each; **none is depended on by core**)

Separate packages (all `dependencies: @remnic/core`, i.e. consumers):
- `import-chatgpt|claude|gemini|mem0|supermemory|weclone|okf|lossless-claw` — one-shot corpus importers. Consumer.
- `connector-bee|omi|limitless|fireflies|granola|reitti|x|droid|replit|weclone` — external-feed pullers (wearables/meetings/location/social). Consumers; `connector-replit`/`connector-weclone` don't even depend on core.
- `capture-screen`, `capture-audio`, `capture-native-darwin-{arm64,x64,helper}` — desktop capture daemons + native macOS helpers. Consumers.
- `export-weclone` — training-data export. Consumer.
- `plugin-openclaw` (8.7k), `plugin-codex`, `plugin-claude-code`, `plugin-hermes`, `plugin-pi`, `shim-openclaw-engram`, `hermes-provider` — host adapters / legacy compat shims. Consumers. **The whole ecosystem-compat layer.**
- `bench` (96k LOC!), `bench-ui` — eval harness. Consumer.
- `belief-ledger` (2.5k), `coding-graph` (14k) — domain add-ons. Consumers.

Core subdirs that are optional-feature code *living inside core* (these are the ones that cost real surgery):
- `src/okf/` — Open Knowledge Format type mapping/render/lint. **Coupled**: `storage.ts:31` imports `assertNotOkfReservedBasename`, `okfTypeForMemory`.
- `src/wearables/` — transcript ingest pipeline. **Coupled**: `orchestrator.ts:423 WearablesService`, `storage.ts:100-101`.
- `src/meetings/` — retrospective meeting derivation. **Coupled**: `orchestrator.ts:424 MeetingsService`, `storage.ts:102 MeetingRecordStore`, `access-service.ts:118-119`.
- `src/activity/` — screen-activity SQLite store + day digest. Loosely coupled (own store).
- `src/standup/` — 5 small files (build/mcp-tools/http-glue). Trivially removable.
- `src/training-export/` — SFT/JSONL converters. Trivially removable.
- `src/connectors/` — in-core live connector registry (github/gmail/notion/droid-mcp/hermes-shim). Removable with the connector packages.
- `src/lcm/` — SQLite compressed-history engine, gated by `lcmEnabled`.
- `src/external-wiki*` (10 files, ~90 KB), `src/spaces/`, `src/peers/`, `src/relay/`, `src/sync/`, `src/offline-sync.ts` + `src/replica-*`, `src/support-passport/`, `src/console/`, `src/chat/`, `src/coding/`, `src/onboarding/`, `src/migrate/`, `src/compat/` (host provider compat) — all optional feature surfaces.

**Coupling caveat:** `orchestrator.ts` (150 KB) and `storage.ts` (305 KB) directly import wearables/meetings/okf/shared-context. Cutting those three is not a package delete — it is an edit to the two largest files in the tree.
