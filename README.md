<p align="center">
  <img alt="Superaligned connects Claude Code, Codex, Cursor and other AI tools to one memory." src="assets/banner.png" width="100%">
</p>

<p align="center">
  <b>One memory for all your AI tools.</b><br>
  Tell Claude Code something once. Codex, Cursor, OpenClaw and Hermes know it too.<br>
  Open source, and it runs on your own machine.
</p>

<p align="center">
  <a href="https://github.com/superaligned-to/superaligned/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/superaligned-to/superaligned?label=release"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <a href="https://www.npmjs.com/package/@superaligned/sdk"><img alt="npm" src="https://img.shields.io/npm/v/@superaligned/sdk?label=%40superaligned%2Fsdk"></a>
  <a href="https://crates.io/crates/superaligned"><img alt="crates.io" src="https://img.shields.io/crates/v/superaligned"></a>
  <a href="https://superaligned.to/docs/mcp"><img alt="MCP server" src="https://img.shields.io/badge/MCP-server-black"></a>
  <a href="https://glama.ai/mcp/servers/superaligned-to/superaligned"><img alt="Superaligned on Glama" src="https://glama.ai/mcp/servers/superaligned-to/superaligned/badges/score.svg"></a>
</p>

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-superaligned-to-superaligned-fb89936d/badge.svg)](https://www.tensorblock.co/mcp/servers/github-superaligned-to-superaligned-fb89936d)

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> |
  <a href="docs/cheatsheet.md">Cheatsheet</a> |
  <a href="docs/agents.md">Agents</a> |
  <a href="docs/ontologies/README.md">Ontologies</a> |
  <a href="docs/api.md">API</a> |
  <a href="docs/sdks.md">SDKs</a> |
  <a href="https://github.com/superaligned-to/aclp">ACLP Protocol</a> |
  <a href="docs/self-hosting.md">Self-hosting</a>
</p>

<p align="center">
  <sub>Works with</sub><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logos/works-with-dark.svg">
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, Hermes, Cursor, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI, and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture>
  <br>
  <sub>Agent harnesses via zero-Node <a href="https://github.com/superaligned-to/aclp">ACLP</a> hooks, Streamable HTTP MCP clients, native <a href="plugins/openclaw/README.md">OpenClaw</a> and <a href="plugins/hermes/README.md">Hermes</a> plugins, and official TypeScript and Rust SDKs.</sub>
</p>

## See it work

Tell Claude Code something once. Later, Codex knows it too.

<img alt="In Claude Code: we never run migrations before 6pm, checkout breaks. Then in Codex: it's 2pm, can I run the migration now? Codex answers: no, wait until 6 p.m." src="assets/demo.gif" width="100%">

This is a real recording, with the waiting cut out. You can do the same from the command line:

```console
$ superaligned remember "We ship on Tuesdays, never on Fridays." --type decision
remembered mem-bb079e57700f1d96b81ecc56 [decision] (rev 1)

$ superaligned recall "when do we ship?"
- [decision | id:mem-bb079e57700f1d96b81ecc56] We ship on Tuesdays, never on Fridays.
```

You don't have to type these commands. Once connected, your tools save and look up memories on their own. If something changes, correct it with `superaligned memory correct <id> "new text"`: the new version is used from then on, and the old one stays in the history.

- **Yours.** Runs locally, no account and no API key needed.
- **Fast and repeatable.** Looking something up never calls a model.
- **Honest about change.** You can see what was true before, and when it changed.

If this is useful to you, a star helps other people find it.

## Install

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.ps1 | iex
```

For non-interactive setup (local PostgreSQL 18 without Docker, unified engine + [ACLP](https://github.com/superaligned-to/aclp) worker background service, and auto-connecting every installed agent harness):

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes
superaligned service install
superaligned connect --all
```

No systemd, for example in a container or on some WSL setups? Keep `superaligned serve` and `superaligned-worker` running instead of `superaligned service install`. Without the worker, your tools don't save or look up memories on their own.

Update anytime with `superaligned update` (pass `--check` to check without modifying binaries). To build from source, see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/quickstart.md](docs/quickstart.md).

