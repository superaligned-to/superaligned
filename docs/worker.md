# bfm-worker

`bfm-worker` is a program we ship on top of the public Superaligned HTTP API. It listens to agent harnesses over ACLP, answers prompts with recalled context, buffers each session, and hands it to an agent that updates the graph through the engine's MCP tools. The engine has no worker-specific routes, settings or behaviour, and `superaligned` does not start or manage the worker. Anything the worker does, another client could do with the same API.

```text
harness ──ACLP──▶ bfm-worker ──HTTP API──▶ superaligned (bfm-engine)
                    │  recall on input.submitted
                    │  session buffer + spool
                    └─ agent (openai | harness CLI) ──MCP /mcp──▶ graph tools
                       passthrough ──────────────────────────────▶ apply
```

## Run

```sh
bfm-worker
```

It reads `~/.superaligned/worker.toml`, binds ACLP on `127.0.0.1:<aclp_port>`, replays the spool, and runs until SIGTERM or Ctrl-C. Run it in the foreground or under your own service manager. A systemd user unit:

```ini
# ~/.config/systemd/user/bfm-worker.service
[Unit]
Description=bfm-worker

[Service]
ExecStart=%h/.local/bin/bfm-worker
Restart=on-failure

[Install]
WantedBy=default.target
```

A launchd agent is the same idea: `ProgramArguments` = the binary, `KeepAlive` = true.

## Connect a harness

```sh
bfm-worker install claude-code            # or codex, opencode, cursor, ...
bfm-worker install codex --dry-run        # print the commands only
```

This runs `aclp install <harness>` and `aclp server add bfm --url http://127.0.0.1:<aclp_port>/aclp`. It needs Node.js 22+ and the `aclp` CLI or `npx`.

## Verify the provider

```sh
bfm-worker --check
```

Prints the provider, checks that `<server_url>/mcp` lists the eight graph tools, then gives the agent one read-only task: call `graph_ontology_get` on `default`. Prints `verified: ...` and exits 0, or `failed: <error>` and exits 1. It writes nothing and needs the engine running but not ACLP. With `passthrough` only the tool listing is checked.

## Import documents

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

provider = "claude-code"         # passthrough, openai, claude-code, codex, opencode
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

Flags override the environment, which overrides the file. An unknown key in the file is an error. Session turns go to `default_graph` unless matched by `[agent_graphs]` or `[workspaces]` in `worker.toml`.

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
