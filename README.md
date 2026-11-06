<p align="center">
  <img src="design/brand/logo/svg/memory-glyph-black.svg" alt="memory by superaligned mark" width="160">
</p>

<p align="center">
  <a href="https://github.com/superaligned-to/memory/actions/workflows/ci.yml"><img src="https://github.com/superaligned-to/memory/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0a0a0a.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/engine-Rust-0a0a0a.svg" alt="Rust engine">
</p>

<h1 align="center">The fast, deterministic memory graph for your agents.</h1>

<p align="center"><strong>Your agents remember, without asking.</strong></p>

memory by superaligned finds the memories that matter for the task, follows the links between
them, packs them into your token budget and injects them before the agent
answers. Knowledge carries across agents and sessions.

No memory-tool calls. No "remember to remember" prompts. Your agents get on with
the work.

It holds what a chat history cannot: past decisions, the reasons behind them,
exceptions, and the company knowledge nobody wrote down. Including the stuff you
wouldn't know to ask it to look up.

**Yours, with no catch.** One native binary that runs its own private
PostgreSQL, or SQLite, or plain files if you prefer. The store stays on your
machine, and `memory export --format markdown --out <dir>` writes your
memories out as plain markdown files whenever you want them. The OSS edition has
no telemetry; EE is a separate hosted edition. Both repositories are MIT.

