<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="BFM: Blazingly Fast Memory for any agent" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>Continuous memory for any agent.</b><br>
  Tell it your preferences, decisions, facts and past issues once, and never again.<br>
  Blazingly fast, deterministic, injected before every prompt.
</p>

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> ·
  <a href="docs/demo.md">Demo</a> ·
  <a href="docs/agents.md">Agents</a> ·
  <a href="docs/api.md">API</a> ·
  <a href="docs/sdks.md">SDKs</a> ·
  <a href="docs/configuration.md">Configuration</a> ·
  <a href="docs/self-hosting.md">Self-hosting</a>
  <br>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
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

Runner: [bfm-bench](https://github.com/superaligned-to/bfm-bench).

### Recall speed by store size

| Memories | p50 ms | p95 ms |
| -------- | ------ | ------ |
| 10,000   | 52     | 64     |
| 30,000   | 68     | 77     |
| 100,000  | 115    | 126    |
| 150,000  | 152    | 172    |

Median over 14 questions on SQLite, 4,000-token budget, Apple M4 with 16 GB. The embedding provider call is not included.

A bounded top-k scan, an entity index and a query-embedding cache cut CPU per recall at 30,000 memories from about 110 ms to 59 ms, measured against the previous build on the same machine.

<p align="center">
  <picture>
    <source type="image/webp" srcset="assets/demo.webp">
    <img alt="BFM recalling team memory: the graph lights up as the recall runs" src="assets/demo.gif" width="100%">
  </picture>
</p>

## Why BFM

- Zero overhead. Recall calls no model and no tool, so the same store and prompt give the same context.
- Fast. Recall is a lookup: search, a graph walk and a token-budgeted pack.
- Hooks inject context before each prompt, so the agent never has to remember to ask for it.
- Each memory keeps its source turns and the date it happened. Facts that changed keep their history, and `asOf` recalls what was true at a given time.
- A prompt with nothing relevant gets an empty context.
- It runs on your machine with Postgres or SQLite. MIT licensed.

## Without and with BFM

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Claude: I don't have context on your queue design. Redis with BullMQ gives you retries out of the box. Want me to set it up?
```

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

BFM adds, before the model runs:
- The job queue is a Postgres table, not Redis, so an enqueue commits or rolls back together with the business write (10 Feb 2026)
- In June 2026 the team re-checked Redis streams and decided to stay on the Postgres jobs table; the revisit threshold is 10x current load (16 Jun 2026)

Claude: Your queue is a Postgres table so an enqueue commits with the business write, and you re-checked Redis streams in June and stayed. Want me to look at the retry backoff instead?
```

The injected lines are real output from a generated team store. The replies are examples. [More examples](docs/demo.md).

## Quickstart

```bash
git clone git@github.com:superaligned-to/bfm.git && cd bfm
cargo build --release --locked -p bfm-cli
export PATH="$PWD/target/release:$PATH"
bfm init && bfm install claude-code && bfm serve
```

A DMG that installs the desktop app and the CLI, and an install script for the CLI alone, arrive with the first release. [Details](docs/quickstart.md).

MIT licensed. See [LICENSE](LICENSE).
