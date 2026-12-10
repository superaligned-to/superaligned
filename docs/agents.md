# Agents and MCP

`superaligned connect` supports **31 agent harnesses** out of the box across Streamable HTTP MCP and zero-Node Rust ACLP lifecycle hooks. Run `superaligned connect --list` (or `--list --json`) to inspect all 31 harnesses and see which ones are detected or connected on your machine, `superaligned connect --all` to wire every detected harness, or `superaligned connect <target>` for a single harness.

## Supported harnesses and plugins

- **26 Streamable HTTP MCP clients**: `claude-code`, `openclaw`, `codex`, `cursor`, `opencode`, `gemini-cli`, `plasma`, `antigravity`, `droid`, `goose`, `cline-cli`, `roo-code`, `windsurf`, `zed`, `copilot-cli`, `openhands`, `moltis`, `continue`, `zeroclaw`, `picoclaw`, `hermes`, `amp`, `kiro-cli`, `devin-cli`, `qwen-code`, and `omp`. `connect` registers `http://127.0.0.1:8787/mcp` (or your Personal Cloud URL) directly while recognizing and replacing legacy `bfm`, `memory`, and `mcp-bridge` entries without creating duplicates.
- **27 zero-Node ACLP hook harnesses**: `claude-code`, `codex`, `opencode`, `pi`, `omp`, `openclaw`, `hermes`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli`, `devin-cli`, `qwen-code`, `droid`, `antigravity`, `openhands`, `moltis`, `continue`, `auggie`, `goose`, `windsurf`, `crush`, `claude-desktop`, `chatgpt-desktop`, and `zed`. Installed directly in Rust via `aclp-hooks` (no Node.js or `npx` required) so [superaligned-worker](worker.md) emits a one-time session-start orientation block (re-emitted after compaction, toggleable via `session-instructions`), injects workspace-scoped recalled context before prompts, delivers mid-turn curated context on `PreToolUse` / `tool.requested` and tool hooks, and extracts durable memories in the background. Pass `--mcp-only` to configure MCP without ACLP hooks.
- **Managed harness memory rules**: `superaligned connect` also installs concise, restraint-first memory usage rules for harnesses that support global rules or plugins (`claude-code`, `cursor`, `antigravity`, `opencode`, `roo-code`, `kiro-cli`, `continue`, `cline-cli`, `codex`, `gemini-cli`, `goose`, `copilot-cli`) using standalone modular drop-in files or cleanly fenced `<!-- superaligned:start/end -->` blocks so user-authored `CLAUDE.md` / `AGENTS.md` content is never overwritten. Pass `--no-instructions` to opt out; `superaligned disconnect` removes managed files and fenced blocks cleanly.
- **Native memory plugins**: [`@superaligned/openclaw`](../plugins/openclaw/README.md) for OpenClaw exclusive memory slot or companion mode, and [`superaligned-hermes`](../plugins/hermes/README.md) as a native Python `MemoryProvider` for Hermes Agent.
- **STDIO MCP bridge (`superaligned mcp`)**: `superaligned mcp [harness]` bridges newline-delimited STDIO JSON-RPC 2.0 traffic to `/mcp` for desktop and editor hosts that require a local STDIO command (`claude-desktop`, `chatgpt-desktop`, `zed`, or any STDIO-only MCP client).

For self-hosted authenticated servers, set `SUPERALIGNED_TOKEN` in the environment before running `connect` so the bearer header is written into the harness config without putting secrets in shell history. Pass `--dry-run` to preview changes, and run `superaligned disconnect <target>` or `superaligned disconnect --all` to remove registrations (`install` and `uninstall` remain supported as aliases).

Other Streamable HTTP MCP clients connect directly to `http://127.0.0.1:8787/mcp`:

```json
{
  "mcpServers": {
    "superaligned": {
      "type": "http",
      "url": "http://127.0.0.1:8787/mcp"
    }
  }
}
```

MCP clients receive protocol-level `InitializeResult.instructions` (MCP `2025-11-25`), tool titles and annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), and reusable MCP prompts (`memory-brief`, `capture-decision`, `record-correction`) alongside the 23 elemental tools. For automatic prompt context injection, one-time session orientation, mid-turn curated injection on `PreToolUse` / `tool.requested`, per-session deduplication, and background session capture over ACLP, run [superaligned-worker](worker.md) (managed automatically by `superaligned service install` and tuned via `superaligned config`).

## Backfilling existing memories

Import existing OpenClaw workspace markdown files and session transcripts (or standalone local documents) into Superaligned:

```bash
superaligned import openclaw                  # backfill ~/.openclaw into the active graph
superaligned import openclaw --dry-run        # preview files and sessions without importing
superaligned import openclaw --graph ops      # import into a specific graph
superaligned import notes.md runbook.md       # import standalone markdown or text files
```

## From the command line

An agent with a shell and no MCP client gets the same capabilities from `superaligned` itself, including structured ergonomic commands (`recall`, `remember`, `memory`, `entity`, `config`) that avoid hand-crafting raw JSON, plus low-level `graph` commands. `recall` prints formatted memories by default (pass `--json` for the raw JSON response); `graph` commands print their JSON result. [tools.md](tools.md) lists every MCP tool and built-in CLI command with its HTTP route.

```bash
superaligned recall "How do we deploy services?" --workspace backend
superaligned recall "Who owns the billing service?" --principal person:alice
superaligned recall "How do we deploy services?" --min-relevance 0.3 --strict-workspace=false
superaligned recall "How do we deploy services?" --json
superaligned recall "How do we deploy services?" --trace        # seeds, graph walk, ranking, selection
superaligned remember "Deploy services with rolling updates." --type procedure --about service:api --workspace backend
superaligned memory list --about service:api --limit 10
superaligned memory correct mem-1 "Deploy services with blue-green cutovers."
superaligned entity add project backend --attr owner=platform
superaligned config show                                        # inspect worker toggles and curator settings
superaligned graph create ops --use                             # create a graph and make it active
superaligned graph use ops                                      # switch active graph
superaligned graph current                                      # print active graph name
superaligned graph stats                                        # node and edge counts by type
superaligned graph search lexical "rolling updates" --limit 5
superaligned graph apply '[{"op":"write","content":"Deploy services with rolling updates.","category":"procedure"}]'
superaligned graph query --type project --where '{"status":"active"}'
superaligned graph traverse mem-1,mem-2 --max-hops 2
superaligned graph node get mem-1
superaligned graph --help                                       # every graph command
superaligned graph apply --help                                 # its arguments
```

- Arguments are the tool's own, as `--kebab-case` flags; required ones other than `graph` may be given positionally, in order. `graph get` and `graph delete` also accept an optional positional graph name.
- Graph selection precedence: `--graph <name>`, then `SUPERALIGNED_GRAPH`, then `~/.superaligned/graph` (set via `superaligned graph use <name>` or `superaligned graph create <name> --use`), then `default`. Deleting the active graph resets `~/.superaligned/graph` back to `default`.
- Array and object values take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`. `--input` passes every argument as one JSON object.
- The server comes from `--url`, then `SUPERALIGNED_URL`, then `--config` / `config.toml`, then `http://127.0.0.1:8787`. For authenticated servers, set `SUPERALIGNED_TOKEN`.
- A failed call prints the tool's error and exits 1.

`--trace` on a recall returns `trace.walk`: each node the recall reached, with its score, hop count, and the node and edge kind it was reached from, next to the lexical seeds, what was dropped and why, and the final ranking.
