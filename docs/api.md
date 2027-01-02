# HTTP API

JSON over HTTP on port `8787` (default). [openapi.json](openapi.json) is the authoritative schema for every route, parameter, and response body. Errors return `{"error": {"code": "...", "message": "..."}}` with a stable `code`.

When `auth_mode = "tokens"` is enabled, every `/v1` and `/mcp` request requires `Authorization: Bearer <token>`. Service tokens with `delegate = true` may also send `Superaligned-On-Behalf-Of: <origin_token_id>` to operate within the intersection of both tokens' grants while attributing writes to the origin token.

Most read, search, query, and traversal endpoints accept two optional point-in-time filters:

- `revision` (integer): pin an exact graph commit (transaction time).
- `as_of` (RFC 3339 timestamp): filter to nodes and edges valid at that instant (valid time).

## Graphs

Superaligned supports multiple named graphs. Each graph is isolated in its own PostgreSQL schema and has its own revision counter, schema of node and edge types, and per-graph token grants (`read`, `write`, `lifecycle`, `schema-admin`, `erase`). A graph named `default` is created automatically.

| Method & Path                  | Scope          | Purpose                                                                            |
| ------------------------------ | -------------- | ---------------------------------------------------------------------------------- |
| `GET /v1/graphs`               | `admin`        | List all graphs in the catalog                                                     |
| `POST /v1/graphs`              | `graph-create` | Create a named graph with a schema binding                                         |
| `GET /v1/graphs/{graph}`       | `read`         | Inspect a graph, its schema, and `revision`                                        |
| `DELETE /v1/graphs/{graph}`    | `admin`        | Drop a graph and its PostgreSQL schema                                             |
| `GET /v1/graphs/{graph}/stats` | `read`         | Read exact live node and edge counts grouped by type                               |
| `POST /v1/graphs/{graph}/gc`   | `erase`        | Prune orphan turns, `co_occurs` edges, prefixed duplicates, and malformed memories |

`POST /v1/graphs` accepts `name` and an optional `schema` binding: `"default"`, `"none"`, `"metamodel"`, or `{"graph": "<source_graph>", "revision": <n>}` to bind to another graph's schema. `POST /v1/graphs/{graph}/gc` accepts an optional `{"dry_run": true}` body to preview cleanup counts without modifying the graph.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs \
  -H 'Content-Type: application/json' \
  -d '{"name": "backend", "schema": "default"}'

