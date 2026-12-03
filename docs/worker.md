# bfm-worker

`bfm-worker` is a background capture and extraction daemon built on top of the public Superaligned HTTP API. It listens to agent harnesses over ACLP, answers prompts with recalled context, buffers each session, and hands it to an extraction agent that updates the graph through the engine's MCP tools. The engine itself has no worker-specific routes, settings, or coupling, while the `superaligned` CLI manages the worker alongside the server through `superaligned service` and `superaligned worker`. Anything the worker does, another client could do with the same public API.

```text
harness ──ACLP──▶ bfm-worker ──HTTP API──▶ superaligned (bfm-engine)
                    │  recall on input.submitted
                    │  session buffer + spool
                    └─ agent (openai | harness CLI) ──MCP /mcp──▶ graph tools
                       passthrough ──────────────────────────────▶ apply
```

## Run and manage

When `bfm-worker` is installed beside `superaligned` or on `PATH`, `superaligned service install` installs and starts both the engine (`bfm.service` / `com.superaligned.bfm.server`) and the worker (`bfm-worker.service` / `com.superaligned.bfm.worker`) together. `superaligned service status`, `restart`, and `uninstall` manage both services in lockstep.

Use the `superaligned worker` commands to configure, inspect, and operate the worker:

```sh
superaligned worker setup               # interactive or flag-driven LLM provider setup
superaligned worker status              # show config, live health, provider, and spool queues
superaligned worker check               # verify worker config, engine, daemon, and provider
superaligned worker logs --lines 100    # print recent worker log lines
superaligned worker retry               # re-queue failed turns back into the active spool
```

You can also run `bfm-worker` directly in the foreground or under your own service manager:

```sh
bfm-worker
```

It reads `~/.superaligned/worker.toml`, binds ACLP on `127.0.0.1:<aclp_port>`, replays the spool, and runs until SIGTERM or Ctrl-C. A standalone systemd user unit:

```ini
# ~/.config/systemd/user/bfm-worker.service
[Unit]
Description=bfm-worker
After=bfm.service

[Service]
ExecStart=%h/.local/bin/bfm-worker --config %h/.superaligned/worker.toml
Restart=on-failure

[Install]
WantedBy=default.target
```

A launchd agent is the same idea: `ProgramArguments` = the binary with `--config`, `KeepAlive` = `SuccessfulExit: false`.

## Connect a harness

Use `superaligned connect` to wire both Streamable HTTP MCP and zero-Node Rust ACLP hooks (27 ACLP hook harnesses and 20 MCP clients, 31 connectable harnesses total):

```sh
superaligned connect --list               # inspect all 31 harnesses and connection status
superaligned connect --all                # connect every detected harness
superaligned connect claude-code          # connect one harness (MCP + ACLP hook)
superaligned connect codex --dry-run      # preview edits without writing files
```

`bfm-worker install` also installs zero-Node Rust ACLP hooks directly via `aclp-hooks` (no Node.js or `npx` required) and registers the worker in `~/.config/aclp/servers.json`:

```sh
bfm-worker install claude-code            # install the ACLP hook and register bfm-worker
bfm-worker install codex --dry-run        # print planned changes only
```

## Verify the provider

```sh
superaligned worker check                 # checks config, engine, daemon, and provider
bfm-worker --check                        # run the standalone worker provider probe
```

`bfm-worker --check` prints the provider, checks that `<server_url>/mcp` lists the eight extraction graph tools, then gives the agent one read-only task: call `graph_ontology_get` on `default`. Prints `verified: ...` and exits 0, or `failed: <error>` and exits 1. It writes nothing and needs the engine running but not ACLP. With `passthrough` only the tool listing is checked.

## Import documents and OpenClaw history

Use `superaligned import` to backfill an existing OpenClaw workspace (markdown memory files and session history, checkpointed in `import-state.json`) or standalone documents:

```sh
superaligned import openclaw              # backfill ~/.openclaw into the active graph
superaligned import openclaw --dry-run    # preview discovered files and sessions
superaligned import runbooks/payments.md notes.md --graph ops
```

