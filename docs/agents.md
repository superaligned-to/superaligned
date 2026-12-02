# Agents and MCP

`superaligned connect <target>` registers Superaligned as an MCP server (`superaligned`, while also recognizing legacy `bfm` and `memory` entries without creating duplicates) for `claude-code`, `claude-desktop`, `openclaw` (`mcp.servers.superaligned` in `~/.openclaw/openclaw.json`), `codex` (`[mcp_servers.superaligned]` in `~/.codex/config.toml`), `cursor`, `opencode` (`mcp.servers.superaligned` in `~/.config/opencode/opencode.json`), or `gemini-cli`, and writes the server URL (and optional `--token`) to `~/.superaligned/harness.toml` (mode `600`, preserving an existing token when `--token` is omitted); `--dry-run` previews it, and `superaligned disconnect <target>` removes it (`install` and `uninstall` remain supported as aliases). Other MCP clients launch the stdio bridge:

```json
{
  "mcpServers": {
    "superaligned": {
      "type": "stdio",
      "command": "/absolute/path/to/superaligned",
      "args": ["mcp-bridge"]
    }
  }
}
```

MCP is also served at `http://127.0.0.1:8787/mcp`. MCP clients call recall as a tool. For context injected before each prompt over ACLP, run [bfm-worker](worker.md).

## From the command line

An agent with a shell and no MCP client gets the same tools from `superaligned` itself (`bfm` remains available as a compatibility alias). Every MCP tool is a command: the tool name with spaces for underscores, and `recall` as the short form of `recall_run`. `recall` prints formatted memories by default (pass `--json` for the raw JSON response); `graph` commands print their JSON result. [tools.md](tools.md) lists every tool with its command and HTTP route.

```bash
superaligned recall "How do we ship Orbit?"
superaligned recall "How do we ship Orbit?" --json
superaligned recall "How do we ship Orbit?" --trace          # seeds, graph walk, ranking, selection
superaligned graph search lexical "Orbit Coolify" --limit 5
superaligned graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
superaligned graph query --type project --where '{"status":"active"}'
superaligned graph traverse mem-1,mem-2 --max-hops 2
superaligned graph node get mem-1
superaligned graph --help                                     # every graph command
superaligned graph apply --help                               # its arguments
```

- Arguments are the tool's own, as `--kebab-case` flags; required ones other than `graph` may be given positionally, in order. `--graph` defaults to `default`.
- Array and object values take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`. `--input` passes every argument as one JSON object.
- The server comes from `--url`, then `BFM_URL` or `~/.superaligned/harness.toml`, then `bfm.toml`, then `http://127.0.0.1:8787`; the token from `--token`, `BFM_TOKEN`, or `harness.toml`.
- A failed call prints the tool's error and exits 1.

`--trace` on a recall returns `trace.walk`: each node the recall reached, with its score, hop count, and the node and edge kind it was reached from, next to the lexical seeds, what was dropped and why, and the final ranking.