curl -fsS http://127.0.0.1:8787/v1/graphs/backend
```

## Schemas

Each graph has its own versioned schema defining node types, edge types, properties, and constraints. You can export a graph's schema at any revision and import a replacement or extension as a JSON document. No built-in type is locked: a graph can start with `schema: "none"` or replace any type in `default`.

Schemas also declare programmable memory kernel mechanisms without hardcoding domain types:

- **Composite shorthand (backward-compatible):** set `role: "composite"` on a root procedure node type (default `playbook`), `role: "composite_item"` on ordered step node types (default `step`), and edge roles `entry` (`starts_at`), `sequence` (`next`), `guard` (`guarded_by`), `dependency` (`depends_on`), and `recovery` (`on_failure`). Custom properties declared on either type are validated on writes and exposed in `customProperties`. Whenever explicit `channels`, `rules`, `lifecycle_rules`, or `signals` are omitted on a composite schema, the engine synthesizes the default playbook channel, staleness rule, dormancy rule, and `playbook.*` signals automatically.
- **Per-type extraction metadata:** set `extract_guidance` (string directive) and `upsert_by` (array of dedup/upsert property keys) on `node_types` to steer workers and agents. The engine enforces `upsert_by` on `role: "composite"` roots: an `add_node` whose normalized key values (trimmed, case-folded, whitespace-collapsed; `workspace` canonicalized) match an open node of the same type patches that node instead, keeps its signal-folded counters, resolves the op's `ref_id` to the existing id, and, when the same batch attaches an entry edge from that `ref_id`, closes the old unshared step chain so the new one replaces it. The default `playbook` type upserts by `[name, workspace]`. Set `extract: false` on a `role: "composite"` node type (or all composite root types) to keep manual storage/recall while disabling worker auto-extraction, or omit `role: "composite"` and `channels` (or bind `schema: "none"`) to disable structured channels for that graph.
- **`channels`:** declarative recall channels in four modes — `subgraph_chain` (ordered root-to-item chains), `subgraph_bag` (unordered root subgraphs), `pinned` (always-attached rules matched by `scope_fields` and `context_fields`), and `alerts` (high-priority warnings gated by `alert_prop` or `penalty_when`) — with per-channel `root_types`, `item_types`, `match_fields`, `scope_fields`, `context_fields`, `edge_groups`, `boost_prop`, `penalty_when`, `exclude_when`, `max_items`, `max_share`, and `priority`.
- **`rules`:** declarative transitive reactive propagation (`max_depth` up to `4`) triggered by `node_closed`, `node_retracted`, `node_superseded`, or `edge_added`, walking incoming edges (`walk_incoming`) and structural chains (`through`) to update matching `target_types` (honoring `skip_when`).
- **`lifecycle_rules`:** declarative consolidation passes transitioning idle nodes (`idle_days_gt`, optional `when_prop_equals` and `max_counter_prop`) by applying `set` property patches.
- **`signals`:** declarative atomic event-folding handlers keyed by event `kind` and optional `target_types`, supporting `inc`, `set`, `clear`, `ewma`, `attach_edge`, and `patch_item` operations whenever matching events are emitted. An `inc` with `per_session: true` counts once per user, session, and node: the last event counts, and what the earlier one added is taken back. `patch_item` replaces the target item property by default; setting `append: true` appends distinct non-empty string values joined with `" | "` (trimmed, deduplicated case-insensitively, keeping the newest 5 entries) and skips writing when unchanged.

| Method & Path                           | Scope          | Query params   | Purpose                                                       |
| --------------------------------------- | -------------- | -------------- | ------------------------------------------------------------- |
| `GET /v1/graphs/{graph}/schema`         | `read`         | `revision=<n>` | Export the graph's schema document                            |
| `PUT /v1/graphs/{graph}/schema`         | `schema-admin` |                | Bind or rebind a graph to a schema profile or schemaless mode |
| `POST /v1/graphs/{graph}/schema/import` | `schema-admin` |                | Import a JSON schema document                                 |

Export a graph's schema:

```bash
curl -fsS 'http://127.0.0.1:8787/v1/graphs/backend/schema'
```

Import a custom schema:

```bash
curl -fsS -X POST 'http://127.0.0.1:8787/v1/graphs/backend/schema/import' \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "backend-ops",
    "node_types": [
      {"name": "service", "description": "A deployed service"},
      {"name": "incident", "description": "A production incident"}
    ],
    "edge_types": [
      {"name": "affects", "domain": ["incident"], "range": ["service"], "weight": 0.8}
    ]
  }'
