<p align="center">
  <img alt="Superaligned connects Claude Code, Codex, Cursor and other AI tools to one memory." src="assets/banner.webp" width="100%">
</p>

<p align="center">
  <b>One memory for all your AI tools.</b><br>
  Tell Claude Code something once. Codex, Cursor, OpenClaw and Hermes know it too.
</p>

<p align="center">
  <a href="#install"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/get-started-dark.svg"><img src="assets/readme/get-started-light.svg" height="40" alt="Get started" align="absmiddle"></picture></a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://superaligned.to/docs"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/docs-dark.svg"><img src="assets/readme/docs-light.svg" height="16" alt="" align="absmiddle"></picture> Docs</a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://superaligned.to/blog"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/blog-dark.svg"><img src="assets/readme/blog-light.svg" height="16" alt="" align="absmiddle"></picture> Blog</a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://github.com/superaligned-to/superaligned/discussions"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/discussions-dark.svg"><img src="assets/readme/discussions-light.svg" height="16" alt="" align="absmiddle"></picture> Discussions</a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://x.com/superalignedto"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/x-dark.svg"><img src="assets/readme/x-light.svg" height="16" alt="" align="absmiddle"></picture> Follow on X</a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="https://www.linkedin.com/company/superaligned-to/"><img src="assets/readme/linkedin.svg" height="16" alt="" align="absmiddle"> LinkedIn</a>
</p>

<p align="center">
  <a href="https://github.com/superaligned-to/superaligned/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/superaligned-to/superaligned?label=release"></a>
  <a href="https://github.com/superaligned-to/superaligned/pkgs/container/superaligned"><img alt="Docker image" src="https://img.shields.io/badge/docker-ghcr.io-2a44d8?logo=docker&logoColor=white"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <a href="https://nipunaranasinghe.github.io/awesome-ai-agents/#emerging?q=Superaligned"><img alt="Emerging in Awesome AI Agents" src="https://img.shields.io/badge/Emerging_in-Awesome_AI_Agents-0969da"></a>
</p>

<p align="center"><sub>Open source&nbsp;&nbsp;·&nbsp;&nbsp;Runs on your machine&nbsp;&nbsp;·&nbsp;&nbsp;No account or API key&nbsp;&nbsp;·&nbsp;&nbsp;macOS, Linux and Windows</sub></p>

<img alt="In Claude Code: we never run migrations before 6pm, checkout breaks. Then in Codex: it's 2pm, can I run the migration now? Codex answers: no, wait until 6 p.m." src="assets/demo.gif" width="100%">

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
```

macOS and Linux. Here is [Windows and other ways to install](#install).

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> |
  <a href="docs/cheatsheet.md">Cheatsheet</a> |
  <a href="docs/agents.md">Agents</a> |
  <a href="docs/schemas/README.md">Schemas</a> |
  <a href="docs/api.md">API</a> |
  <a href="docs/sdks.md">SDKs</a> |
  <a href="https://github.com/superaligned-to/aclp">ACLP Protocol</a> |
  <a href="docs/self-hosting.md">Self-hosting</a>
</p>

<p align="center">
  <sub>Works with</sub><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logos/works-with-dark.svg">
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, OMP, Cursor, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI, and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture><br>
  <sub>and more, also Claude on the web. <a href="https://superaligned.to/integrations">All tools, with a guide for each</a></sub>
</p>

The demo is a real recording, with the waiting cut out. You can do the same from the command line:

```console
$ superaligned remember "We use pnpm here, not npm." --type preference
remembered mem-fc3fd35341181768c5dfff69 [preference] (rev 1)

$ superaligned recall "should I use npm or pnpm?"
- [preference | id:mem-fc3fd35341181768c5dfff69] We use pnpm here, not npm.
```

You don't have to type these commands. Once connected, your tools save and look up memories on their own. If something changes, correct it with `superaligned correct <id> "new text"`: the new version is used from then on, and the old one stays in the history.

- **Yours.** Memories are stored on your machine. You don't need a Superaligned account or an API key.
- **Fast.** Looking something up never calls an LLM.
- **Honest about change.** You can see what was true before, and when it changed.

## Install

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.ps1 | iex
```

