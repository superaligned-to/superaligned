# Agents and MCP

`bfm install <target>` registers BFM as an MCP server for `claude-code`, `cursor`, `gemini-cli`, `codex` (`[mcp_servers.bfm]` in `~/.codex/config.toml`) or `opencode` (`mcp.servers.bfm` in `~/.config/opencode/opencode.json`), and writes the server URL to `~/.bfm/harness.toml`; `--dry-run` previews it. Other MCP clients, such as Claude Desktop, launch the bridge:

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

MCP is also served at `http://127.0.0.1:8787/mcp`. MCP clients call recall as a tool. For context injected before each prompt over ACLP, run [bfm-worker](worker.md).

## From the command line

An agent with a shell and no MCP client gets the same tools from `bfm` itself. Every MCP tool is a command: the tool name with spaces for underscores, and `recall` as the short form of `recall_run`. Each command calls the running server and prints the tool's JSON result. [tools.md](tools.md) lists every tool with its command and HTTP route.

```bash
bfm recall "How do we ship Orbit?" --with-memories
bfm recall "How do we ship Orbit?" --trace          # seeds, graph walk, ranking, selection
bfm graph search lexical "Orbit Coolify" --limit 5
bfm graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
bfm graph query --type project --where '{"status":"active"}'
bfm graph traverse mem-1,mem-2 --max-hops 2
bfm graph node get mem-1
bfm tools                                            # every command
bfm graph apply --help                              # its arguments
```

- Arguments are the tool's own, as `--kebab-case` flags; required ones other than `graph` may be given positionally, in order. `--graph` defaults to `default`.
- Array and object values take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`. `--json` passes every argument as one object.
- The server comes from `--url`, then `BFM_URL` or `~/.bfm/harness.toml`, then `bfm.toml`, then `http://127.0.0.1:8787`; the token from `--token`, `BFM_TOKEN`, or `harness.toml`.
- A failed call prints the tool's error and exits 1.

`--trace` on a recall returns `trace.walk`: each node the recall reached, with its score, hop count, and the node and edge kind it was reached from, next to the lexical and vector seeds, what was dropped and why, and the final ranking.