```

## Atomic apply batches

`POST /v1/graphs/{graph}/apply` (requires `write` scope) executes an ordered array of operations atomically in a single transaction, advancing the graph's `revision` by one. Operations run in order: a later `write` deduplicates against or supersedes an earlier one of the same batch, and a `write` without `created_at` gets a later time than the operation before it. Passing `idempotency_key` makes retries safe: a repeated key returns `idempotent_replay: true` with the original results, and a key that was already used with a different request body is refused with `409`, so use a new key when the content changes. Optional batch-level `session_key` and `agent` apply as defaults to every `write` operation in the batch (recording `threadId` and writer harness `agent` on written memory nodes).

A `write` whose category is `principle`, `preference`, `correction`, or `constraint`, that carries no `role:<role>` tag and is not task-scoped (`scope: "task"` or a `task:<ref>` tag), and whose content reads as a subagent role brief or a one-off task order (a role assignment such as "you are the reviewer", a rule scoped to a task, session, or run, a ticket ref, or a card worktree path) is not stored. Its result is `{"kind": "rejected", "reason": "task_brief"}` and the other operations in the batch still apply. Tag a brief that is durable for its role with `role:<role>` to store it, or mark an active one-off task instruction with `scope: "task"` and `task:<ref>` so it auto-expires after 3 days (`invalid_at = created + 3d` unless `invalid_at` is explicitly supplied).

Supported `operations` entries (`"op"` field):

| `op`                | Key fields                                                                                                                                                                                                                                   | Behavior                                                                                                                                                                                                               |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `write`             | `content`, `category`, `ref_id?`, `entity_ref?`, `subject?`, `session_key?`, `structured_attributes?`, `tags?`, `valid_at?`, `observed_at?`, `confidence?`, `workspace?`, `document_ref?`, `chunk_hash?`, `sources?`, `links?`, `condition?` | Write a memory node with optional intra-batch `ref_id` and `condition`: `"always"` (default), `"if_absent_by_hash"`, or `"supersede_by_key"` / `{"supersede_by_key": {"cause": "direct"\|"correction"\|"dependency"}}` |
| `add_node`          | `type`, `ref_id?`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                                                                                                  | Create a typed graph node. `ref_id` lets later `add_edge` ops in the same batch reference it                                                                                                                           |
| `set_node`          | `id`, `type`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                                                                                                       | Create a new version of an open node                                                                                                                                                                                   |
| `close_node`        | `id`                                                                                                                                                                                                                                         | Close an open node and its incident edges at this revision                                                                                                                                                             |
| `add_edge`          | `type`, `from`, `to`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                                                                                               | Create a typed edge between existing node IDs or intra-batch `ref_id`s                                                                                                                                                 |
| `set_edge`          | `id`, `type`, `from`, `to`, `properties?`, `valid_at?`, `invalid_at?`, `provenance?`                                                                                                                                                         | Create a new version of an open edge                                                                                                                                                                                   |
| `close_edge`        | `id`                                                                                                                                                                                                                                         | Close an open edge at this revision                                                                                                                                                                                    |
| `retract`           | `target_id`, `cause?`, `reason?`, `session_key?`, `trigger?`                                                                                                                                                                                 | Retract a node (`cause`: `"direct"`, `"correction"`, or `"dependency"`)                                                                                                                                                |
| `add_links`         | `target_id`, `links`                                                                                                                                                                                                                         | Append typed links (`supports`, `contradicts`, `elaborates`, `corrects`, `relation`) to a node                                                                                                                         |
| `update_attributes` | `target_id`, `patch`                                                                                                                                                                                                                         | Merge keys into `structured_attributes` (`null` removes a key)                                                                                                                                                         |

### Replacing a changed fact

A `write` with the `supersede_by_key` condition retires every older open memory in the graph that has all of these in common with it:

- the same `entity_ref`, ignoring case and surrounding spaces;
- exactly the same set of `structured_attributes` keys, in any order and whatever the values;
- the same `workspace`, where `project:orbit` and `orbit` are equal. A memory without a workspace matches only a write without one;
- the same `space:` tags. A memory without one matches only a write without one. The desktop app marks the memories of a space with `space:<id>`;
- no conflicting `subject` or `scope`. Two different values block the match; a missing one does not.

A write never retires a memory of higher standing. A `candidate` or `dormant` write leaves active memories open, an `inferred` write leaves explicit ones open, and a task-scoped write, which expires, retires nothing. Both memories then stay open and `superseded_ids` omits the kept one.

`category` does not limit the match. Only memories with a strictly earlier `valid_at` are retired, so an older fact that arrives late, or one with an equal `valid_at`, retires nothing. Already closed memories are left as they are. Retired ids are returned in `superseded_ids`, and each retired memory gets `supersededBy`, `supersessionCause` and an `invalid_at` equal to the new `valid_at`, so a read with an earlier `as_of` still returns it.

The other conditions never retire a memory because its value changed: `always` and `if_absent_by_hash` keep both facts. They retire an older memory only when its entity, attribute keys and values and its `space:` tags are all identical, and that match does not look at the workspace.

Consolidation merges and links memories only when their `space:` tags are the same, and a merged memory keeps those tags and no others. It is pinned when one of the memories it replaces was pinned. Consolidation links a later value to the older one as `contradicts`, without retiring either, in two cases:

- the attribute was declared to hold one value: any earlier `supersede_by_key` write, unless inferred or task-scoped, declares this for its entity, workspace, `space:` tags and attribute keys, and is stored with `singleValue: true`;
- the newer memory names the old value and says it ended, as in "Atlas no longer uses yarn".

Recall returns the newer of two linked memories, unless only the newer one is inferred. In every other case both stay visible, because a changed value and an additional value look the same. An older fact that is written later counts as history, not as a change.

Use `supersede_by_key` only for attributes with one current value, such as `job_queue`. For an attribute that holds several values, such as `member`, add a value with a plain `write`, replace one by passing its memory id in `supersedes`, and remove one with `retract`.

A `write` whose text already is a current memory with the same `space:` tags stores nothing new and returns `deduplicated` with its `kept_id`. Memories named in `supersedes` are then replaced by that memory, and `superseded_ids` lists them. The same text in another space, or in none, is a memory of its own.

A correction of one memory (`supersedes` with one id and `supersession_cause: "correction"`) that has neither `entity_ref` nor `workspace` takes both from the memory it replaces, unless its `scope` is `user` or `org`. Without a `scope` of its own it also keeps a `user` or `org` scope of that memory.

A correction of one memory keeps the `space:` tags of the old memory, unless its own `tags` name a space. It takes over no other tags and no expiry.

If a memory named in `supersedes` was already replaced, its newest version is retired. The search follows only versions with the `space:` tags of the named memory or of the new one and stops at the first version with others, which stays as it is.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/backend/apply \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotency_key": "backend-init-1",
    "operations": [
      {
        "op": "add_node",
        "ref_id": "svc-api",
        "type": "service",
        "properties": {"name": "billing-api", "owner": "platform"}
      },
      {
        "op": "add_node",
        "ref_id": "inc-42",
        "type": "incident",
        "properties": {"title": "Redis OOM on retry queue", "severity": "p1"}
      },
      {
        "op": "add_edge",
        "type": "affects",
        "from": "inc-42",
        "to": "svc-api"
      },
      {
        "op": "write",
        "content": "Background job queues run on PostgreSQL 18 instead of Redis.",
        "category": "decision",
        "entity_ref": "project:backend",
        "structured_attributes": {"job_queue": "postgresql"},
        "condition": {"supersede_by_key": {"cause": "direct"}},
        "sources": [{"kind": "slack", "url": "https://example.test/p17", "quote": "move job queue off Redis"}]
      }
    ]
  }'
```

