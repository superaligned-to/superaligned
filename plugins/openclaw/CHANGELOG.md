# Changelog

All notable changes to Superaligned. Generated from conventional commits with `git cliff -o CHANGELOG.md`.

## [openclaw-plugin-v0.3.6] - 2026-12-30

### Bug fixes

- **openclaw:** Request the full trace in the recall tool so detailed trace fields remain available
- **cloud:** Recognize both `platform.superaligned.to` and `app.superaligned.to` as the same Personal Cloud when reading and refreshing `superaligned login` sessions (#165)

### Changes

- **sdk:** Requires `@superaligned/sdk` 0.6.0

## [openclaw-plugin-v0.3.5] - 2026-12-24

### Changes

- **openclaw:** Without a `token`, requests to Personal Cloud use the `superaligned login` session and refresh it before it expires or after a 401
- **openclaw:** The package states the oldest OpenClaw version it works with (2026.6.11), and the README says that newer versions ask for consent during the install

## [openclaw-plugin-v0.3.4] - 2026-12-13

### Security

- **openclaw:** `superaligned-memory` tags inside recalled content are neutralized, so a stored memory can no longer close the memory block and inject prompt text (#59)

### Bug fixes

- **openclaw:** `agent_end` and `llm_output` send only the last user and assistant messages, so long sessions are no longer rejected by the worker's 1 MiB hook limit (#61)
- **sdk:** A recalled memory larger than the context budget is skipped instead of dropping every item after it (#58; needs `@superaligned/sdk` 0.5.1)

## [openclaw-plugin-v0.3.3] - 2026-12-13

### Security

- **openclaw:** In an isolated group session, `add_node` operations get the group workspace, so a group chat can no longer create nodes outside its workspace (#43)

## [openclaw-plugin-v0.3.2] - 2026-12-13

### Security

- **openclaw:** In an isolated group session, `superaligned_apply` checks every node and edge an operation references against the group workspace and rejects the whole batch if any is outside it. Before, a group chat could retract or edit direct-message memories by id (#41)

### Changes

- Requires `@superaligned/sdk` 0.5.0, which sends the `Superaligned-On-Behalf-Of` header that 0.6 servers read (#34)

## [openclaw-plugin-v0.3.1] - 2026-12-12

### Fixes

- **openclaw:** Document installing from npm (`openclaw plugins install npm:@superaligned/openclaw --pin --force`; the plugin is not on ClawHub), use the `allowPromptModification` hook key that OpenClaw accepts, and note that restricted tool profiles need `superaligned` in `tools.alsoAllow` (#20)

## [openclaw-plugin-v0.3.0] - 2026-12-11

### Fixes

- Align openclaw plugin contracts and resolve engine, worker, cli, and sdk bugs
- **openclaw:** Enforce group isolation across search, traverse, and aclp-hooks

### Refactors

- Remove recall abstain concept and BM25 floor

### Chores

- Prune dead code, unused deps, and stale docs (#14)
- **worker:** Prune dead code, duplicate helpers, and obsolete tests
- **cleanup:** Remove dead code, obsolete shims, and vacuous tests

## [openclaw-plugin-v0.2.0] - 2026-12-07

### Features

- **openclaw:** Make recall abstention configurable in the plugin
- **openclaw:** Add an eval script for picking a recall abstain floor

### Chores

- **release:** @superaligned/sdk 0.2.1, @superaligned/openclaw 0.2.0

## [openclaw-plugin-v0.1.1] - 2026-12-06

### Features

- **plugins:** Add openclaw plugin, hermes memory provider, and agent skills
- **harnesses:** Fix capture, cwd routing, and tests across all 27 harnesses
- **cli:** Add graph stats endpoint/cli, live-loop recall framing, and concise setup prompt
- **recall:** Add ontology-aware recall, indexed lookups, cached search, and pagination

### Fixes

- **openclaw:** Return a core-shaped MemoryFlushPlan from flushPlanResolver

### Chores

- **release:** Prepare @superaligned/openclaw 0.1.1
