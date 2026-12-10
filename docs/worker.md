# superaligned-worker

`superaligned-worker` is a background capture, curation, and extraction daemon built on top of the public Superaligned HTTP API. It listens to agent harnesses over ACLP, answers prompts with workspace-scoped, threshold-filtered, deduplicated recalled context, optionally runs an async context curator that delivers grounded mid-turn guidance on `tool.requested` (`PreToolUse`) and tool hooks, buffers each session, and hands it to an extraction agent that updates the graph through the engine's MCP tools. The engine itself has no worker-specific routes, settings, or coupling, while the `superaligned` CLI manages the worker alongside the server through `superaligned service`, `superaligned worker`, and `superaligned config`. Anything the worker does, another client could do with the same public API.

```text
harness ──ACLP──▶ superaligned-worker ──HTTP API──▶ superaligned
                    │  input.submitted: recall (strict_workspace, min_relevance, session_dedup)
                    │  async curator: out-of-band recall + LLM synthesis ─▶ session outbox
                    │  mid-turn drain: tool.requested (PreToolUse) / tool.finished / re-invoke
                    │  session buffer + spool
                    └─ agent (openai | harness CLI) ──MCP /mcp──▶ graph tools
                       passthrough ──────────────────────────────▶ apply
```

## Run and manage

When `superaligned-worker` is installed beside `superaligned` or on `PATH`, `superaligned service install` installs and starts both the engine (`superaligned.service` / `com.superaligned.server`) and the worker (`superaligned-worker.service` / `com.superaligned.worker`) together. `superaligned service status`, `restart`, and `uninstall` manage both services in lockstep.

Use `superaligned worker` and `superaligned config` to configure, toggle features, inspect, and operate the worker:

```sh
superaligned worker setup               # interactive or flag-driven provider and feature setup
superaligned config show                # inspect effective toggles, curator settings, and live daemon state
superaligned config enable curator --restart
superaligned config set min-relevance 0.5 --restart
superaligned worker status              # show config, live health, curator metrics, and spool queues
superaligned worker check               # verify worker config, engine, daemon, and provider
superaligned worker logs --lines 100    # print recent worker log lines
superaligned worker retry               # re-queue failed turns back into the active spool
```

`superaligned config` edits `~/.superaligned/worker.toml` (worker retrieval, curator, and learning toggles) and `~/.superaligned/config.toml` (engine `[embeddings]` and `[learning]` settings) in place while preserving existing tables and comments (`--config <path>` / `--worker-config <path>` override file paths, `--restart` restarts the affected service(s) after saving, and API keys are written with mode `600` and never printed):

- `superaligned config [show] [--json]` — print effective worker and engine feature toggles, `[curator]`, `[embeddings]`, `[learning]`, environment overrides, and live daemon drift.
- `superaligned config enable|disable <feature> [--restart]` — toggle `curator` (`async-curator`), `mid-turn` (`mid-turn-injection`), `dedup` (`session-dedup`), `strict-workspace` (`workspace-scoping`), `relevance-threshold` (`min-relevance`), `dm-in-groups` (`allow-dm-in-groups`), `embeddings`, `learning`, `learning-corrections`, `learning-corroboration`, `learning-consolidation`, or `learning-decay`.
- `superaligned config set <key> <value> [--restart]` — set validated top-level, `curator.*`, `embeddings.*`, or `learning.*` keys (kebab-case or snake_case).
- `superaligned config reset <key> [--restart]` — remove a key so its default applies.

You can also run `superaligned-worker` directly in the foreground or under your own service manager:

```sh
superaligned-worker
```

It reads `~/.superaligned/worker.toml`, binds ACLP on `127.0.0.1:<aclp_port>`, replays the spool, and runs until SIGTERM or Ctrl-C. A standalone systemd user unit:

```ini
# ~/.config/systemd/user/superaligned-worker.service
[Unit]
Description=superaligned-worker
After=superaligned.service

[Service]
ExecStart=%h/.local/bin/superaligned-worker --config %h/.superaligned/worker.toml
Restart=on-failure

[Install]
WantedBy=default.target
```

A launchd agent is the same idea: `ProgramArguments` = the binary with `--config`, `KeepAlive` = `SuccessfulExit: false`.

## Connect a harness

Use `superaligned connect` to wire both Streamable HTTP MCP and zero-Node Rust ACLP hooks (27 ACLP hook harnesses and 26 MCP clients, 31 connectable harnesses total):