## Reading and erasing nodes and edges

| Method & Path                          | Scope   | Query params                                       | Purpose                                               |
| -------------------------------------- | ------- | -------------------------------------------------- | ----------------------------------------------------- |
| `GET /v1/graphs/{graph}/nodes`         | `read`  | `type`, `limit`, `revision`, `as_of`               | List nodes in a graph                                 |
| `GET /v1/graphs/{graph}/nodes/{id}`    | `read`  | `revision`, `as_of`                                | Read a single node                                    |
| `DELETE /v1/graphs/{graph}/nodes/{id}` | `erase` | None                                               | Hard-erase a node, all its versions, and derived rows |
| `GET /v1/graphs/{graph}/edges`         | `read`  | `type`, `from`, `to`, `limit`, `revision`, `as_of` | List edges in a graph                                 |
| `GET /v1/graphs/{graph}/edges/{id}`    | `read`  | `revision`, `as_of`                                | Read a single edge                                    |

`DELETE /v1/graphs/{graph}/nodes/{id}` is the hard-erase primitive: unlike `close_node` or `retract` (which preserve bitemporal history), `DELETE` permanently removes the node and all of its versions.

## Retrieval primitives

Every retrieval route is graph-scoped and supports `revision` and `as_of` (and `timeout_ms` on search/query routes).

### Lexical search

`POST /v1/graphs/{graph}/search/lexical` searches node text with BM25 full-text ranking.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/backend/search/lexical \
  -H 'Content-Type: application/json' \
  -d '{"text": "PostgreSQL job queue", "limit": 10}'
```

### Structured node query

`POST /v1/graphs/{graph}/query` filters nodes by `type` and property predicates in `where`, with `order_by`, `order` (`"asc"` or `"desc"`), and `limit`.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/backend/query \
  -H 'Content-Type: application/json' \
  -d '{"type": "service", "where": {"owner": "platform"}, "order_by": "name", "order": "asc", "limit": 20}'
```

### Traversal