### As a plugin

With Superaligned installed, you can also add it from inside your tool:

- **Claude Code:** `/plugin marketplace add superaligned-to/superaligned`, then `/plugin install superaligned@superaligned`
- **Gemini CLI:** `gemini extensions install https://github.com/superaligned-to/superaligned`

## Agent setup prompt

Paste this into any agent with a shell (Claude Code, Codex, OpenClaw, Cursor, Hermes, OpenCode, etc.):

```text
Install and set up Superaligned as my local persistent memory graph:

1. Run `curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh` and make sure `~/.local/bin` is on `PATH`.
2. Use `superaligned --help` (and subcommand `--help`) to initialize local storage, start the background service, configure background LLM extraction (`superaligned worker setup`; ask me before picking a paid API key), connect my installed agent harnesses (`superaligned connect --all`), and offer to backfill existing memories (such as `superaligned import openclaw`) or bind a YAML ontology preset if relevant.
3. Verify with `superaligned doctor`, `superaligned worker status`, and `superaligned graph stats`, then report what was configured and whether any harness needs a restart.
```

## Features

- **Named graphs & YAML ontologies:** Isolated PostgreSQL schemas per graph with versioned [YAML ontology profiles](docs/ontologies/README.md) (`default`, `none`, or custom schemas).
- **Bitemporal graph engine:** Atomic apply batches, conditional writes, hard erasure, and time-travel reads by `revision` and `as_of` with zero model calls on the serving path.
- **Deterministic retrieval:** BM25 lexical search, structured property queries, best-first traversal, and token-budgeted recall with strict workspace scoping, minimum relevance threshold (`minRelevance`), and archive filtering over HTTP (`/v1/*`) and Streamable HTTP MCP (`/mcp`).
- **Automatic capture & injection via [ACLP](https://github.com/superaligned-to/aclp):** [ACLP (Agent Context Lifecycle Protocol)](https://github.com/superaligned-to/aclp) is the open lifecycle hook protocol Superaligned uses to inject relevant context before prompts and tool calls, observe session turns, and trigger memory extraction on compaction or session end without per-harness glue code. [`superaligned-worker`](docs/worker.md) serves `/aclp` and `/aclp/hooks/*`, deduplicates injected memories per session, runs an optional async context curator (`tool.requested` / `PreToolUse`), and extracts memories with your configured LLM (`superaligned worker setup`, `superaligned config`). Build custom lifecycle integrations with [aclp-sdk](https://github.com/superaligned-to/aclp-sdk).
- **Harnesses, MCP clients & native plugins:** Zero-Node [ACLP](https://github.com/superaligned-to/aclp) hooks, Streamable HTTP MCP clients (`superaligned connect --all`), a native [OpenClaw](plugins/openclaw/README.md) plugin (`@superaligned/openclaw`), OpenClaw backfill (`superaligned import openclaw`), and portable skills in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md).
- **Official SDKs:** Idiomatic [TypeScript](sdks/typescript/README.md) (`@superaligned/sdk`) and [Rust](sdks/rust/README.md) (`superaligned`) clients for custom and production agents.
- **Local, Personal Cloud, or self-hosted:** Runs locally on PostgreSQL 18 without Docker (`superaligned init`), connects to Personal Cloud (`superaligned login`), or runs in Docker Compose (`db` + `server` + `worker`) for VPS deployments. See [docs/self-hosting.md](docs/self-hosting.md).

## Quickstart

```bash
superaligned init
superaligned service install
superaligned connect --all

superaligned remember "Deploy services with zero-downtime rolling updates." --type procedure --workspace backend
superaligned remember "Use PostgreSQL as our primary database." --type decision --workspace backend
superaligned recall "Which database do we use?" --workspace backend
superaligned config show
```

### Graphs, ontologies & worker

```bash
superaligned graph create work --schema docs/ontologies/coding.yaml --use
superaligned graph ontology get --graph default > custom.yaml
superaligned config enable curator --restart
superaligned worker status
superaligned import openclaw
```

## SDKs

Connect any custom or production agent directly to a local engine or Personal Cloud graph using the same elemental verbs (`remember`, `recall`, `search`, `correct`, `retract`, `forget`, `link`, `neighbors`). See [docs/sdks.md](docs/sdks.md) for the full API reference.

### TypeScript (`@superaligned/sdk`)

```ts
import { createClient } from "@superaligned/sdk";

const client = createClient({
  baseUrl: process.env.SUPERALIGNED_URL ?? "http://127.0.0.1:8787",
  bearer: process.env.SUPERALIGNED_TOKEN,
});

await client.remember({
  content: "Use PostgreSQL as our primary database.",
  type: "decision",
  workspace: "backend",
});

const result = await client.recall({
  prompt: "Which database do we use?",
  workspace: "backend",
  withMemories: true,
});
console.log(result.context);
```

### Rust (`superaligned`)

```rust
use superaligned::{Client, Recall, Remember};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::new("http://127.0.0.1:8787")?;

    client
        .remember(
            Remember::new("Use PostgreSQL as our primary database.")
                .kind("decision")
                .workspace("backend"),
        )
        .await?;

    let result = client
        .recall(Recall::new("Which database do we use?").workspace("backend").with_memories(true))
        .await?;
    println!("{}", result.context);
    Ok(())
}
```

## FAQ

**What is Superaligned?**
An open-source memory layer for AI agents. It stores facts, decisions, and preferences in a knowledge graph on PostgreSQL, so Claude Code, Cursor, Codex, and any other MCP client share one long-term memory instead of starting from zero every session.

**How is it different from Mem0, Zep, Letta, or Supermemory?**
Recall runs BM25 search and graph traversal directly on Postgres, with no LLM call on the read path, so the same query returns the same context. Every fact keeps its revision history and can be read as of any point in time. One local binary serves every agent harness at once. See [superaligned.to/compare](https://superaligned.to/compare) for side-by-side comparisons.

**Do I need a cloud account or an API key?**
No. Self-hosting is free and runs on a local PostgreSQL. An LLM key is only used for optional background extraction (`superaligned worker setup`). [Personal Cloud](https://superaligned.to/pricing) adds sync across devices.

**Is this related to superalignment research?**
No. Superaligned is an agent memory product by Superaligned S.r.l. The name is about keeping people and agents aligned on one shared memory.

## Documentation

- [docs/cheatsheet.md](docs/cheatsheet.md): Full CLI command reference with flags, schemas, extraction providers, and environment variables.
- [docs/tools.md](docs/tools.md): MCP tools, MCP prompts, and matching CLI and HTTP routes.
- [docs/quickstart.md](docs/quickstart.md): Installation, background services, and first graph writes.
- [docs/agents.md](docs/agents.md): Supported agent harnesses, Streamable HTTP MCP, and ACLP lifecycle hooks.
- [docs/api.md](docs/api.md) and [docs/sdks.md](docs/sdks.md): HTTP API and TypeScript and Rust SDK guides.
- [docs/worker.md](docs/worker.md) and [docs/self-hosting.md](docs/self-hosting.md): Background extraction worker and Docker Compose deployment.
- [superaligned-to/aclp](https://github.com/superaligned-to/aclp) and [superaligned-to/aclp-sdk](https://github.com/superaligned-to/aclp-sdk): Agent Context Lifecycle Protocol specification and hook SDKs.

Website: [superaligned.to](https://superaligned.to) · Agent-readable docs: [superaligned.to/llms.txt](https://superaligned.to/llms.txt)

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md). MIT licensed; see [LICENSE](LICENSE).
