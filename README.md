<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="BFM: Blazingly Fast Memory for any agent" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>Blazingly Fast Memory for any agent.</b><br>
  Your agent forgets everything when the session ends. BFM fixes that, and keeps a model out of the way.
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> ·
  <a href="#see-it-work">Examples</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#agents">Agents</a>
  <br>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-pinned-orange.svg">
</p>

<p align="center">
  <img alt="The memory dashboard: a 3D galaxy of memories lighting up as recalls run" src="assets/demo.gif" width="100%">
</p>

<p align="center">
  <sub>Every dot is a memory, every line a shared entity. Each pink burst is a recall lighting up what it pulled in. 6,255 nodes and 17,904 links from one conversation of the public LoCoMo dataset.</sub>
</p>

## The problem

On Monday you tell your agent the project uses PostgreSQL. On Tuesday it asks again.

The usual fix is to bolt a second model onto the first. One decides what to fetch, one reranks, and some memory systems run a whole agent loop just to answer "what did we decide?". Every recall then costs tokens and seconds, and the answer can change from one run to the next.

BFM (Blazingly Fast Memory) does the thinking once, when a session ends, and turns recall into a lookup. An agent calls it before every prompt, so it has to be fast, cheap and boring. It is all three.

## Why BFM

- **No model at recall time.** Search, a graph walk and a token-budgeted pack. A recall spends no generative-model tokens, and its only network call is one embedding request.
- **Accurate on a small budget.** 81.2 on LoCoMo with 4,000 tokens of context. That is level with Hindsight and Cognee, which send 6 to 8 times as much, and ahead of Mem0 and supermemory. [See the table](#benchmarks).
- **The words, not just a summary.** Each memory keeps the source turns it came from, and recall returns them next to it. The agent reads what was actually said.
- **Dates that mean something.** A memory carries the day it happened, not the day it was mentioned, and recall groups by that day.
- **Facts that change keep their history.** A memory can carry the window in which it was true, and a recall can ask what was believed at a given instant with `asOf`.
- **It knows when it knows nothing.** Ask about something that was never discussed and recall returns an empty context, not ten loosely related lines.
- **Yours.** It listens on loopback, stores in Postgres under `~/.bfm` (or SQLite, or your own Postgres), and calls only the model and embedding providers you configure. MIT licensed.
- **Any agent.** One command wires twelve agent hosts, among them Claude Code, Codex, OpenCode, Cursor and Gemini CLI. Any MCP client works, and so does anything that can send an HTTP request or use one of the [SDKs](#sdks).

## Quickstart

There is no tagged release yet, so build from source. You need [rustup](https://rustup.rs/); the toolchain is pinned in `rust-toolchain.toml`.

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

`init` writes `~/.bfm/bfm.toml` and chooses storage, inference and agent connections. `doctor` checks the service, the models and every installed hook, and tells you what to fix. The service answers at <http://127.0.0.1:8787>. Local access needs no login, so keep it on loopback.

Coming from an earlier install that was called `memory`? Run `bfm upgrade --dry-run` first. It moves `~/.memory` to `~/.bfm`, swaps the service and the agent registrations, and renames the database, and `memory` keeps working as an alias for one release. See `CHANGELOG.md`.

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.

## See it work

Three real calls, copied from one run on a local store. The data is a public conversation between two friends (LoCoMo `conv-26`) spread over several months. Each call is a plain `POST /v1/recalls` with the default 4,000-token budget, and no model runs inside any of them.

### A fact that lives in four different sessions

```bash
curl -fsS "http://127.0.0.1:8787/v1/recalls?namespace=conv-26" \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"What activities does Melanie partake in?"}'
```

Pottery, camping, painting and swimming each came up in a different conversation. One call returned 46 memories in about 0.8 s, with the sources that back them:

```text
- Melanie: ... Last Fri I finally took my kids to a pottery workshop. We all made our own pots, it was fun and therapeutic!
- Melanie: ... We even went on another camping trip in the forest.
- Melanie shared a photo of a horse painting she made recently.
```

Three of the four activities arrive in one call. Swimming does not, and we would rather show you that than pick a nicer example.

### A date the speaker never said out loud

```bash
-d '{"prompt":"When did Caroline go to the LGBTQ support group?"}'
```

```text
### Sunday 7 May 2023
- (said Monday 8 May 2023) Caroline attended an LGBTQ support group and found it powerful
```

The turn was said on Monday and is about Sunday. Both dates are in the line, so the agent answers "7 May 2023" instead of guessing from the wrong one. About 0.3 s.

### Nothing relevant

Hooks ask for the abstain floor, so a prompt the memory has never seen gets nothing back.

```bash
-d '{"prompt":"What is the capital of Mongolia?","surface":"hook"}'
```

```json
"context": "",
"abstained": { "similarity": 0.1338, "floor": 0.6 }
```

The best match scored 0.13 against a floor of 0.6. The agent gets no memory instead of ten irrelevant ones. About 0.2 s.

## Benchmarks

LoCoMo accuracy on the 1,540 non-adversarial questions, for memory systems whose recall uses no generative model, scored with `gpt-4.1-mini` answers and a `gpt-4o-mini` judge. Context is the mean number of tokens sent to the answer model.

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

Competitor scores come from the [OmniMemEval](https://github.com/MemTensor/OmniMemEval) tables. Its author also makes MemOS, which is left out because its recall path is closed. Our rows use the same two models and a judge prompt of the same kind, but our own answer prompt, so they are close and not identical. Each cell is one run, so gaps under about 3 points are noise, and 99 of the gold answers are wrong, which caps any system at 93.6. With `gpt-5.6-luna` as answer model and judge, the default 4k budget scores 78.9. The runner and full results are in the `membench` repository.

## What it does not do

- **It is not perfect recall.** In the pottery, camping, painting and swimming example above, recall found three of four. Retrieval misses things, and a store can hold memories that are wrong.
- **It needs a model for capture.** Recall uses none, but turning sessions into memories calls the extraction model you configure. Without an embedding provider, recall falls back to keyword search and says so.
- **The benchmark is one benchmark.** LoCoMo is a public conversation set, each score is a single run, and our answer prompt differs from the competitors' rows.
- **It is local and single-user.** It listens on loopback, has no login and no hosted edition in this repository.
- **It is pre-1.0.** There is no tagged release, and interfaces can change between commits.

## How it works

1. **Capture.** Agent hooks send session events to the daemon. An extraction model you configure turns them into memories (facts, decisions, preferences) linked through the entities they mention. The source turns stay next to each memory.
2. **Recall.** Before the next model call, the prompt is embedded and keyword-searched, and matching entities seed a walk over the memory graph. Results are boosted by importance and recency, diversified, and packed into a token budget (4,000 by default) together with the source turns that back them.
3. **Abstain.** When nothing clears a similarity floor, recall returns nothing instead of noise.

No generative model runs in step 2 or 3, so recall is fast, cheap and repeatable.

## Agents

`bfm install <target>` wires an agent host: `claude-code`, `codex`, `opencode`, `openclaw`, `omp`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli`, `devin-cli`. For every host except OpenClaw and Hermes it is `aclp install <host>` plus `aclp server add bfm --url <aclp endpoint> --harness <host>`: the host gets one ACLP hook that sends each event to every registered ACLP server, and BFM is one of them. That needs Node.js 22+ and `aclp` (`npm i -g @superaligned/aclp`) or `npx`. Add `--dry-run` to preview the commands and files. Reinstalling removes BFM's earlier hooks and plugins and leaves your other hooks alone.

MCP-only clients can launch the bridge, which forwards to the running service:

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

The service also accepts MCP JSON-RPC at `http://127.0.0.1:8787/mcp`.

## Dashboard

`bfm-ui` is a separate, read-only dashboard over the HTTP API: overview, memories, activity and recalls, ingestion, and the 3D graph. Writes and admin changes go through the CLI and MCP. Build it with Node.js 26.11.1 and pnpm 10.30.3, then start it next to a running server:

```bash
pnpm install --frozen-lockfile
pnpm --filter bfm-ui build
pnpm --filter bfm-ui start -- --url http://127.0.0.1:8787
```

Open <http://127.0.0.1:8790>. Navigation is a collapsible sidebar that becomes an icon rail on narrow windows; the dashboard remembers its last overview reads and shows them while it revalidates. The dashboard defaults to 8790 because the daemon uses 8787 for HTTP and MCP and 8788 for ACLP.

The macOS desktop app in `apps/desktop` wraps the same dashboard in a Tauri shell with a menu-bar status icon and a quick recall shortcut. See `apps/desktop/README.md`.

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

Anything else can feed BFM through `POST /v1/ingest` (a batch) and `POST /v1/ingest/stream` (NDJSON); see [docs/ingest.md](docs/ingest.md). `GET /v1/ingest-log` shows what became of each observation, and `docs/openapi.json` describes every route.

Reads are `GET`; ids go in the path (`/v1/memories/{id}`) and the namespace in `?namespace=`. Lists answer `{items, nextCursor, total?}` and take `?limit=&cursor=`. Errors answer `{error: {code, message}}` with a stable `code`; an enterprise-only route answers `404 not_available_on_edition`. `GET /v1/capabilities` lists the routes and MCP tools this server serves; the table is `crates/bfm-server/src/routes.rs`.

## SDKs

Clients for TypeScript, Rust and Python live in [`sdks/`](sdks/README.md). None is published yet; install from a checkout.

```bash
pnpm add ./sdks/typescript          # @superaligned-to/bfm
cargo add bfm --path sdks/rust      # crate bfm
pip install ./sdks/python           # bfm
```

Recall with each one:

```ts
const recall = yield* bfm.recalls.run({ prompt: "Which datastore do we use?" });
```

```rust
let recall = client.recalls().run(&Recall::new("Which datastore do we use?")).await?;
```

```python
recall = client.recalls.run(prompt="Which datastore do we use?")
```

See [sdks/typescript](sdks/typescript/README.md), [sdks/rust](sdks/rust/README.md) and [sdks/python](sdks/python/README.md) for full examples.

## Configuration

Every config file of a local install is TOML: `bfm.toml` (the install), `<data_dir>/state/settings.toml` (the settings you change at runtime, through the CLI, API or dashboard), `~/.bfm/harness.toml` (where agent hosts reach the daemon) and the profile files in `~/.bfm/profiles/`. An older `settings.json` or `harness.json` is converted once on the next start or install and kept next to it as `.migrated`.

`bfm doctor --probe-hooks` goes further than the static checks: it runs each installed harness's real aclp hook command with a synthetic `session.started` event in a scratch aclp config, and reports whether the event was delivered to BFM. Plugin-style harnesses (OpenCode, OMP, Amp, Cline) run inside their host, so they are checked statically (the plugin file and a Node import of the aclp runtime). Add `--with-prompt` to also send a synthetic prompt and report whether context came back; that records one synthetic turn in the ingest log, which the idle flush sends to extraction.

## Storage

| `storage_driver`              | Data location                                                                                |
| ----------------------------- | -------------------------------------------------------------------------------------------- |
| `postgres-embedded` (default) | Managed PostgreSQL cluster under `<data_dir>/postgres`; binaries shared in `~/.bfm/postgres` |
| `postgres`                    | The database named by `database_url`                                                         |
| `sqlite`                      | `<data_dir>/memory.sqlite3`                                                                  |

`bfm migrate-store --to <driver>` copies and verifies the store before switching. The filesystem store of earlier builds was removed: set `storage_driver` to a driver above, then run `bfm migrate-store --from-tree <data_dir>` to copy its memories and state in. Inference and embedding calls go to the providers you configure; embeddings are optional.

## Ingest queue

Turns from harness hooks and the ACLP endpoint are queued in the store before extraction. Each turn becomes an item in the `ingest_queue` table. An item is claimed under a lease, extracted with its session's other turns, and marked done. A crash returns it to the queue when the lease expires, and a failing batch waits out a growing delay before it is tried again. After `ingest_queue_max_attempts` attempts the item stays failed until you retry it. The ingest log records what became of each observation; the queue holds the work that has not finished yet.

| Key                                | Default   | Meaning                                                          |
| ---------------------------------- | --------- | ---------------------------------------------------------------- |
| `ingest_queue_max_depth`           | `10000`   | Items waiting or claimed before a new turn is refused with a 429 |
| `ingest_queue_workers`             | `4`       | Extraction batches that run at once                              |
| `ingest_queue_max_attempts`        | `8`       | Attempts before an item is parked as failed                      |
| `ingest_queue_lease_secs`          | `300`     | Seconds a claim lasts before another worker may take the item    |
| `ingest_queue_done_retention_days` | `7`       | Days finished items are kept                                     |
| `ingest_max_batch`                 | `500`     | Items in one `POST /v1/ingest` batch                             |
| `ingest_max_body_bytes`            | `8388608` | Bytes in the body of `POST /v1/ingest`                           |
| `ingest_stream_idle_secs`          | `60`      | Seconds without data before `/v1/ingest/stream` closes           |
| `ingest_stream_max_items`          | `1000000` | Items one stream may carry                                       |

`bfm ingest-queue stats` shows the depth, `bfm ingest-queue --status failed` lists parked items, and `bfm ingest-queue retry` puts them back.

## Backups

Backups are off until `backup_driver` is set.

| Key                              | Default                     | Meaning                                                                       |
| -------------------------------- | --------------------------- | ----------------------------------------------------------------------------- |
| `backup_driver`                  | `none`                      | `none`, `filesystem`, or `s3` (EE builds only)                                |
| `backup_dir`                     | `backups` beside `data_dir` | Filesystem sink root; must be outside `data_dir`; required in a container     |
| `backup_time_of_day`             | `03:30`                     | Local time of the daily snapshot taken by `bfm serve`                         |
| `backup_keep_daily`              | `7`                         | Newest snapshot per local day kept, for this many days                        |
| `backup_keep_weekly`             | `4`                         | Newest snapshot per ISO week kept, older than the daily ones                  |
| `backup_pg_dump`                 | `false`                     | Also store a `pg_dump`; it holds secrets in plain text                        |
| `backup_ingest_log_archive_days` | `365`                       | Days the archived ingest log text, saved before each retention sweep, is kept |

A snapshot holds the store's namespaces, state and non-secret settings, never credentials, harness homes, logs or audit trails. `bfm backup now`, `list`, `verify <id>` and `restore <id> [--into <config>]` work on any driver; a restore keeps the target's endpoints and secrets unless `--keep-endpoints` is passed. A container runs no scheduler, so run `bfm backup now` from your own.

## Project

The project is pre-1.0; read `CHANGELOG.md` before upgrading. See `CONTRIBUTING.md` to develop, `SECURITY.md` to report a vulnerability. Licensed under [MIT](LICENSE).