- `POST /v1/graphs/{graph}/traverse`: Best-first neighborhood traversal from `seeds` (array of node IDs or `{"id": "...", "score": 1.0}`), with `edge_types`, `edge_weights`, `direction` (`"outgoing"`, `"incoming"`, `"both"`), `max_hops`, `beam_width`, `min_score`, `hop_decay`, `max_nodes`, `max_edges`.

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/graphs/backend/traverse \
  -H 'Content-Type: application/json' \
  -d '{"seeds": ["node_1"], "edge_types": ["affects"], "direction": "both", "max_hops": 2, "beam_width": 20}'
```

### Prompt-ready recall

`POST /v1/recalls` (default graph) and `POST /v1/graphs/{graph}/recalls` (named graph) pack relevant context under a token budget into Markdown (`context`) ready for a prompt. Supported request options include `workspace`, `strictWorkspace` (defaults to `true`; enforces hard workspace scoping while keeping global memories, or `false` for soft same-workspace ranking boost), `minRelevance` (minimum relevance threshold in `[0, 1]`, defaults to `0.42`; `0` disables threshold filtering; a question word that no memory contains lowers the relevance of a memory with all the other words only by that word's share, if those are most of the question), `includeArchived` (defaults to `false`; includes retired memories, dormant memories, and `archived: true` flags while keeping administratively removed records excluded), `includeCandidates` (defaults to `false`; includes uncorroborated inferred candidate memories), `excludeSameSession` (defaults to `false`; with `sessionKey`, drops memories whose `threadId` or a `sources[].sessionKey` equals it, listed in the response as `sameSessionIds` and in a whole `trace.dropped` as `same_session`), `includeSource` (packs cited `source` nodes and same-session neighbors), `includeContext` (defaults to `true`; set `false` with `withMemories: true` to return structured memories only), `includePlaybooks` (defaults to `true` when the graph schema declares `role: "composite"`; set `false` to skip attaching matched playbooks for a call), `channels` (optional array of declared schema channel names to evaluate for this recall), `contextTags` (optional key-value map such as `{"surface": "ui"}` matched against channel `context_fields`), `agent` (optional harness identifier recorded for cross-harness reuse attribution), `agentId` (optional caller role/agent identifier matched case-insensitively against `role:<role>` tags; an optional leading `role:` prefix is ignored), `limit`, `maxHops`, `asOf`, `budgetTokens`, `withMemories`, `trace`, and `fullTrace`. With `withMemories: true` and `includeContext: false`, `trace` holds only `selected` and the `dropped` entries whose reason is `below_relevance_threshold`; `fullTrace: true` returns the whole trace. `queryWords` is the number of distinct meaningful words in the prompt. Entries in `selected` carry `matchedWords`, the number of distinct meaningful question words the memory shares; it is left out when embeddings ranked the results or the question names an entity linked to the memory. Memories with `scope: "task"` are strictly isolated to their originating `threadId` or `sources[].sessionKey` and are never returned when `sessionKey` is absent or does not match. Memories tagged `role:<role>` are only returned when `agentId` matches (case-insensitively). Responses include `telemetry` (`tokensInjected`, `filteredByThreshold`, `filteredByWorkspace`, `filteredByArchived`, `filteredByBudget`, `filteredBySimilarity`, `vectorUsed`, `vectorDegraded`), optional `playbookIds` when matched composite procedures were attached, `memories` when `withMemories` is set (each with `id`, `content`, and when present `category`, `entityRef`, `workspace`, `scope`, `threadId`, `sourceSessions`, `agent`, `tags`, `relations`, `codePaths`, `codeSymbols`, and `pinned`), and resolved `settings`. A question that matches the words of a replaced memory returns the version that is current at `asOf` (now by default), never the replaced text; an erased memory no longer leads to its replacement. From a shell: `superaligned recall "<prompt>" --trace` ([agents.md](agents.md#from-the-command-line)).

```bash
curl -fsS -X POST http://127.0.0.1:8787/v1/recalls \
  -H 'Content-Type: application/json' \
  -d '{"prompt": "How do we deploy services?", "workspace": "backend", "agent": "cursor", "strictWorkspace": true, "includePlaybooks": true, "minRelevance": 0.42, "maxHops": 2, "trace": true}'