This installs the `superaligned` command and connects the AI tools you already have. Setup first asks where they keep their memory: on this computer, in a local database in `~/.superaligned`, or in Superaligned Cloud. Enter picks the recommended answer. Run `superaligned init` again to change your mind: your connected tools move along, and local memories can be copied to the cloud.

When it's done, restart your tools and run `superaligned doctor`. If it says the worker is not reachable, run `superaligned start`.

Codex asks you to trust new hooks before it runs them. Open `/hooks` in Codex and accept them, or memories won't come up on their own.

Then try it: tell Claude Code "we never deploy on Fridays, remember it", and ask Codex "can I deploy on Friday?".

If it works for you, a star helps other people find it.

Update anytime with `superaligned update` (pass `--check` to check without modifying binaries). To build from source, see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/quickstart.md](docs/quickstart.md).

### As a plugin

With Superaligned installed, you can also add it from inside your tool:

- **Claude Code:** `/plugin marketplace add superaligned-to/superaligned`, then `/plugin install superaligned@superaligned`
- **Gemini CLI:** `gemini extensions install https://github.com/superaligned-to/superaligned`

### Any other MCP client

`superaligned connect --all` sets up the tools it knows. For any other client, add the MCP server by hand. If it starts servers with a command:

```json
{
  "mcpServers": {
    "superaligned": {
      "command": "superaligned",
      "args": ["mcp"]
    }
  }
}
```

If it takes a URL and your memory is on this computer, use `http://127.0.0.1:8787/mcp?tools=core` (Streamable HTTP). See [docs/agents.md](docs/agents.md) for more.

### From a script or in a container

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes
superaligned start
superaligned connect --all
```

No systemd, for example in a container or on some WSL setups? Keep `superaligned start --here` (the server) and `superaligned-worker` running in two terminals instead of `superaligned start`. Without the worker, your tools don't save or look up memories on their own. With Personal Cloud, `superaligned start` runs only the worker. Local storage needs a normal user. As root, install with `SUPERALIGNED_NO_PROMPT=1` as above, then run `superaligned init --cloud`, `superaligned init --docker` or `superaligned init --database-url <url>` instead of `superaligned init --yes`.

## Agent setup prompt

Paste this into any agent with a shell (Claude Code, Codex, OpenClaw, Cursor, Hermes, OpenCode, etc.):

```text
Install and set up Superaligned as my local persistent memory graph:

1. Run `curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh` and make sure `~/.local/bin` is on `PATH`.
2. Use `superaligned --help` (and subcommand `--help`) to initialize local storage, run it in the background (`superaligned start`), choose the model that learns from my sessions (`superaligned config learning`; optional, prefer an agent program I already have, and ask me before picking a paid API key), connect my agents (`superaligned connect --all`), and offer to import what I already have (`superaligned import --help` lists the sources).
3. Verify with `superaligned doctor`, `superaligned status`, and `superaligned graph show`, then report what was configured and whether any agent needs a restart.
```

## FAQ

**What is Superaligned?**
An open-source memory layer for AI agents. It stores facts, decisions, and preferences in one place on your machine, so Claude Code, Cursor, Codex, and any other MCP client share one long-term memory instead of starting from zero every session.

**How is it different from Mem0, Zep, Letta, or Supermemory?**
Recall runs BM25 search and graph traversal on your machine, with no LLM call on the read path. When you correct a fact the old version is kept, and you can read what was true at any point in time. One local server is shared by all your tools. See [superaligned.to/compare](https://superaligned.to/compare) for side-by-side comparisons.

**Do I need a cloud account or an API key?**
No. It's free and runs on your machine. Saving and looking up memories doesn't call a model. Superaligned can also learn from your sessions. That part is optional and uses the model you pick during setup, so your session text goes to that provider. Pick Ollama to keep it on your machine, or turn it off. [Personal Cloud](https://superaligned.to/pricing) adds sync across devices.

**What does it change on my machine, and how do I remove it?**
It adds an MCP server, hooks and a short instructions file to the tools you choose. `superaligned disconnect --all` takes them out again, and `superaligned stop --remove` removes the background service. Your memories stay in `~/.superaligned` until you delete that folder.

**Is this related to superalignment research?**
No. Superaligned is an agent memory product by Superaligned S.r.l. The name is about keeping people and agents aligned on one shared memory.

## Features

- **Named graphs & YAML schemas:** Each graph is stored in its own isolated namespace and bound to a versioned [YAML schema profile](docs/schemas/README.md) (`default`, `none`, or your own).
- **Bitemporal graph engine:** Atomic apply batches, conditional writes, hard erasure, and time-travel reads by `revision` and `as_of` with no LLM calls on the serving path.
- **Deterministic retrieval:** BM25 lexical search, structured property queries, graph traversal, and token-budgeted recall with strict workspace scoping, minimum relevance threshold (`minRelevance`), and archive filtering over HTTP (`/v1/*`) and Streamable HTTP MCP (`/mcp`).
- **Automatic capture & injection via [ACLP](https://github.com/superaligned-to/aclp):** [ACLP (Agent Context Lifecycle Protocol)](https://github.com/superaligned-to/aclp) is the open lifecycle hook protocol Superaligned uses to inject relevant context before prompts and tool calls, observe session turns, and trigger memory extraction on compaction or session end without per-harness glue code. [`superaligned-worker`](docs/worker.md) serves `/aclp` and `/aclp/hooks/*`, deduplicates injected memories per session, runs an optional async context curator (`tool.requested` / `PreToolUse`), and extracts memories with your configured LLM (`superaligned config learning`). Build custom lifecycle integrations with [aclp-sdk](https://github.com/superaligned-to/aclp-sdk).
- **Harnesses, MCP clients & native plugins:** Zero-Node [ACLP](https://github.com/superaligned-to/aclp) hooks, Streamable HTTP MCP clients (`superaligned connect --all`), native [OpenClaw](plugins/openclaw/README.md) (`@superaligned/openclaw`) and [Hermes](plugins/hermes/README.md) plugins, OpenClaw backfill (`superaligned import openclaw`), and portable skills in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md).
- **Official SDKs:** Idiomatic [TypeScript](sdks/typescript/README.md) (`@superaligned/sdk`) and [Rust](sdks/rust/README.md) (`superaligned`) clients for custom and production agents.
- **Local, Personal Cloud, or self-hosted:** Runs locally without Docker (`superaligned init`), keeps memories in Personal Cloud (`superaligned init --cloud`), or runs in Docker Compose (`db` + `server` + `worker`) for VPS deployments. See [docs/self-hosting.md](docs/self-hosting.md).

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
  content: "We use pnpm here, not npm.",
  type: "preference",
  workspace: "backend",
});

const result = await client.recall({
  prompt: "Should I use npm or pnpm?",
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
            Remember::new("We use pnpm here, not npm.")
                .kind("preference")
                .workspace("backend"),
        )
        .await?;

    let result = client
        .recall(Recall::new("Should I use npm or pnpm?").workspace("backend").with_memories(true))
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
- [docs/api.md](docs/api.md) and [docs/sdks.md](docs/sdks.md): HTTP API and TypeScript and Rust SDK guides.
- [docs/worker.md](docs/worker.md) and [docs/self-hosting.md](docs/self-hosting.md): Background extraction worker and Docker Compose deployment.
- [superaligned-to/aclp](https://github.com/superaligned-to/aclp) and [superaligned-to/aclp-sdk](https://github.com/superaligned-to/aclp-sdk): Agent Context Lifecycle Protocol specification and hook SDKs.

Website: [superaligned.to](https://superaligned.to) · Agent-readable docs: [superaligned.to/llms.txt](https://superaligned.to/llms.txt)

<a href="https://www.opensourcealternatives.to"><img alt="As seen on Open Source Alternatives" src="https://www.opensourcealternatives.to/badge-osa.svg" height="40"></a>

Contributions are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md). MIT licensed; see [LICENSE](LICENSE).