You can also invoke the worker's document importer directly:

```sh
bfm-worker import --graph ops runbooks/payments.md notes.md
cat notes.md | bfm-worker import -
```

Each file is split on paragraphs into chunks of up to 4000 characters. The agent gets one run per chunk; `passthrough` writes each chunk as a memory with its path as `document_ref`.

## Configuration

```toml
# ~/.superaligned/worker.toml
server_url = "http://127.0.0.1:8787"
token = "..."                    # when the engine runs with auth_mode = "tokens"
aclp_port = 8788
state_dir = "~/.superaligned/worker"
idle_flush_ms = 30000

provider = "claude-code"         # passthrough, openai, claude-code, codex, opencode, antigravity, pi, plasma, gemini, cursor, amp, goose, copilot
llm_model = "sonnet"             # optional for a harness CLI, required for openai
llm_base_url = "https://api.openai.com/v1"   # openai only
llm_api_key = "sk-..."                       # openai only
harness_bin = "/opt/bin/claude"              # optional harness CLI path

[graphs.ops]
instructions = "Track P0/P1 incidents and affected services."
```

| Key                   | Default                  | Flag / environment                                          |
| --------------------- | ------------------------ | ----------------------------------------------------------- |
| config file           | `~/.superaligned/worker.toml` | `--config`, `SUPERALIGNED_WORKER_CONFIG`               |
| `server_url`          | `http://127.0.0.1:8787`  | `--server`, `--server-url`, `SUPERALIGNED_URL`              |
| `token`               | none                     | `--token`, `SUPERALIGNED_TOKEN`                             |
| `aclp_listen_address` | `127.0.0.1`              | `--listen`, `--aclp-listen-address`                         |
| `aclp_port`           | `8788`                   | `--port`, `--aclp-port`                                     |
| `aclp_token`          | none                     | `--aclp-token`, `SUPERALIGNED_WORKER_TOKEN`                 |
| `state_dir`           | `~/.superaligned/worker` | `--state-dir`                                               |
| `idle_flush_ms`       | `30000`                  | `--idle-flush-ms`                                           |
| `default_graph`       | `default`                | `--default-graph`, `SUPERALIGNED_GRAPH`                     |
| `allow_dm_in_groups`  | `false`                  | `--allow-dm-in-groups`                                      |
| `provider`            | `passthrough`            | `--provider`, `SUPERALIGNED_PROVIDER`                       |
| `llm_model`           | none                     | `--llm-model`, `SUPERALIGNED_LLM_MODEL`                     |
| `llm_base_url`        | none                     | `--llm-base-url`, `SUPERALIGNED_LLM_BASE_URL`               |
| `llm_api_key`         | none                     | `--llm-api-key`, `SUPERALIGNED_LLM_API_KEY`                 |
| `harness_bin`         | the CLI on `PATH`        | `--harness-bin`                                             |
| `[graphs.<g>]`        | none                     | `--graph-instructions <g>=<text>`                           |

Flags override the minimal `SUPERALIGNED_*` environment variables (`SUPERALIGNED_WORKER_CONFIG`, `SUPERALIGNED_URL`, `SUPERALIGNED_TOKEN`, `SUPERALIGNED_WORKER_TOKEN`, `SUPERALIGNED_GRAPH`, `SUPERALIGNED_PROVIDER`, `SUPERALIGNED_LLM_MODEL`, `SUPERALIGNED_LLM_BASE_URL`, `SUPERALIGNED_LLM_API_KEY`), which override `~/.superaligned/worker.toml`. Put listener, spool, routing (`[agent_graphs]`, `[workspaces]`), `allow_dm_in_groups`, and `[graphs.<g>]` settings in `worker.toml` or CLI flags. An unknown key in `worker.toml` is an error. Session turns go to `default_graph` unless matched by `[agent_graphs]` or `[workspaces]` in `worker.toml`.

## Extraction agent