[Install](#install) · [Harnesses](#harnesses) · [How it works](#how-it-works) · [Storage](#storage) · [Setup guide](docs/setup.md)

> **Are you an AI agent?** Read the [setup guide](docs/setup.md), then run
> `memory install <harness>` for the harness you run in.

<!-- SLOT stars-badge: live GitHub stars badge in the badge row once the repo is public -->

## See it work

Video walkthroughs are not recorded yet. Here is the graph viewer on a small
synthetic store ([how it was made](docs/media/README.md)):

<p align="center">
  <img src="docs/media/ui-graph.png" alt="The memory graph viewer showing synthetic memories, entities and edges" width="100%">
</p>

## Install

The OSS repository is currently private and has no tagged binary release. Build
from a private checkout using the source instructions below. After building,
run:

```bash
memory init
```

`memory init` creates `memory.json`, chooses where memories live, configures
inference, and prints the install command for each agent you want wired up.

Wire up your harness, confirm it works, then start the server:

```bash
memory install claude-code
memory doctor
memory serve
```

`memory serve` hosts the graph viewer when it finds a built UI bundle.

The OSS server is for local use. To configure a client for a secured remote
service, see the [remote setup guide](docs/setup.md#connect-to-a-secured-remote-service).

## The graph viewer

`memory serve --ui-dir <bundle>` hosts the graph viewer at `/graph` on the same
origin as the API and MCP endpoint. The OSS viewer is a simple 3D graph for
rotation, zoom, selection and basic inspection. It does not include the EE
dashboard's 2D graph, recall exploration or dashboard features.

Administration, ingestion, maintenance and memory mutations use the API or CLI.
There is no bulk delete in the browser: `memory purge` is the explicit,
confirmed path, and it reports what it removed.

The OSS repository is currently private and has no tagged binary release.

<details>
<summary>Build from source</summary>

You need the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it
on first use):

```bash
git clone git@github.com:superaligned-to/memory.git
cd memory
cargo build --release --locked -p memory-cli
export PATH="$PWD/target/release:$PATH"
memory init
memory install claude-code
memory doctor
memory serve
```

To host the UI, build it with Node 22.12 or newer and pnpm 10.30.3 (`pnpm
install --frozen-lockfile && pnpm --filter memory-ui build`), then pass
`--ui-dir apps/ui/dist` to `serve` or set `MEMORY_UI_DIR`.
</details>

## What it does

Five things a chat history cannot do.

**Agents start informed.** A new session opens with the decisions, exceptions and context that earlier sessions and other agents recorded. Nothing to type first.

**Nobody orchestrates retrieval.** Supported integrations request context at their native injection point and report original user turns. Cursor supplies initial workspace context rather than fresh context before every prompt. The model never has to call a "remember" tool.

**Recall follows the links.** Related memories surface even when the prompt never names them, and the best matches are packed whole into your token budget.

**Same question, same answer.** The read path makes no model call, and reading never changes the ranking. A write changes the store, so recall can change after one. Corrections close a fact's validity window instead of erasing it, so the old answer is still there for an as-of query.

**One memory, many agents.** Every memory belongs to a configured namespace, and exports as a markdown file. The graph viewer shows how they connect.

## Harnesses

Thirteen harness targets have automatic integrations in the Rust CLI. Existing
ACLP adapters and the new native hooks share the same provider; OpenClaw uses a
memory plugin. Install the target for the host you actually run:

| Harness | Install | How it connects |
|---|---|---|
| Claude Code | `memory install claude-code` | Hook adapter, plus the MCP server |
| Codex | `memory install codex` | Hook adapter |
| OpenCode | `memory install opencode` | Plugin |
| OpenClaw | `memory install openclaw` | Memory plugin |
| Hermes | `memory install hermes` | Plugin in `$HERMES_HOME` |
| OMP | `memory install omp` | Native extension; per-submission context |
| Cursor | `memory install cursor` | Local desktop hooks; initial workspace context only |
| Gemini CLI | `memory install gemini-cli` | Native hooks |
| GitHub Copilot CLI | `memory install copilot-cli` | Native prompt-transformation hooks |
| Kiro CLI V3 | `memory install kiro-cli` | Current V3 command hooks |
| Amp | `memory install amp` | Native plugin |
| Cline CLI/SDK | `memory install cline-cli` | AgentPlugin; not the editor extension |
| Devin CLI/Local | `memory install devin-cli` | Local lifecycle hooks |

`memory doctor` checks what `install` wrote. What each harness captures, and
the exact files `install` writes, are in the
[setup guide](docs/setup.md#how-harnesses-reach-memory). New native observers
capture original user prompts and selected safe mutation paths/operation
metadata, never raw tool results, code, diffs or shell commands. Retained
adapters have their own capture policies, documented there.

The eight new targets require the compiled Rust CLI, not an additional Node
runtime. Thin OMP, Amp and Cline plugins use their hosts' embedded JavaScript
runtime. A frozen Node CLI entry can forward whole commands with
`MEMORY_BIN=/absolute/path/to/memory`; it does not implement native hooks.

Any other MCP client can read and write memory by hand (search, get, list,
recall, write, forget and more). MCP tools never inject into a prompt and never
capture a turn.

## How it works

This is one Claude Code turn. Native integrations use the compiled
`memory hook <harness> <event>` host to reach the same ACLP provider and MCP
server, with each host's injection and lifecycle limitations.

```mermaid
sequenceDiagram
    autonumber
    participant H as Claude Code
    participant A as ACLP host adapter
    participant B as memory aclp serve
    participant S as memory server

    H->>A: UserPromptSubmit hook (the prompt)
    A->>B: context/resolve over stdio
    B->>S: recall_run (prompt, session, project)
    S-->>B: ranked pack and memory ids
    B->>S: memory_get_many (ids)
    S-->>B: memories
    B-->>A: context items within the token budget
    A-->>H: context block, injected before the model runs
    A->>B: message.received event
    B->>S: turn_observe
    H->>A: PostToolUse hook
    A->>B: tool.completed event
    B->>S: turn_observe (edits or tool summaries)
    Note over S: extraction, embedding and graph links run after the turn
```

1. **Recall.** The server merges text search, embedding search and graph traversal, weighs namespace and time, and packs the best matches whole into a fixed token budget. Connected memories surface even when the prompt never names them.
2. **Observe.** Each turn goes to extraction, which keeps what should still matter later, screens credentials and drops duplicates. Memories are stored as markdown and linked through the entities they share.
3. **Correct.** A new fact about the same thing closes the old fact's validity window instead of erasing it.
4. **Curate.** A scheduled janitor archives stale memories and proposes rule changes.

Capture notifications are bounded and best effort, not durable acknowledgements.
Server-committed pending buffers persist, but there is no durable client offline
outbox, restart-wide pending replay or replay of missed request-time injection.
A known threshold rollback gap can lose the triggering new turn on provider
failure; memory formation is not lossless.

## Fast and deterministic

- **Same store, same prompt, same recall.** By default the read path has no generative model call, and reading never changes the ranking. Checked with 100 identical requests per query at 1,000 and 10,000 memories, and across restarts ([report](docs/perf/2026-10-19-readme-benchmarks.md)). A write, or a janitor run, changes the store, so recall can change after one.
- **Fast on a real store.** Replaying 631 prompts against a real 26,539-memory store, recall p95 is 84 ms (it was 8.9 s before recall cached its indexes), and no recall exceeds the 8 s hook timeout (39 did before). Results are byte-identical with and without the cache.
- **Every recall is journaled** with the ids it served, so you can see exactly what an agent was given.
- **Facts stay true.** Current recall returns the latest answer; an as-of query returns what was true then.

An experimental relevance pass can ask a configured decision model to filter
the pack before injection. It is off unless `MEMORY_RECALL_RERANK` is set, it
falls back to the deterministic pack on any error, and it has no published
results.

## Storage

| Driver | `storageDriver` | Where the data is |
|---|---|---|
| Managed PostgreSQL (default) | `postgres-embedded` | A cluster memory runs under `~/.memory/postgres`, on a Unix socket only you can open |
| Your PostgreSQL | `postgres` plus `databaseUrl` | The database you name; vectors use pgvector when it is available |
| SQLite | `sqlite` | One file, vectors included |
| Plain files | `filesystem` | Markdown and JSONL in one directory |

`memory postgres install` downloads the pinned PostgreSQL and checks its
sha256; `memory postgres status` and `memory postgres upgrade` manage it.
`memory migrate-store --to <driver>` copies everything to another driver,
verifies counts and digests, and switches the config only when they match. The
source is never changed. See [Storage](docs/setup.md#storage) and
[Moving between stores](docs/setup.md#moving-between-stores).

## Your data

- **No telemetry.** No analytics SDK ships with the service.
- **What leaves.** Prompt text goes to the model and embedding endpoints you configure, and nowhere else. Point them at a local endpoint if prompts must stay on your machine.
- **Deletion.** Forgetting hides a record at once. Purging permanently deletes only archived or forgotten records past a retention floor, and only after a person confirms. No MCP tool can purge.
- **Export.** `memory export` streams memories and journals as JSONL; `memory export --format markdown --out <dir>` writes the memories as markdown files.
- **Access.** Local loopback access needs no login or token. For a secured remote service, the CLI can authenticate as a client with OAuth device authorization or pass through a Bearer token supplied by an ACLP host ([remote setup](docs/setup.md#connect-to-a-secured-remote-service)).

Report security problems through the private process in [SECURITY.md](SECURITY.md).

## Limits

- Pre-1.0. Interfaces may change, with a migration path for stored memory.
- The OSS server is for local use; remote client connections are to services already secured by their operator.
- The Claude Code and Codex hook adapter is a small Node script, so those harnesses need Node.
- Without an embedding endpoint, recall falls back to text search and marks results degraded.
- No published measure of recall quality yet. The latency number above is from one store.
- The janitor curates memory on its own by default. Set it to propose-only (`memory janitor --posture propose`) before it touches a namespace you care about.

<!-- SLOT comparison: short FAQ or essay link on deterministic versus LLM-managed memory -->
<!-- SLOT launch-article: link to the launch article -->
<!-- SLOT community: Discussions or Discord link, star-history chart, used-by logos -->

## More docs

- [Documentation index](docs/README.md): every current guide, report and runbook.
- [Setup guide](docs/setup.md): local setup, secured remote-client authentication, harness details and storage.
- [Architecture](ARCHITECTURE.md): crate boundaries, the storage port, the read path.
- [Contributing](CONTRIBUTING.md): toolchain pins, the gate, commit and PR rules, published budgets.
- [Changelog](CHANGELOG.md): unreleased changes and current known limits.

## License

memory by superaligned is available under the [MIT License](LICENSE).
