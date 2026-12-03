# Agents and MCP

`superaligned connect --all` (or `superaligned connect <target>`) registers Superaligned directly over Streamable HTTP MCP (`http://127.0.0.1:8787/mcp`, while recognizing and replacing legacy `bfm`, `memory`, and `mcp-bridge` entries without creating duplicates) for `claude-code`, `openclaw`, `codex`, `cursor`, `opencode`, `gemini-cli`, `plasma`, or `antigravity`. For self-hosted authenticated servers, set `SUPERALIGNED_TOKEN` in the environment before running `connect` so the bearer header is written into the harness config without putting secrets in shell history. Pass `--dry-run` to preview changes, and run `superaligned disconnect <target>` or `superaligned disconnect --all` to remove registrations (`install` and `uninstall` remain supported as aliases). Other MCP clients connect directly over HTTP:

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

MCP is served directly at `http://127.0.0.1:8787/mcp`. MCP clients call recall as a tool. For context injected before each prompt over ACLP, run [bfm-worker](worker.md).

## From the command line

An agent with a shell and no MCP client gets the same tools from `superaligned` itself (`bfm` remains available as a compatibility alias). Every MCP tool is a command: the tool name with spaces for underscores, and `recall` as the short form of `recall_run`. `recall` prints formatted memories by default (pass `--json` for the raw JSON response); `graph` commands print their JSON result. [tools.md](tools.md) lists every tool with its command and HTTP route.

```bash
superaligned recall "How do we ship Orbit?"
superaligned recall "How do we ship Orbit?" --json
superaligned recall "How do we ship Orbit?" --trace          # seeds, graph walk, ranking, selection
superaligned graph create ops --use                           # create a graph and make it active
superaligned graph use ops                                    # switch active graph
superaligned graph current                                    # print active graph name
superaligned graph search lexical "Orbit Coolify" --limit 5
superaligned graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
superaligned graph query --type project --where '{"status":"active"}'
superaligned graph traverse mem-1,mem-2 --max-hops 2
superaligned graph node get mem-1
superaligned graph --help                                     # every graph command
superaligned graph apply --help                               # its arguments
```

- Arguments are the tool's own, as `--kebab-case` flags; required ones other than `graph` may be given positionally, in order. `graph get` and `graph delete` also accept an optional positional graph name.
- Graph selection precedence: `--graph <name>`, then `SUPERALIGNED_GRAPH`, then `~/.superaligned/graph` (set via `superaligned graph use <name>` or `superaligned graph create <name> --use`), then `default`. Deleting the active graph resets `~/.superaligned/graph` back to `default`.
- Array and object values take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`. `--input` passes every argument as one JSON object.
- The server comes from `--url`, then `SUPERALIGNED_URL` (fallback `BFM_URL`), then `--config` / `bfm.toml`, then `http://127.0.0.1:8787`. For authenticated servers, set `SUPERALIGNED_TOKEN` (fallback `BFM_TOKEN`).
- A failed call prints the tool's error and exits 1.

`--trace` on a recall returns `trace.walk`: each node the recall reached, with its score, hop count, and the node and edge kind it was reached from, next to the lexical seeds, what was dropped and why, and the final ranking.