When a session is due, the worker renders its turns as a transcript (`[at role in workspace] content`, in order) and gives it to an agent together with the target graph, that graph's `instructions`, and the session key. A transcript over 24,000 characters is cut into parts, one agent run each. The system prompt tells the agent to keep durable facts, decisions, preferences, corrections, and people, projects and services as entities; to skip chatter, tool noise and secrets; to read the ontology and search the graph before writing; to link to existing nodes and correct them rather than add duplicates; and to write with `graph_apply`.

The agent works the graph only through these MCP tools on `<server_url>/mcp`, with `token` as the bearer:

`graph_ontology_get`, `graph_search_lexical`, `graph_query`, `graph_node_get`, `graph_nodes_list`, `graph_edges_list`, `graph_traverse`, `graph_apply`

Erase, delete, and admin tools are never offered. A run succeeds when it ends cleanly; its final text is ignored.

| Provider      | How the tools are wired                                                                                                                             |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `openai`      | The worker runs the loop: `tools/list` filtered to the allowlist becomes Chat Completions `tools`; each call goes to `tools/call`; up to 24 rounds. |
| `claude-code` | `claude -p` with a generated `--mcp-config`, `--strict-mcp-config`, `--allowedTools mcp__bfm__<tool>`, `--tools ""`, hooks disabled.                |
| `codex`       | `codex exec --ignore-user-config` with `-c mcp_servers.bfm.url`, `enabled_tools`, auto-approval, and the token through `bearer_token_env_var`.      |
| `opencode`    | `opencode run` with `OPENCODE_CONFIG_CONTENT` adding the `bfm` server and permissions that deny everything but `bfm_<tool>`.                        |
| `antigravity` | `agy -p --sandbox --output-format stream-json` with a temporary `.agents/mcp_config.json` pointing to the `bfm` HTTP MCP server.                    |
| `pi`          | `pi -p --mode json --no-session --no-tools --no-extensions -e <dir>/bfm-tools.mjs` bridging only the allowlisted graph tools over MCP.              |
| `plasma`      | `plasma run --dir <dir> --archived --json -` with a temporary `.plasma/config.toml` allowlisting `[mcp.bfm]` tools and passing the token via env.   |
| `gemini`      | `gemini --output-format stream-json --approval-mode yolo --allowed-mcp-server-names bfm` with a temporary `.gemini/settings.json` disabling core tools. |
| `cursor`      | `agent -p --output-format stream-json --force` with a temporary `.cursor/mcp.json` pointing to the `bfm` HTTP MCP server.                           |
| `amp`         | `amp -x --stream-json --dangerously-allow-all --mcp-config <dir>/mcp.json` pointing to the `bfm` HTTP MCP server.                                   |
| `goose`       | `goose run --no-session --output-format stream-json --with-remote-extension <url> -i -` connecting directly to the `bfm` MCP endpoint.               |
| `copilot`     | `copilot --output-format json --disable-builtin-mcps --additional-mcp-config @<dir>/mcp.json --allow-tool bfm` scoped to the allowlisted tools.     |
| `passthrough` | No model: each turn is written as a `fact` memory through `/v1/graphs/{graph}/apply`.                                                               |

A harness CLI runs headless, one process per run, in an empty temporary directory, with its built-in tools disabled and BFM secrets removed from its environment.

## Session buffer

Turns are appended to `<state_dir>/spool.jsonl`, one JSON object per line: `{"session", "id", "role", "content", "at", "workspace"?}`. On start the worker replays the file and rewrites it without any torn last line. A session is extracted when the harness sends `session.ended` or after `idle_flush_ms` without a new turn; once every turn is written the session is dropped from the file. A failed run leaves the session in the spool and is retried on the next pass; after three failures its turns move to `<state_dir>/failed.jsonl`.

## Embedding in an application

The crate is a library as well as a binary:

```rust
bfm_worker::run(cfg, shutdown).await?;            // binds 127.0.0.1:<aclp_port>
bfm_worker::serve(cfg, listener, shutdown).await?; // uses a listener you bound
bfm_worker::import(&cfg, "ops", &paths).await?;
```