```sh
superaligned connect --list               # inspect all 31 harnesses and connection status
superaligned connect --all                # connect every detected harness
superaligned connect claude-code          # connect one harness (MCP + ACLP hook)
superaligned connect codex --dry-run      # preview edits without writing files
```

`superaligned-worker install` also installs zero-Node Rust ACLP hooks directly via `aclp-hooks` (no Node.js or `npx` required) and registers the worker in `~/.config/aclp/servers.json`:

```sh
superaligned-worker install claude-code            # install the ACLP hook and register superaligned-worker
superaligned-worker install codex --dry-run        # print planned changes only
```

## Verify the provider

```sh
superaligned worker check                 # checks config, engine, daemon, and provider
superaligned-worker --check               # run the standalone worker provider probe
```

`superaligned-worker --check` prints the provider, checks that `<server_url>/mcp` lists the six extraction graph tools, then gives the agent one read-only task: call `ontology_get` on `default`. Prints `verified: ...` and exits 0, or `failed: <error>` and exits 1. It writes nothing and needs the engine running but not ACLP. With `passthrough` only the tool listing is checked.

## Import documents and OpenClaw history

Use `superaligned import` to backfill an existing OpenClaw workspace (markdown memory files and session history, checkpointed in `import-state.json`) or standalone documents:

```sh
superaligned import openclaw              # backfill ~/.openclaw into the active graph
superaligned import openclaw --dry-run    # preview discovered files and sessions
superaligned import runbooks/payments.md notes.md --graph ops
```

You can also invoke the worker's document importer directly:

```sh
superaligned-worker import --graph ops runbooks/payments.md notes.md
cat notes.md | superaligned-worker import -
```

Each file is split on paragraphs into chunks of up to 16,000 characters. The agent gets one run per chunk; `passthrough` writes each chunk as a memory with its path as `document_ref`.

## Configuration

```toml
# ~/.superaligned/worker.toml
server_url = "http://127.0.0.1:8787"
token = "..."                    # when the engine runs with auth_mode = "tokens"
aclp_port = 8788
state_dir = "~/.superaligned/worker"
idle_flush_ms = 30000
max_concurrency = 4              # optional (defaults: 4 harness CLI, 8 openai/passthrough)

# Smart retrieval & injection defaults
inject_max_items = 4
inject_max_tokens = 600
mid_turn_injection = true
session_instructions = true
session_dedup = true
strict_workspace = true
min_relevance = 0.42             # omit for engine default (0.42); set 0.0 to disable

provider = "claude-code"         # passthrough, openai, claude-code, codex, opencode, antigravity, pi, plasma, gemini, cursor, amp, goose, copilot
llm_model = "sonnet"             # optional for a harness CLI, required for openai
llm_base_url = "https://api.openai.com/v1"   # openai only
llm_api_key = "sk-..."                       # openai only
harness_bin = "/opt/bin/claude"              # optional harness CLI path

[curator]
mode = "async"                   # off | async (auto-enabled when base_url + model resolve)
base_url = "https://api.openai.com/v1"       # inherits llm_base_url for provider = "openai"
model = "gpt-4.1-mini"                       # inherits llm_model for provider = "openai"
api_key = "sk-..."                           # inherits llm_api_key when base_url is inherited
timeout_ms = 8000
max_items = 3
max_tokens = 450
ttl_secs = 300
min_interval_ms = 1500
candidate_limit = 16

[learning]
enabled = true                   # master toggle for async learning behaviors
correction_detection = true      # 1-shot explicit corrections & supersession
inferred_corroboration = true    # inferred memories enter as candidate until corroborated
consolidation = true             # scheduled background consolidation pass
consolidation_interval_secs = 1800
consolidation_batch_limit = 100
corroboration_threshold = 2

[graphs.ops]
instructions = "Track P0/P1 incidents and affected services."
```

### Top-level keys

