# Agents and MCP

`superaligned connect` gives your agents access to your memory, through Streamable HTTP MCP and zero-Node Rust ACLP lifecycle hooks. `superaligned connect --list` (or `--list --json`) shows every supported agent and which ones are found or connected on your machine, `superaligned connect --all` connects every agent found, and `superaligned connect <agent>` connects one.

## Supported harnesses and plugins

- **Streamable HTTP MCP clients**: `claude-code`, `openclaw`, `codex`, `cursor`, `opencode`, `plasma`, `antigravity`, `droid`, `goose`, `cline-cli`, `roo-code`, `windsurf`, `zed`, `copilot-cli`, `openhands`, `continue`, `zeroclaw`, `picoclaw`, `hermes`, `amp`, `kiro-cli`, `devin-cli`, `qwen-code`, and `omp`. `connect` registers `http://127.0.0.1:8787/mcp?tools=core` (or your Personal Cloud URL with `?tools=core`) directly while recognizing and replacing legacy `memory` and `mcp-bridge` entries without creating duplicates.
- **Zero-Node ACLP hook harnesses**: `claude-code`, `codex`, `opencode`, `pi`, `omp`, `hermes`, `cursor`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli`, `devin-cli`, `qwen-code`, `droid`, `antigravity`, `openhands`, `continue`, `auggie`, `goose`, `windsurf`, `crush`, `claude-desktop`, `chatgpt-desktop`, and `zed`. Installed directly in Rust via `aclp-hooks` (no Node.js or `npx` required) so [superaligned-worker](worker.md) emits a one-time session-start orientation block (re-emitted after compaction, toggleable via `session-instructions`), adds the user's saved rules at the session start (toggleable via `session-rules`), injects workspace-scoped recalled context before prompts, delivers mid-turn curated context on `PreToolUse` / `tool.requested` and tool hooks, and extracts durable memories in the background. Pass `--tools-only` to configure MCP without ACLP hooks.
- **Managed harness memory rules**: `superaligned connect` also installs concise, restraint-first memory usage rules for harnesses that support global rules or plugins (`claude-code`, `cursor`, `antigravity`, `opencode`, `roo-code`, `kiro-cli`, `continue`, `cline-cli`, `codex`, `goose`, `copilot-cli`) using standalone modular drop-in files or cleanly fenced `<!-- superaligned:start/end -->` blocks so user-authored `CLAUDE.md` / `AGENTS.md` content is never overwritten. Pass `--no-rules` to opt out; `superaligned disconnect` removes managed files and fenced blocks cleanly.
- **Native memory plugins**: [`@superaligned/openclaw`](../plugins/openclaw/README.md) for OpenClaw exclusive memory slot or companion mode. `superaligned connect openclaw` installs it with the `openclaw` program, and names the command to run when that program is not on the `PATH`. [Hermes plugin](../plugins/hermes/README.md) for the Hermes Agent memory slot, or `superaligned connect hermes` (Streamable HTTP MCP plus ACLP hooks). Use one or the other.
- **STDIO MCP bridge (`superaligned mcp`)**: `superaligned mcp [agent]` bridges newline-delimited STDIO JSON-RPC 2.0 traffic to `/mcp?tools=core` for desktop and editor hosts that require a local STDIO command (`claude-desktop`, `chatgpt-desktop`, `zed`, or any STDIO-only MCP client). On Personal Cloud it reads the session for each request, so a running bridge follows a refresh or a new login.

On Personal Cloud, `connect` never writes a token into an agent's config, and running it again removes one that an earlier version wrote:

- `plasma`, `roo-code`, `continue`, `zeroclaw`, and `picoclaw` get the stdio command `superaligned mcp <agent>`, which uses the `superaligned login` session and refreshes it.
- Every other Streamable HTTP MCP client gets the URL and signs in with its own OAuth. `connect` prints how to start that, for example `/mcp` in Claude Code or `codex mcp login superaligned`.
- The OpenClaw plugin reads the session from `~/.superaligned/cloud.json` on each request.

For self-hosted authenticated servers, set `SUPERALIGNED_TOKEN` in the environment before running `connect` so the bearer header is written into the harness config without putting secrets in shell history. Pass `--dry-run` to preview changes, and run `superaligned disconnect <agent>` or `superaligned disconnect --all` to remove registrations (`superaligned install` still works as an old name of `connect`).

Other Streamable HTTP MCP clients connect directly to `http://127.0.0.1:8787/mcp?tools=core`, which lists the eight tools an agent needs (`http://127.0.0.1:8787/mcp` lists all of them, see [tools.md](tools.md#mcp-tools)):

