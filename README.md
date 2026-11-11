# memory

**Memory for coding agents. Local, fast, and no model in the recall path.**

memory runs next to your agents, learns from every session, and hands the next one the context that matters before it answers. One Rust binary, one local Postgres, no hosted service.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-pinned-orange.svg)

- **Recall is plain retrieval.** Search, a graph walk and a token-budgeted pack. No generative model runs at query time, so a recall takes about 230 ms at the median on our benchmark store and costs no model tokens.
- **Accurate on a small budget.** 81.2 on LoCoMo with 4,000 tokens of context: level with Hindsight and Cognee, which send 6 to 8 times as much, and ahead of Mem0 and supermemory. [Full table](#benchmarks).
- **Yours.** It listens on loopback, stores in Postgres under `~/.memory` (or SQLite, or your own Postgres), and calls only the model and embedding providers you configure. MIT licensed.
- **Works with your agents.** One command wires Claude Code, Codex, OpenCode, Cursor, Gemini CLI and seven more. Any MCP client can connect too.

## Quickstart

There is no tagged release yet, so build from source. You need [rustup](https://rustup.rs/); the toolchain is pinned in `rust-toolchain.toml`.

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

`init` writes `~/.memory/memory.toml` and chooses storage, inference and agent connections. `doctor` checks the service, the models and every installed hook, and tells you what to fix. The service answers at <http://127.0.0.1:8787>. Local access needs no login, so keep it on loopback.

> **Are you an AI agent?** Run `memory install <your host>`, then `memory doctor`. The MCP tool schemas are in `crates/memory-server/src/mcp/tools.json`.

## Benchmarks

LoCoMo accuracy on the 1,540 non-adversarial questions, for memory systems whose recall uses no generative model, scored with `gpt-4.1-mini` answers and a `gpt-4o-mini` judge. Context is the mean number of tokens sent to the answer model.

| System | LoCoMo | Context tokens |
| --- | --- | --- |
| **memory, 16k budget** | **84.4** | 15,997 |
| [Cognee](https://github.com/topoteretes/cognee) | 83.5 | 32,532 |
| [Hindsight](https://github.com/vectorize-io/hindsight) | 82.0 | 24,683 |
| **memory, 4k budget (default)** | **81.2** | 3,997 |
| [LCM-X](https://github.com/electricsheephq/lcm-x) | 78.8 | 1,659 |
| **memory, 2k budget** | **77.7** | 1,996 |
| [Mem0](https://github.com/mem0ai/mem0) | 77.7 | 17,395 |
| [mem9](https://github.com/mem9-ai/mem9) | 73.6 | 1,597 |
| [supermemory](https://github.com/supermemoryai/supermemory) | 73.5 | 15,238 |
| **memory, 1k budget** | **71.9** | 994 |
| [Zep / Graphiti](https://github.com/getzep/graphiti) | 63.8 | 1,862 |
| [Memori](https://github.com/MemoriLabs/Memori) | 41.3 | 8,139 |

Competitor scores come from the [OmniMemEval](https://github.com/MemTensor/OmniMemEval) tables. Its author also makes MemOS, which is left out because its recall path is closed. Our rows use the same two models and a judge prompt of the same kind, but our own answer prompt, so they are close and not identical. Each cell is one run, so gaps under about 3 points are noise, and 99 of the gold answers are wrong, which caps any system at 93.6. With `gpt-5.6-luna` as answer model and judge, the default 4k budget scores 78.9. The runner and full results are in the `membench` repository.

## How it works

1. **Capture.** Agent hooks send session events to the daemon. An extraction model you configure turns them into memories (facts, decisions, preferences) linked through the entities they mention. The source turns stay next to each memory.
2. **Recall.** Before the next model call, the prompt is embedded and keyword-searched, and matching entities seed a walk over the memory graph. Results are boosted by importance and recency, diversified, and packed into a token budget (4,000 by default) together with the source turns that back them.
3. **Abstain.** When nothing clears a similarity floor, recall returns nothing instead of noise.

No generative model runs in step 2 or 3, so recall is fast, cheap and repeatable.

## Agents

`memory install <target>` wires an agent host: `claude-code`, `codex`, `opencode`, `openclaw`, `omp`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli`, `devin-cli`. For every host except OpenClaw and Hermes it is `aclp install <host>` plus `aclp server add memory --url <aclp endpoint> --harness <host>`: the host gets one ACLP hook that sends each event to every registered ACLP server, and memory is one of them. That needs Node.js 22+ and `aclp` (`npm i -g @superaligned/aclp`) or `npx`. Add `--dry-run` to preview the commands and files. Reinstalling removes memory's earlier hooks and plugins and leaves your other hooks alone.

MCP-only clients can launch the bridge, which forwards to the running service:

```json
{
  "mcpServers": {
    "memory": {
      "type": "stdio",
      "command": "/absolute/path/to/memory",
      "args": ["mcp-bridge"]
    }
  }
}
```

The service also accepts MCP JSON-RPC at `http://127.0.0.1:8787/mcp`.

## Dashboard

`memory-ui` is a separate, read-only dashboard over the HTTP API: overview, memories, activity and recalls, ingestion, and the 3D graph. Writes and admin changes go through the CLI and MCP. Build it with Node.js 26.11.1 and pnpm 10.30.3, then start it next to a running server:

```bash
pnpm install --frozen-lockfile
pnpm --filter memory-ui build
pnpm --filter memory-ui start -- --url http://127.0.0.1:8787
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

Reads are `GET`; ids go in the path (`/v1/memories/{id}`) and the namespace in `?namespace=`. Lists answer `{items, nextCursor, total?}` and take `?limit=&cursor=`. Errors answer `{error: {code, message}}` with a stable `code`; an enterprise-only route answers `404 not_available_on_edition`. `GET /v1/capabilities` lists the routes and MCP tools this server serves; the table is `crates/memory-server/src/routes.rs`.

## Configuration

Every config file of a local install is TOML: `memory.toml` (the install), `<data_dir>/state/settings.toml` (the settings you change at runtime, through the CLI, API or dashboard), `~/.memory/harness.toml` (where agent hosts reach the daemon) and the profile files in `~/.memory/profiles/`. An older `settings.json` or `harness.json` is converted once on the next start or install and kept next to it as `.migrated`.

`memory doctor --probe-hooks` goes further than the static checks: it runs each installed harness's real aclp hook command with a synthetic `session.started` event in a scratch aclp config, and reports whether the event was delivered to memory. Plugin-style harnesses (OpenCode, OMP, Amp, Cline) run inside their host, so they are checked statically (the plugin file and a Node import of the aclp runtime). Add `--with-prompt` to also send a synthetic prompt and report whether context came back; that records one synthetic turn in the ingest queue, which the idle flush sends to extraction.

## Storage

| `storage_driver`              | Data location                                                                                   |
| ----------------------------- | ----------------------------------------------------------------------------------------------- |
| `postgres-embedded` (default) | Managed PostgreSQL cluster under `<data_dir>/postgres`; binaries shared in `~/.memory/postgres` |
| `postgres`                    | The database named by `database_url`                                                            |
| `sqlite`                      | `<data_dir>/memory.sqlite3`                                                                     |

`memory migrate-store --to <driver>` copies and verifies the store before switching. The filesystem store of earlier builds was removed: set `storage_driver` to a driver above, then run `memory migrate-store --from-tree <data_dir>` to copy its memories and state in. Inference and embedding calls go to the providers you configure; embeddings are optional.

## Backups

Backups are off until `backup_driver` is set.

| Key                           | Default                     | Meaning                                                                    |
| ----------------------------- | --------------------------- | -------------------------------------------------------------------------- |
| `backup_driver`               | `none`                      | `none`, `filesystem`, or `s3` (EE builds only)                             |
| `backup_dir`                  | `backups` beside `data_dir` | Filesystem sink root; must be outside `data_dir`; required in a container  |
| `backup_time_of_day`          | `03:30`                     | Local time of the daily snapshot taken by `memory serve`                   |
| `backup_keep_daily`           | `7`                         | Newest snapshot per local day kept, for this many days                     |
| `backup_keep_weekly`          | `4`                         | Newest snapshot per ISO week kept, older than the daily ones               |
| `backup_pg_dump`              | `false`                     | Also store a `pg_dump`; it holds secrets in plain text                     |
| `backup_queue_archive_days` | `365`                       | Days the archived queue text, saved before each retention sweep, is kept |

A snapshot holds the store's namespaces, state and non-secret settings, never credentials, harness homes, logs or audit trails. `memory backup now`, `list`, `verify <id>` and `restore <id> [--into <config>]` work on any driver; a restore keeps the target's endpoints and secrets unless `--keep-endpoints` is passed. A container runs no scheduler, so run `memory backup now` from your own.

## Project

The project is pre-1.0; read `CHANGELOG.md` before upgrading. See `CONTRIBUTING.md` to develop, `SECURITY.md` to report a vulnerability. Licensed under [MIT](LICENSE).