| Key                    | Default                       | Flag / environment                                                                   |
| ---------------------- | ----------------------------- | ------------------------------------------------------------------------------------ |
| config file            | `~/.superaligned/worker.toml` | `--config`, `SUPERALIGNED_WORKER_CONFIG`                                             |
| `server_url`           | `http://127.0.0.1:8787`       | `--server`, `--server-url`, `SUPERALIGNED_URL`                                       |
| `token`                | none                          | `--token`, `SUPERALIGNED_TOKEN`                                                      |
| `aclp_listen_address`  | `127.0.0.1`                   | `--listen`, `--aclp-listen-address`                                                  |
| `aclp_port`            | `8788`                        | `--port`, `--aclp-port`                                                              |
| `aclp_token`           | none                          | `--aclp-token`, `SUPERALIGNED_WORKER_TOKEN`                                          |
| `state_dir`            | `~/.superaligned/worker`      | `--state-dir`                                                                        |
| `idle_flush_ms`        | `30000`                       | `--idle-flush-ms`                                                                    |
| `max_concurrency`      | `4` (harness), `8` (API/pass) | `--concurrency`, `SUPERALIGNED_WORKER_MAX_CONCURRENCY` (`concurrency` alias in TOML) |
| `default_graph`        | `default`                     | `--default-graph`, `SUPERALIGNED_GRAPH`                                              |
| `allow_dm_in_groups`   | `false`                       | `--allow-dm-in-groups`                                                               |
| `inject_max_items`     | `4`                           | `--inject-max-items`, `SUPERALIGNED_INJECT_MAX_ITEMS`                                |
| `inject_max_tokens`    | `600`                         | `--inject-max-tokens`, `SUPERALIGNED_INJECT_MAX_TOKENS`                              |
| `mid_turn_injection`   | `true`                        | `--mid-turn-injection <bool>`, `SUPERALIGNED_MID_TURN_INJECTION`                     |
| `session_instructions` | `true`                        | `--session-instructions <bool>`, `SUPERALIGNED_SESSION_INSTRUCTIONS`                 |
| `session_dedup`        | `true`                        | `--session-dedup <bool>`, `SUPERALIGNED_SESSION_DEDUP`                               |
| `strict_workspace`     | `true`                        | `--strict-workspace <bool>`, `SUPERALIGNED_STRICT_WORKSPACE`                         |
| `min_relevance`        | unset (engine default `0.42`) | `--min-relevance <0..1>`, `SUPERALIGNED_MIN_RELEVANCE` (`0` disables threshold)      |
| `provider`             | `passthrough`                 | `--provider`, `SUPERALIGNED_PROVIDER`                                                |
| `llm_model`            | none                          | `--llm-model`, `SUPERALIGNED_LLM_MODEL`                                              |
| `llm_base_url`         | none                          | `--llm-base-url`, `SUPERALIGNED_LLM_BASE_URL`                                        |
| `llm_api_key`          | none                          | `--llm-api-key`, `SUPERALIGNED_LLM_API_KEY`                                          |
| `harness_bin`          | the CLI on `PATH`             | `--harness-bin`                                                                      |
| `[graphs.<g>]`         | none                          | `--graph-instructions <g>=<text>`                                                    |

### `[curator]` keys

| Key                       | Default                                           | Flag / environment                                                              |
| ------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------- |
| `curator.mode`            | `async` if `base_url`+`model` resolve, else `off` | `--curator-mode`, `SUPERALIGNED_CURATOR_MODE` (`worker setup --curator <mode>`) |
| `curator.base_url`        | inherits `llm_base_url` (`openai`), else none     | `--curator-base-url`, `SUPERALIGNED_CURATOR_BASE_URL`                           |
| `curator.model`           | inherits `llm_model` (`openai`), else none        | `--curator-model`, `SUPERALIGNED_CURATOR_MODEL`                                 |
| `curator.api_key`         | inherits `llm_api_key` if `base_url` inherited    | `--curator-api-key`, `SUPERALIGNED_CURATOR_API_KEY`                             |
| `curator.timeout_ms`      | `8000`                                            | `--curator-timeout-ms`                                                          |
| `curator.max_items`       | `3`                                               | `--curator-max-items`                                                           |
| `curator.max_tokens`      | `450`                                             | `--curator-max-tokens`                                                          |
| `curator.ttl_secs`        | `300`                                             | `--curator-ttl-secs`                                                            |
| `curator.min_interval_ms` | `1500`                                            | `--curator-min-interval-ms`                                                     |
| `curator.candidate_limit` | `16`                                              | `--curator-candidate-limit`                                                     |

### `[learning]` keys

