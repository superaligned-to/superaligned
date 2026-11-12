<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="BFM: Blazingly Fast Memory for any agent" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>Continuous memory for any agent.</b><br>
  Tell it your preferences, decisions, facts and past issues once. Never again.<br>
  Blazingly fast. Deterministic. Context injected before every prompt.
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> ·
  <a href="#without-and-with-bfm">Demo</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#philosophy">Philosophy</a> ·
  <a href="#aclp">ACLP</a> ·
  <a href="#agents">Agents</a>
  <br>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-pinned-orange.svg">
</p>

<p align="center">
  <sub>Works with</sub><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logos/works-with-dark.svg">
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, OMP, Cursor, Gemini CLI, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture>
  <br>
  <sub>and any MCP client, and anything that can send an HTTP request.</sub>
</p>

## Benchmarks

| System                                                      | LoCoMo   | Context tokens |
| ----------------------------------------------------------- | -------- | -------------- |
| **BFM, 16k budget**                                         | **84.4** | 15,997         |
| [Cognee](https://github.com/topoteretes/cognee)             | 83.5     | 32,532         |
| [Hindsight](https://github.com/vectorize-io/hindsight)      | 82.0     | 24,683         |
| **BFM, 4k budget (default)**                                | **81.2** | 3,997          |
| [LCM-X](https://github.com/electricsheephq/lcm-x)           | 78.8     | 1,659          |
| **BFM, 2k budget**                                          | **77.7** | 1,996          |
| [Mem0](https://github.com/mem0ai/mem0)                      | 77.7     | 17,395         |
| [mem9](https://github.com/mem9-ai/mem9)                     | 73.6     | 1,597          |
| [supermemory](https://github.com/supermemoryai/supermemory) | 73.5     | 15,238         |
| **BFM, 1k budget**                                          | **71.9** | 994            |
| [Zep / Graphiti](https://github.com/getzep/graphiti)        | 63.8     | 1,862          |
| [Memori](https://github.com/MemoriLabs/Memori)              | 41.3     | 8,139          |

Competitor scores are from [OmniMemEval](https://github.com/MemTensor/OmniMemEval). Ours use the same models with our own answer prompt, one run each, so gaps under about 3 points are noise. Runner and results: [`bfm-bench`](https://github.com/superaligned-to/bfm-bench).

### Recall speed by store size

| Memories | p50 ms | p95 ms |
| -------- | ------ | ------ |
| 1,000    | 31.6   | 59.8   |
| 10,000   | 41.3   | 68.9   |

Keyword recall, synthetic engineering notes, SQLite, `POST /v1/recalls` at the default 4,000-token budget, Apple M4 with 16 GB. Larger sizes (up to 1M) are in progress.

<p align="center">
  <img alt="The BFM dashboard: a 3D galaxy of memories lighting up as recalls run" src="assets/demo.gif" width="100%">
</p>

## Why BFM

- **Deterministic, no model at recall.** Search, a graph walk and a token-budgeted pack: same store, same prompt, same context. Fast and cheap.
- **Injected, not requested.** Hooks add context before each prompt, so your agent never has to remember to look.
- **Source turns.** Each memory keeps the words it came from, and recall returns them.
- **Real dates.** The day it happened, not the day it was mentioned, plus `asOf` for facts that changed.
- **Knows when it knows nothing.** An unrelated prompt gets an empty context.
- **Yours.** Loopback, Postgres or SQLite, MIT licensed.

## Without and with BFM

A fresh Claude Code session on a team's memory: a fictional company, 30,000 memories of generated data. The lines BFM injects are real output; the agent's replies are written as examples.

Without BFM:

```text
$ claude
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Claude: I don't have context on your queue design. Redis with BullMQ gives you retries
and backoff out of the box. Want me to set it up?

> Should I mock the database in my new integration tests?

Claude: Yes, mocking the database keeps tests fast. I'll add a mock layer.
```

With BFM:

```text
$ claude
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

BFM adds, before the model runs:
- The job queue is a Postgres table, not Redis, so an enqueue commits or rolls back together with the business write (10 Feb 2026)
- Workers claim jobs with SELECT ... FOR UPDATE SKIP LOCKED, so no second store and no outbox is needed (10 Feb 2026)
- In June 2026 the team re-checked Redis streams and decided to stay on the Postgres jobs table; the revisit threshold is 10x current load (16 Jun 2026)
- Notify fell behind on reminder spikes because the worker claimed only 5 jobs per 5 second poll; the batch size is now 50 (3 Mar 2026)

Claude: Your queue is a Postgres table so an enqueue commits with the business write, and
you re-checked Redis streams in June and stayed. Notify's reminder spikes were a batch
size problem, now 50. Want me to look at the retry backoff instead?

> Should I mock the database in my new integration tests?

BFM adds, before the model runs:
- Tests run against a real Postgres 16 container with production extensions; the database is never mocked (12 May 2026)

Claude: No. Your tests run against a real Postgres 16 container. I'll use that.
```

Both recalls took under 90 ms at 30,000 memories, not counting the embedding call. Nothing was added to the prompt by hand, and the agent never decided to call a memory tool.

On public data, a question whose answer lives in four different sessions:

```text
> What activities does Melanie partake in?

BFM adds, before the model runs:
- Melanie: ... Last Fri I finally took my kids to a pottery workshop. We all made our own pots, it was fun and therapeutic!
- Melanie: ... We even went on another camping trip in the forest.
- Melanie shared a photo of a horse painting she made recently.
```

These are real `POST /v1/recalls` lines on a public conversation (LoCoMo `conv-26`). It found three of the four activities, and swimming was missed.

Dates keep both days:

```text
### Sunday 7 May 2023
- (said Monday 8 May 2023) Caroline attended an LGBTQ support group and found it powerful
```

Unrelated prompts get nothing, not ten loose lines:

```json
"context": "",
"abstained": { "similarity": 0.1338, "floor": 0.6 }
```

## Quickstart

Two install paths arrive with the first release: the **desktop app** (a DMG that installs the app and the `bfm` command) and **CLI only** (an install script; add the app later from the DMG). Until a release exists, build from source with [rustup](https://rustup.rs/).

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
cargo build --release --locked -p bfm-cli
export PATH="$PWD/target/release:$PATH"

bfm init
bfm install claude-code
bfm doctor
bfm serve
```

The service answers at <http://127.0.0.1:8787> with no login, so keep it on loopback. Coming from an install called `memory`? Run `bfm upgrade --dry-run` first; `memory` keeps working as an alias for one release.

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.

## Philosophy

- **Zero overhead.** No model call and no tool call on the recall path. Nothing for the agent to decide.
- **Recall speed.** Recall is a lookup, so it stays fast as the store grows.
- **Agents should not have to remember to remember.** Hooks capture sessions and add context before each prompt.
- **Data quality.** The thinking happens once, at capture: linked entities, source turns, event dates, validity windows. Nothing relevant means nothing injected.

## ACLP

[ACLP](https://github.com/superaligned-to/aclp), the Agent Context Lifecycle Protocol, is a small JSON-RPC protocol. A harness reports lifecycle events to a server and waits for its answer where it can pause. A harness installs one ACLP hook, which sends each event to every registered server. BFM is an ACLP server: it captures events and answers the input event with context before the model sees the prompt.

```http
POST /aclp HTTP/1.1
{"jsonrpc": "2.0", "id": "input-1", "method": "input.submitted",
 "params": {"sessionId": "session-1", "content": [{"type": "text", "text": "Create a TypeScript class."}]}}
```

```http
HTTP/1.1 200 OK
{"jsonrpc": "2.0", "id": "input-1", "result": {"context": ["Prefer plain functions over classes."]}}
```

`bfm install <host>` installs the hook with `aclp install <host>` and registers BFM (port 8788) with `aclp server add`. It needs Node.js 22+ and `aclp` or `npx`; `--dry-run` previews it.

## Agents

`bfm install <target>` wires `claude-code`, `codex`, `opencode`, `openclaw`, `omp`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli` or `devin-cli`. MCP-only clients such as Claude Desktop launch the bridge:

```json
{
  "mcpServers": {
    "bfm": {
      "type": "stdio",
      "command": "/absolute/path/to/bfm",
      "args": ["mcp-bridge"]
    }
  }
}
```

MCP is also served at `http://127.0.0.1:8787/mcp`. MCP clients call recall as a tool; automatic context before each prompt needs an ACLP hook.

## Dashboard

A read-only dashboard over the HTTP API: overview, memories, activity, ingestion and the 3D graph.

```bash
pnpm install --frozen-lockfile
pnpm --filter bfm-ui build
pnpm --filter bfm-ui start -- --url http://127.0.0.1:8787
```

Open <http://127.0.0.1:8790>. The macOS app in `apps/desktop` wraps it with a menu-bar icon and a quick recall shortcut.

## HTTP API

```bash
curl -fsS http://127.0.0.1:8787/v1/memories -H 'Content-Type: application/json' \
  -d '{"content":"Use PostgreSQL for the project datastore.","category":"decision"}'

curl -fsS http://127.0.0.1:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"Which datastore should this project use?","trace":true}'
```

Ask what was believed at a point in time:

```bash
curl -fsS http://127.0.0.1:8787/v1/recalls -H 'Content-Type: application/json' \
  -d '{"prompt":"Which datastore did we use in March?","asOf":"2026-03-31T00:00:00Z"}'
```

Anything else can feed BFM through `POST /v1/ingest` (a batch) and `POST /v1/ingest/stream` (NDJSON); see [docs/ingest.md](docs/ingest.md). `GET /v1/ingest-log` shows what became of each observation, and [docs/openapi.json](docs/openapi.json) describes every route. Errors answer `{error: {code, message}}` with a stable `code`.

## SDKs

TypeScript, Rust and Python clients live in [`sdks/`](sdks/README.md). None is published yet; install from a checkout.

```ts
import { makeBfmClient, runPromise } from '@superaligned-to/bfm'

const bfm = await runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:8787' }))
await runPromise(bfm.memories.write({ content: 'Use PostgreSQL for the project datastore.', category: 'decision' }))
const recall = await runPromise(bfm.recalls.run({ prompt: 'Which datastore do we use?' }))
console.log(recall.context)
```

```rust
let client = bfm::Client::builder("http://127.0.0.1:8787").build()?;
client.memories().write(&Write::new("Use PostgreSQL for the project datastore.", "decision")).await?;
let recall = client.recalls().run(&Recall::new("Which datastore do we use?")).await?;
println!("{}", recall.context);
```

```python
from bfm import Client

with Client("http://127.0.0.1:8787") as client:
    client.memories.write("Use PostgreSQL for the project datastore.", "decision")
    print(client.recalls.run("Which datastore do we use?").context)
```

## Configuration

```toml
# ~/.bfm/bfm.toml
storage_driver = "postgres-embedded"    # or "sqlite", or "postgres" with database_url
listen_port = 8787                      # ACLP listens on listen_port + 1
embedding_driver = "openai-compatible"  # or "none" for keyword-only recall
embedding_model = "text-embedding-3-small"
llm_provider = "openai"
model_fast = "gpt-5.5"                  # extraction
recall_token_budget = 4000
recall_prompt_min_similarity = 0.6      # hook recall abstains below this
recall_include_source = true
buffer_max_turns = 8                    # extract after N turns or
buffer_max_minutes = 15                 # after N idle minutes
backup_driver = "none"                  # or "filesystem"
```

```bash
bfm init                        # write bfm.toml
bfm doctor                      # check service, models and hooks
bfm migrate-store --to sqlite   # move the store
bfm backup now                  # snapshot
bfm ingest-queue stats          # work waiting for extraction
bfm upgrade --dry-run           # from an install called memory
```

All keys and defaults: [docs/configuration.md](docs/configuration.md).

MIT licensed. See [LICENSE](LICENSE).