```json
{
  "mcpServers": {
    "superaligned": {
      "type": "http",
      "url": "http://127.0.0.1:8787/mcp?tools=core"
    }
  }
}
```

MCP clients receive protocol-level `InitializeResult.instructions` (MCP `2025-11-25`), tool titles and annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), and reusable MCP prompts (`memory-brief`, `capture-decision`, `record-correction`) alongside the tools. For automatic prompt context injection, one-time session orientation, mid-turn curated injection on `PreToolUse` / `tool.requested`, per-session deduplication, and background session capture over ACLP, run [superaligned-worker](worker.md) (managed automatically by `superaligned start` and changed with `superaligned config`).

## Importing what you already have

`superaligned import` reads OpenClaw memories and sessions, the memory Claude Code keeps on this computer, ChatGPT and Claude data exports, Obsidian vaults, CLAUDE.md, AGENTS.md, Cursor rules and SKILL.md files, markdown and text files, and pack files from `superaligned export --pack`. Pass `--dry-run` to see what would be imported, or `--graph ops` to choose the graph:

```bash
superaligned import openclaw
superaligned import openclaw --dry-run
superaligned import claude-memory
superaligned import chatgpt ~/Downloads/conversations.json
superaligned import obsidian ~/notes --graph ops
superaligned import notes.md runbook.md
```

Sessions of chats in Superaligned Desktop are skipped, because the app sends them for learning itself.

## From the command line

An agent with a shell and no MCP client gets the same capabilities from `superaligned` itself, with `recall`, `search`, `remember`, `correct`, `forget`, `list` and `show`, which need no JSON. `recall` prints only the memories by default (pass `--json` for the full response, with the active schema and dates); `graph` commands print their JSON result. [tools.md](tools.md) lists every MCP tool and built-in CLI command with its HTTP route.

```bash
superaligned recall "How do we deploy services?" --project backend
superaligned recall "Who owns the billing service?" --principal person:alice
superaligned recall "How do we deploy services?" --min-relevance 0.3 --strict-workspace=false
superaligned recall "How do we deploy services?" --json
superaligned recall "How do we deploy services?" --trace
superaligned remember "Deploy services with rolling updates." --type procedure --about service:api --project backend
superaligned list --about service:api --limit 10
superaligned correct mem-1 "Deploy services with blue-green cutovers."
superaligned show mem-1 --related
superaligned graph create ops --use
superaligned graph use ops
superaligned graph show
superaligned search "rolling updates" --limit 5
superaligned graph apply '[{"op":"write","content":"Deploy services with rolling updates.","category":"procedure","origin":"explicit"}]'
superaligned graph --help
superaligned graph apply --help
```

- `config show` inspects worker toggles and curator settings; `graph create --use`, `graph use`, and `graph current` manage the active graph; `graph stats` prints node and edge counts by type; and `--help` lists available subcommands and arguments.

- Arguments are the tool's own, as `--kebab-case` flags; required ones other than `graph` may be given positionally, in order. `graph get` and `graph delete` also accept an optional positional graph name.
- Graph selection precedence: `--graph <name>`, then `SUPERALIGNED_GRAPH`, then `~/.superaligned/graph` (set via `superaligned graph use <name>` or `superaligned graph create <name> --use`), then `default`. Deleting the active graph resets `~/.superaligned/graph` back to `default`.
- Array and object values take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`. `--input` passes every argument as one JSON object.
- The server comes from `--url`, then `SUPERALIGNED_URL`, then `--config`, then active Personal Cloud mode (`~/.superaligned/cloud.json`, toggled with `superaligned use cloud|local`), then `config.toml`, then `http://127.0.0.1:8787`. For self-hosted authenticated servers, set `SUPERALIGNED_TOKEN`; Personal Cloud uses the `superaligned login` session.
- A failed call prints the tool's error and exits 1.

`--trace` on a recall returns `trace.walk`: each node the recall reached, with its score, hop count, and the node and edge kind it was reached from, next to the lexical seeds, what was dropped and why, and the final ranking.
