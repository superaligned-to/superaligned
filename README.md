<p align="center">
  <img alt="Superaligned: a multiplayer memory engine for humans and AI agents." src="assets/banner.png" width="100%">
</p>

<p align="center">
  <b>A multiplayer memory engine for humans and AI agents.</b><br>
  Superaligned gives your agents one memory across tools and sessions. Save context in Claude Code, pick it up in Codex or OpenClaw, and correct it when things change without losing the history. Built in Rust on PostgreSQL, with fast, deterministic recall.
</p>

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
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, Hermes, Cursor, Gemini CLI, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI, and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture>
  <br>
  <sub>Agent harnesses via zero-Node <a href="https://github.com/superaligned-to/aclp">ACLP</a> hooks, Streamable HTTP MCP clients, native OpenClaw &amp; Hermes plugins, and official TypeScript, Python, and Rust SDKs.</sub>
</p>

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
superaligned init --yes && superaligned service install && superaligned connect --all
```

Update anytime with `superaligned update` (pass `--check` to check without modifying binaries). To build from source, see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/quickstart.md](docs/quickstart.md).

## Agent setup prompt

Paste this into any agent with a shell (Claude Code, Codex, OpenClaw, Cursor, Hermes, OpenCode, Gemini CLI, etc.):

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
- **Harnesses, MCP clients & native plugins:** Zero-Node [ACLP](https://github.com/superaligned-to/aclp) hooks, Streamable HTTP MCP clients (`superaligned connect --all`), native [OpenClaw](plugins/openclaw/README.md) (`@superaligned/openclaw`) and [Hermes](plugins/hermes/README.md) plugins, OpenClaw backfill (`superaligned import openclaw`), and portable skills in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md).
- **Official SDKs:** Idiomatic [TypeScript](sdks/typescript/README.md) (`@superaligned/sdk`), [Python](sdks/python/README.md) (`superaligned`), and [Rust](sdks/rust/README.md) (`superaligned`) clients for custom and production agents.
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

### Python (`superaligned`)

```python
from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.remember(
        "Use PostgreSQL as our primary database.",
        type="decision",
        workspace="backend",
    )
    result = client.recall("Which database do we use?", workspace="backend", with_memories=True)
    print(result.context)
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

## Documentation

- [docs/cheatsheet.md](docs/cheatsheet.md): Full CLI command reference with flags, schemas, extraction providers, and environment variables.
- [docs/tools.md](docs/tools.md): MCP tools, MCP prompts, and matching CLI and HTTP routes.
- [docs/quickstart.md](docs/quickstart.md): Installation, background services, and first graph writes.
- [docs/agents.md](docs/agents.md): Supported agent harnesses, Streamable HTTP MCP, and ACLP lifecycle hooks.
- [docs/api.md](docs/api.md) and [docs/sdks.md](docs/sdks.md): HTTP API and TypeScript, Python, and Rust SDK guides.
- [docs/worker.md](docs/worker.md) and [docs/self-hosting.md](docs/self-hosting.md): Background extraction worker and Docker Compose deployment.
- [superaligned-to/aclp](https://github.com/superaligned-to/aclp) and [superaligned-to/aclp-sdk](https://github.com/superaligned-to/aclp-sdk): Agent Context Lifecycle Protocol specification and hook SDKs.

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md). MIT licensed; see [LICENSE](LICENSE).