```

## Events, channels, playbooks, and reuse

The programmable kernel exposes an immutable event log with atomic signal folding alongside structured channel inspection, living playbooks, and cross-harness reuse tracking.

| Method & Path                                            | Scope   | Query / Body                                                                                                                          | Purpose                                                                                       |
| -------------------------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `POST /v1/graphs/{graph}/events`                         | `write` | `kind`, `targets?`, `targetId?`, `itemId?`, `agent?`, `sessionKey?`, `workspace?`, `payload?`                                         | Append a durable graph event and atomically fold matching schema `signals` onto targets       |
| `GET /v1/graphs/{graph}/events`                          | `read`  | `after`, `since` (ISO-8601 time), `kind` (comma-separated), `workspace`, `target`, `limit` (`1..200`)                                 | Stream durable graph events ordered by `id` with a resumable `nextCursor`                     |
| `GET /v1/internal/graphs/{graph}/structures`             | `read`  | `channel`, `workspace`, `q`, `limit` (`1..200`)                                                                                       | List assembled structures grouped by declared schema channel (`subgraph_chain`, `pinned`…)    |
| `GET /v1/internal/graphs/{graph}/playbooks`              | `read`  | `workspace`, `lifecycle` (`active\|stale\|dormant\|all`), `q`, `limit`                                                                | List assembled composite playbooks, steps, guards, dependencies, and summary                  |
| `GET /v1/internal/graphs/{graph}/playbooks/duplicates`   | `read`  | `threshold` (`(0, 1]`, default `0.5`)                                                                                                 | Group likely duplicate playbooks by name and intent token Jaccard similarity                  |
| `POST /v1/internal/graphs/{graph}/playbooks/{id}/merge`  | `write` | `duplicateId`                                                                                                                         | Merge a duplicate's counters, agents, and links into `{id}`, then close it and its steps      |
| `POST /v1/internal/graphs/{graph}/playbooks/{id}/report` | `write` | `outcome` (`succeeded\|failed\|recovered\|stale\|dormant`), `agent?`, `sessionKey?`, `failedStepId?`, `note?`, `guard?`, `markStale?` | Record execution outcome, heal `stale`, attach guard/recovery (`recovered` keeps `active`)    |
| `DELETE /v1/internal/graphs/{graph}/playbooks/{id}`      | `write` | None                                                                                                                                  | Close a playbook and any unshared steps owned exclusively by it                               |
| `GET /v1/internal/graphs/{graph}/reuse`                  | `read`  | `days` (`1..90`), `workspace`, `limit` (`1..100`)                                                                                     | Summarize recall and injection totals, per-agent activity, cross-harness flows, and transfers |

Consolidation joins playbooks that are the same in name, intent, workspace, state and every step, as the `merge` route does, and counts them in `playbooksMerged`. Unlike that route it also moves the links of the steps, so links to a joined playbook and its steps then point to the ones that are kept. Playbooks that are only alike stay in `playbooks/duplicates` until someone merges them.

The MCP server exposes `emit_event` (`write` scope; `kind`, optional `graph`, `targets`, `target_id`, `item_id`, `agent`, `session_key`, `workspace`, `payload`) for any schema-declared signal, and `playbook_report` (`write` scope; `id`, `outcome` in `succeeded|failed|recovered|stale|dormant`, optional `graph`, `agent`, `session_key`, `failed_step_id`, `note`, `guard_content`, `recovery`, `mark_stale`). A report stores `session_key` on its `playbook.<outcome>` event so outcomes join to the session that received the playbook; without it the event uses `playbook:<id>`. When `session_key` is sent, a session counts one outcome per playbook, and a later different outcome replaces the earlier one. Reporting `recovery` on `failed` or `recovered` appends to the step's `on_failure` guidance (joined with `" | "`, deduplicated case-insensitively, keeping the newest 5 entries) rather than overwriting earlier guidance; to edit step guidance directly without recording an execution outcome or changing counters, use `update` on the step node.

Every recall stores its `telemetry` (including `filteredByRatioGate`, the playbook channel candidates cut by the second-slot score ratio) on its `recall_events` row. The worker reports what actually reached the agent as `memory.injected` events: `sessionKey`, `agent`, `workspace`, `targets`, and a payload with `hookEvent`, `tokensInjected`, `items` (`id`, `kind` in `memory|playbook|curator`, `tokens`), and `dropped` (`kind`, `reason` in `budget|size|dedup|workspace|same_session|role|relevance|stale`, `count`, `ids`). At session end, when `usefulness_signal` is enabled, the worker emits one `memory.usefulness` event for non-holdout sessions with injections: `sessionKey`, `agent`, `workspace`, `targets` (the judged item ids), and a payload with `items` (`id`, `kind`, `verdict` in `used|unused|misleading`, `signal` in `tool_path|quote|correct|null`) and counts (`used`, `unused`, `misleading`). External judges or direct matchers may also emit `memory.used` events with `targets` and `payload: { "verdict": "used" | "unused" | "misleading" }` (unknown verdicts return `400`). Non-holdout `memory.injected` events increment each target memory's `delivered` counter, while `memory.usefulness` (per `items[]`) and `memory.used` (per `targets`) increment `judged` plus `used` or `misleading` according to the verdict. Non-zero counters are exposed under `usage: { delivered, judged, used, misleading }` in memory frontmatter and `GET /v1/graphs/{graph}/nodes/{id}` `properties.usage` (omitted when all counts are zero). During recall ranking, unpinned memories with `usage.judged >= 5` and `usage.used == 0` have their boost multiplied by `0.6`; pinned memories (`pinned: true`), memories without usage data, and memories with at least one recorded use are unaffected. Events with `holdout: true` record what a worker holdout session would have received and are left out of the reuse summary and `delivered` counters. The reuse summary keeps the selected counts (`recalls`, `memoriesDelivered`, `playbookRecalls`) and adds delivered counts from those events: `injections`, `memoriesInjected`, `playbooksInjected`, `curatedInjected`, `inSessionRepeatRate` (share of injected items already injected earlier in the same session), and `tokensInjectedP50`/`tokensInjectedP95` per injection. `injectionQuality` scores those injected items per session (`bySession`, capped by `limit`), per harness (`byHarness`), and in `totals`: `items`, `echo` (items whose memory was written in the same session, matched on its `threadId` or `sessionKey`), `late` (`principle`, `preference`, or `correction` items injected on `PostToolUse`), `used`, `judged` (total items with a `memory.usefulness` verdict), `misleading` (items corrected, retracted, or forgotten in the same session), `utilization` (`used / judged`), `age` buckets from the memory's `created` to the injection (`under1h`, `under1d`, `under7d`, `under30d`, `older`, `unknown`), and `kinds` (the memory category, `playbook`, or `curated`). Curated items resolve through their source memories. Live memories flagged `misleading >= 3` appear under `retractionCandidates` (`id`, `contentPreview`, `delivered`, `judged`, `used`, `misleading`, optional `workspace`) for manual review in `superaligned playbook stats`; listing candidates never retracts or closes nodes automatically.

`session.usage` events are listed only to the account that recorded them; every other kind is listed to anyone with `read` on the graph.

From the CLI, emit and stream events with `superaligned events`, and see and manage playbooks with `superaligned playbook`:

```bash
superaligned events emit playbook.recovered --target pb_1 --item step_2 --agent claude-code \
  --payload '{"guard_content":"Always ad-hoc codesign after install","recovery":"codesign --force --sign - ~/.local/bin/superaligned*"}'
superaligned events list --after 0 --kind playbook.succeeded,playbook.recovered --limit 50
superaligned playbook list --project billing
superaligned playbook show pb_1 --agent-format
superaligned playbook worked pb_1 --agent claude-code
superaligned playbook outdated pb_1 "Migrated to PostgreSQL 19"
superaligned playbook delete pb_1
superaligned tidy --dry-run
superaligned tidy --merge pb_1 pb_2
superaligned playbook stats --days 14 --project billing
```

## Extraction helpers and operations

Extractors such as [superaligned-worker](worker.md) use only the generic graph API. In one `/v1/graphs/{graph}/apply` batch the worker adds a `turn` node, writes its memories with a `ref_id`, and links each memory to the turn with a `source` edge. Alias decisions are `alias` nodes (`from`, `to`, `verdict`, `at`). A write that deduplicates counts a recurrence. Recall with `includeSource` packs the nodes the selected memories reach over `source` edges, with their same-session neighbours.

- **Operational**: `GET /v1/health` (plus unauthenticated `/healthz` and `/readyz`).