| Key                                    | Default | Flag / environment                                                  |
| -------------------------------------- | ------- | ------------------------------------------------------------------- |
| `learning.enabled`                     | `true`  | `SUPERALIGNED_LEARNING_ENABLED` (`config enable\|disable learning`) |
| `learning.correction_detection`        | `true`  | `config enable\|disable learning-corrections`                       |
| `learning.inferred_corroboration`      | `true`  | `config enable\|disable learning-corroboration`                     |
| `learning.consolidation`               | `true`  | `config enable\|disable learning-consolidation`                     |
| `learning.consolidation_interval_secs` | `1800`  | `config set learning.consolidation-interval-secs <secs>`            |
| `learning.consolidation_batch_limit`   | `100`   | `config set learning.consolidation-batch-limit <n>`                 |
| `learning.corroboration_threshold`     | `2`     | `config set learning.corroboration-threshold <n>`                   |

Flags override `SUPERALIGNED_*` environment variables, which override `~/.superaligned/worker.toml`. Put listener, spool, routing (`[agent_graphs]`, `[workspaces]`), `capture_tools`, `allow_dm_in_groups`, and `[graphs.<g>]` settings in `worker.toml` or CLI flags. An unknown key in `worker.toml` is an error. Session turns go to `default_graph` unless matched by `[agent_graphs]` or `[workspaces]` in `worker.toml`.

## Retrieval, deduplication, and async context curator

On every `input.submitted` hook, the worker recalls memories from the routed graph under tight injection budgets (`inject_max_items`, `inject_max_tokens`):

- **Strict workspace scoping (`strict_workspace = true`):** restricts recall to memories in the active workspace plus global memories, preventing cross-project leakage. Group sessions remain isolated to their group scope unless `allow_dm_in_groups = true`.
- **Minimum relevance threshold (`min_relevance`, engine default `0.42`):** drops low-signal candidates rather than injecting irrelevant noise. Set `min_relevance = 0.0` (or `superaligned config disable relevance-threshold`) to disable threshold filtering.
- **Session-start orientation (`session_instructions = true`):** emits a single concise `<superaligned-memory>` orientation block on `session.started` (and once more after `context.compaction.requested`) telling the agent which workspace is active and when to call `recall`, `correct`, and `remember`. Toggle with `superaligned config disable session-instructions --restart`.
- **Per-session deduplication (`session_dedup = true`):** tracks memory IDs (and curated `source_ids`) already injected in the active session so the same memory is not repeated across turns or mid-turn hooks.
- **Async context curator (`[curator]`):** runs out-of-band after `session.started`, `input.submitted`, and captured or failed `tool.finished` signals without adding latency to the hook turn. It fetches up to `curator.candidate_limit` candidates (honoring `strict_workspace` and `min_relevance`), calls the configured OpenAI-compatible chat completions endpoint to synthesize up to `curator.max_items` concise guidance notes citing explicit candidate IDs, discards any ungrounded item, and queues results in a per-session outbox with TTL `curator.ttl_secs` and per-session cooldown `curator.min_interval_ms`.
- **Mid-turn injection (`mid_turn_injection = true`):** drains queued curator items at the next hook boundary — including `tool.requested` (`PreToolUse`), `tool.finished`, and subsequent `input.submitted` / re-invocation hooks — capped by `inject_max_items`, `inject_max_tokens`, and `curator.max_tokens`.

Inspect live feature toggles, learning configuration, and curator counters (`runs`, `queued`, `delivered`, `dropped_ungrounded`, `dropped_dedup`, `errors`, `timeouts`) via `superaligned worker status`, `superaligned config show`, or `GET http://127.0.0.1:8788/healthz`.

## Asynchronous learning and background consolidation

When `[learning]` is enabled (on by default, toggleable globally with `superaligned config disable learning --restart` or per-capability via `learning-corrections`, `learning-corroboration`, `learning-consolidation`, and `learning-decay`):

- **Explicit corrections & durable constraints (1-shot active):** extraction writes explicit user directives and corrections with `origin: "explicit"`, `status: "active"`, `scope: "user" | "workspace" | "org"`, and `supersedes: [...]` + `corrects` links so prior outdated facts are superseded while preserving `as_of` time-travel history.
- **Inferred candidate corroboration:** inferred preferences or patterns enter with `origin: "inferred"` and `status: "candidate"` and stay hidden from default recall until corroborated across distinct sessions (`corroboration_threshold`, default `2`) or explicitly confirmed. Org-level rules always require explicit evidence (never inferred from a single session).
- **Scheduled background consolidation:** when `learning.enabled` and `learning.consolidation` are both true, the worker runs a periodic background task every `learning.consolidation_interval_secs` (default `1800`s) that calls `POST /v1/internal/graphs/{graph}/consolidate` on configured graphs to corroborate/promote matching candidates, merge near-duplicate clusters into consolidated canonical memories (`derivedFrom` + `supersedes`), link unresolved contradictions (`contradicts`, with lower-ranked twins suppressed in recall), and mark expired ephemeral `moment` memories `dormant`. You can also trigger a pass manually via `superaligned consolidate [--dry-run]`.

