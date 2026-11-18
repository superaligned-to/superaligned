# Agents, ACLP and MCP

`bfm install <target>` wires `claude-code`, `codex`, `opencode`, `openclaw`, `omp`, `cursor`, `gemini-cli`, `copilot-cli`, `kiro-cli`, `amp`, `cline-cli` or `devin-cli`. MCP-only clients such as Claude Desktop launch the bridge:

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

MCP is also served at `http://127.0.0.1:8787/mcp`. MCP clients call recall as a tool; automatic context before each prompt needs an ACLP hook.

## ACLP

[ACLP](https://github.com/superaligned-to/aclp), the Agent Context Lifecycle Protocol, is a small JSON-RPC protocol. A harness reports lifecycle events to a server and waits for its answer where it can pause. A harness installs one ACLP hook, which sends each event to every registered server. BFM is an ACLP server: it captures events and answers the input event with context before the model sees the prompt.

ACLP recall gives embeddings one second. If embeddings are slow or unavailable, BFM falls back to keyword and graph recall, which may return no context.

```http
POST /aclp HTTP/1.1
{"jsonrpc": "2.0", "id": "input-1", "method": "input.submitted",
 "params": {"sessionId": "session-1", "content": [{"type": "text", "text": "Create a TypeScript class."}]}}
```

```http
HTTP/1.1 200 OK
{"jsonrpc": "2.0", "id": "input-1", "result": {"context": ["Prefer plain functions over classes."]}}
```

`bfm install <host>` installs the hook with `aclp install <host>` and registers BFM (port 8788) with `aclp server add`. It needs Node.js 22+ and `aclp` or `npx`; `--dry-run` previews it.
