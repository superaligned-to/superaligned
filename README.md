<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="BFM: Blazingly Fast Memory for any agent" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>Your agent forgets everything when the session ends. BFM fixes that, and keeps a model out of the way.</b>
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> ·
  <a href="#see-it-work">Examples</a> ·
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

Competitor scores come from the [OmniMemEval](https://github.com/MemTensor/OmniMemEval) tables, which leave out MemOS because its recall path is closed. Our rows use the same two models and a judge prompt of the same kind, but our own answer prompt, so they are close and not identical. Each cell is one run, so gaps under about 3 points are noise, and 99 of the gold answers are wrong, which caps any system at 93.6. With `gpt-5.6-luna` as answer model and judge, the default 4k budget scores 78.9. The runner and full results are in the `membench` repository.

### Recall speed by store size

| Memories | p50 ms | p95 ms |
| -------- | ------ | ------ |
| 1,000    | 31.6   | 59.8   |
| 10,000   | 41.3   | 68.9   |

Keyword recall over a synthetic store of engineering notes, SQLite, one request at a time through `POST /v1/recalls` at the default 4,000-token budget, on an Apple M4 with 16 GB while other work ran. Larger sizes (30k, 100k, 250k and 1M) and the embedding series are in progress and will be added here when measured.

<p align="center">
  <img alt="The BFM dashboard: a 3D galaxy of memories lighting up as recalls run" src="assets/demo.gif" width="100%">
</p>

<p align="center">
  <sub>Every dot is a memory, every line a shared entity. Each pink burst is a recall lighting up what it pulled in. 6,255 nodes and 17,904 links from one conversation of the public LoCoMo dataset.</sub>
</p>

## Why BFM

- ⚡ **No model at recall time.** Search, a graph walk and a token-budgeted pack, with one embedding call. That is why it is fast, and it spends no generative-model tokens.
- 📖 **The words, not just a summary.** Each memory keeps its source turns, and recall returns them beside it.
- 📅 **Dates that mean something.** A memory carries the day it happened, not the day it was mentioned.
- 🤫 **It knows when it knows nothing.** An unrelated prompt gets an empty context, not ten loose lines.
- 🕰️ **Facts keep their history.** A memory can carry the window in which it was true, and `asOf` asks what was believed at a given instant.
- 🏠 **Yours.** It listens on loopback, stores in Postgres or SQLite under `~/.bfm`, and calls only the providers you configure. MIT licensed.

## Quickstart

There are two ways to install, and both arrive with the first release:

- **Desktop app.** Download the DMG. It installs the desktop app and the `bfm` command.
- **CLI only.** Run the install script, which installs just `bfm`. You can add the desktop app later from the DMG.

There is no tagged release yet, so neither download exists today. Build from source instead. You need [rustup](https://rustup.rs/); the toolchain is pinned in `rust-toolchain.toml`.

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

Coming from an earlier install called `memory`? Run `bfm upgrade --dry-run` first. It moves `~/.memory` to `~/.bfm`, swaps the service and the agent registrations, and renames the database. `memory` keeps working as an alias for one release. See `CHANGELOG.md`.

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.

## See it work

Three real calls, copied from one run on a local store. The data is a public conversation between two friends (LoCoMo `conv-26`) spread over several months. Each is a plain `POST /v1/recalls` with the default 4,000-token budget.

### A fact that lives in four different sessions

```bash
curl -fsS "http://127.0.0.1:8787/v1/recalls?namespace=conv-26" \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"What activities does Melanie partake in?"}'
```

Pottery, camping, painting and swimming each came up in a different conversation. One call returned 46 memories with the sources that back them:

```text
- Melanie: ... Last Fri I finally took my kids to a pottery workshop. We all made our own pots, it was fun and therapeutic!
- Melanie: ... We even went on another camping trip in the forest.
- Melanie shared a photo of a horse painting she made recently.
```

Three of the four activities arrive in one call. Swimming does not.

### A date the speaker never said out loud

```bash
-d '{"prompt":"When did Caroline go to the LGBTQ support group?"}'
```

```text
### Sunday 7 May 2023
- (said Monday 8 May 2023) Caroline attended an LGBTQ support group and found it powerful
```

The turn was said on Monday and is about Sunday. Both dates are in the line, so the agent answers "7 May 2023" instead of guessing from the wrong one.

### Nothing relevant

```bash
-d '{"prompt":"What is the capital of Mongolia?","surface":"hook"}'
```

```json
"context": "",
"abstained": { "similarity": 0.1338, "floor": 0.6 }
```

The best match scored 0.13 against a floor of 0.6, so the agent gets no memory instead of ten irrelevant ones.

## Philosophy

The thinking happens once, when a session ends: a model you configure turns the turns into memories linked through the entities they mention, and the source turns stay beside them. Recall is then a lookup. The prompt is embedded and keyword-searched, matching entities seed a walk over the memory graph, and the results are ranked and packed into a token budget together with their sources.

No model runs on that path, so recall is fast, cheap and repeatable, and an agent can afford to call it before every prompt. When nothing clears the similarity floor, recall returns nothing instead of noise. Everything runs on your machine, and the numbers above come with their caveats.

## ACLP

The [Agent Context Lifecycle Protocol](https://github.com/superaligned-to/aclp) is a small JSON-RPC protocol. An agent harness reports lifecycle events (input, model calls, tool calls, sessions) to a server and, at the points where it can pause, waits for the server's answer. A harness installs one ACLP hook, and that hook sends each event to every server registered with it. BFM is an ACLP server: it captures the events, and answers the input event with context before the model sees the prompt.

```http
POST /aclp HTTP/1.1
Content-Type: application/json

{"jsonrpc": "2.0", "id": "input-1", "method": "input.submitted",
 "params": {"sessionId": "session-1", "content": [{"type": "text", "text": "Create a TypeScript class."}]}}
```

```http
HTTP/1.1 200 OK
Content-Type: application/json

{"jsonrpc": "2.0", "id": "input-1", "result": {"context": ["Prefer plain functions over classes."]}}
```

`bfm install <host>` does the wiring: `aclp install <host>` for the hook, then `aclp server add bfm --url <aclp endpoint> --harness <host>` to register BFM, which the daemon serves on port 8788. That needs Node.js 22+ and `aclp` (`npm i -g @superaligned/aclp`) or `npx`. Add `--dry-run` to preview the commands and files.

## Agents

`bfm install <target>` wires an agent host: `claude-code`, `codex`, `opencode`, `openclaw`, `omp`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli`, `devin-cli`. Reinstalling removes BFM's earlier hooks and plugins and leaves your other hooks alone.

MCP-only clients, such as Claude Desktop, can launch the bridge, which forwards to the running service:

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

The service also accepts MCP JSON-RPC at `http://127.0.0.1:8787/mcp`. An MCP client reaches memory through tools it chooses to call; automatic context before each prompt needs a host that supports an ACLP hook.

## Dashboard

`bfm-ui` is a read-only dashboard over the HTTP API: overview, memories, activity and recalls, ingestion, and the 3D graph. Build it with Node.js 26.11.1 and pnpm 10.30.3, then start it next to a running server:

```bash
pnpm install --frozen-lockfile
pnpm --filter bfm-ui build
pnpm --filter bfm-ui start -- --url http://127.0.0.1:8787
```

Open <http://127.0.0.1:8790>. The macOS desktop app in `apps/desktop` wraps the same dashboard in a Tauri shell with a menu-bar status icon and a quick recall shortcut. See `apps/desktop/README.md`.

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

Clients for TypeScript, Rust and Python live in [`sdks/`](sdks/README.md). None is published yet; install from a checkout.

```bash
pnpm add ./sdks/typescript          # @superaligned-to/bfm
cargo add bfm --path sdks/rust      # crate bfm
pip install ./sdks/python           # bfm
```

```ts
const recall = yield* bfm.recalls.run({ prompt: "Which datastore do we use?" });
```

```rust
let recall = client.recalls().run(&Recall::new("Which datastore do we use?")).await?;
```

```python
recall = client.recalls.run(prompt="Which datastore do we use?")
```

## Configuration

Config files are TOML: `bfm.toml`, `<data_dir>/state/settings.toml`, `~/.bfm/harness.toml` and the profiles in `~/.bfm/profiles/`. Storage is embedded PostgreSQL by default, with SQLite and your own PostgreSQL as options; `bfm migrate-store --to <driver>` moves a store. Turns are queued in the store before extraction, and backups are off until `backup_driver` is set. Keys, defaults and the queue and backup details are in [docs/configuration.md](docs/configuration.md).

## Project

The project is pre-1.0; read `CHANGELOG.md` before upgrading. See `CONTRIBUTING.md` to develop, `SECURITY.md` to report a vulnerability. Licensed under [MIT](LICENSE).