## Extraction agent

When a session is due, the worker renders its turns as a transcript (`[at role in workspace] content`, in order) and gives it to an agent together with the target graph, that graph's `instructions`, and the session key. A transcript over 24,000 characters is cut into parts, one agent run each. The system prompt tells the agent to keep durable facts, decisions, preferences, corrections, and people, projects and services as entities; to skip chatter, tool noise and secrets; to read the ontology and search the graph before writing; to link to existing nodes and correct them rather than add duplicates; and to write with `batch`.

The agent works the graph only through these MCP tools on `<server_url>/mcp`, with `token` as the bearer:

`ontology_get`, `search`, `list`, `get`, `neighbors`, `batch`

Erase, delete, and admin tools are never offered. A run succeeds when it ends cleanly; its final text is ignored.

| Provider      | How the tools are wired                                                                                                                                          |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `openai`      | The worker runs the loop: `tools/list` filtered to the allowlist becomes Chat Completions `tools`; each call goes to `tools/call`; up to 24 rounds.              |
| `claude-code` | `claude -p` with a generated `--mcp-config`, `--strict-mcp-config`, `--allowedTools mcp__superaligned__<tool>`, `--tools ""`, hooks disabled.                    |
| `codex`       | `codex exec --ignore-user-config` with `-c mcp_servers.superaligned.url`, `enabled_tools`, auto-approval, and the token through `bearer_token_env_var`.          |
| `opencode`    | `opencode run` with `OPENCODE_CONFIG_CONTENT` adding the `superaligned` server and permissions that deny everything but `superaligned_<tool>`.                   |
| `antigravity` | `agy -p --sandbox --output-format stream-json` with a temporary `.agents/mcp_config.json` pointing to the `superaligned` HTTP MCP server.                        |
| `pi`          | `pi -p --mode json --no-session --no-tools --no-extensions -e <dir>/superaligned-tools.mjs` bridging only the allowlisted graph tools over MCP.                  |
| `plasma`      | `plasma run --dir <dir> --archived --json -` with a temporary `.plasma/config.toml` allowlisting `[mcp.superaligned]` tools and passing the token via env.       |
| `gemini`      | `gemini --output-format stream-json --approval-mode yolo --allowed-mcp-server-names superaligned` with a temporary `.gemini/settings.json` disabling core tools. |
| `cursor`      | `agent -p --output-format stream-json --force` with a temporary `.cursor/mcp.json` pointing to the `superaligned` HTTP MCP server.                               |
| `amp`         | `amp -x --stream-json --dangerously-allow-all --mcp-config <dir>/mcp.json` pointing to the `superaligned` HTTP MCP server.                                       |
| `goose`       | `goose run --no-session --output-format stream-json --with-remote-extension <url> -i -` connecting directly to the `superaligned` MCP endpoint.                  |
| `copilot`     | `copilot --output-format json --disable-builtin-mcps --additional-mcp-config @<dir>/mcp.json --allow-tool superaligned` scoped to the allowlisted tools.         |
| `passthrough` | No model: each turn is written as a `fact` memory through `/v1/graphs/{graph}/apply`.                                                                            |

A harness CLI runs headless, one process per run, in an empty temporary directory, with its built-in tools disabled and Superaligned secrets removed from its environment.

## Session buffer

Turns are appended to `<state_dir>/spool.jsonl`, one JSON object per line: `{"session", "id", "role", "content", "at", "workspace"?}`. On start the worker replays the file and rewrites it without any torn last line. A session is extracted when the harness sends `session.ended` or after `idle_flush_ms` without a new turn; once every turn is written the session is dropped from the file. A failed run leaves the session in the spool and is retried on the next pass; after three failures its turns move to `<state_dir>/failed.jsonl`.

## Embedding in an application

The crate is a library as well as a binary:

```rust
bfm_worker::run(cfg, shutdown).await?;            // binds 127.0.0.1:<aclp_port>
bfm_worker::serve(cfg, listener, shutdown).await?; // uses a listener you bound
bfm_worker::import(&cfg, "ops", &paths).await?;
```
