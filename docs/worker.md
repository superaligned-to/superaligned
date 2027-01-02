# superaligned-worker

`superaligned-worker` is a background capture, curation, and extraction daemon built on top of the public Superaligned HTTP API. It listens to agent harnesses over ACLP, answers prompts with workspace-scoped, threshold-filtered, deduplicated recalled context, optionally runs an async context curator that delivers grounded mid-turn guidance on `tool.requested` (`PreToolUse`) and tool hooks, buffers each session, and hands it to an extraction agent that updates the graph through the engine's MCP tools. The engine itself has no worker-specific routes, settings, or coupling, while the `superaligned` CLI manages the worker alongside the server through `superaligned start`, `superaligned stop`, `superaligned status`, and `superaligned config`. Anything the worker does, another client could do with the same public API.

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

When `superaligned-worker` is installed beside `superaligned` or on `PATH`, `superaligned start` installs and starts both the engine (`superaligned.service` / `com.superaligned.server`) and the worker (`superaligned-worker.service` / `com.superaligned.worker`) together. `superaligned stop`, `superaligned start --again`, `superaligned stop --remove`, and `superaligned status` cover both services.

In cloud mode, memory is in Superaligned Cloud and no local server is needed, so these commands cover only the worker. A local server that is already installed stays as it is; run `superaligned use local` first to manage it. The Superaligned desktop app runs its own worker: if a worker already answers on the port, `superaligned start` says so and installs nothing.

These commands set up the worker and show what it does:

```sh
superaligned config learning
superaligned config show
superaligned config enable helper-model --restart
superaligned config set match-strength 0.5 --restart
superaligned status
superaligned doctor
superaligned status --logs --lines 100
superaligned doctor --retry
```

- `superaligned config learning`: choose the model that learns from conversations, with questions in a terminal or with options. With memory in Superaligned Cloud, `cloud` is the recommended choice and comes first. With memory on this computer, it is an agent program (`claude-code`, `codex`, and so on).
- `superaligned config show`: print the settings a person changes most; `--all` prints every setting.
- `superaligned status --logs --lines 100`: print recent worker log lines.
- `superaligned doctor --retry`: try conversations again that could not be saved. A running worker does this itself. When it answers with an error or not in time, the command fails and leaves the files as they are. The command also works while the worker is stopped.
- `superaligned status` and `superaligned doctor`: say whether learning works, when the last session was learned, how many sessions wait or failed, the last problem, and how to fix it. Add `--verbose` to `superaligned status` (or `superaligned worker status`) to list chronically ignored memories and their cooldown state.

`superaligned config` edits `~/.superaligned/worker.toml` (worker retrieval, curator, and learning toggles) and `~/.superaligned/config.toml` (engine `[embeddings]` and `[learning]` settings) in place while preserving existing tables and comments (`--config <path>` / `--worker-config <path>` override file paths, `--restart` restarts the affected service(s) after saving, and API keys are written with mode `600` and never printed):

- `superaligned config [show] [--all] [--json]`: print about ten settings, or with `--all` every worker and engine setting, including `[curator]`, `[embeddings]` and `[learning]`. Values from the environment are marked, and a note says when the running worker still uses other settings.
- `superaligned config enable|disable <feature> [--restart]`: turn a setting on or off: `helper-model` (`curator`), `during-work` (`mid-turn`), `session-instructions`, `session-rules`, `no-repeats` (`dedup`), `this-project-only` (`strict-workspace`), `match-strength` (`relevance-threshold`), `dm-in-groups`, `embeddings`, `learning`, `learning-corrections`, `learning-confirm` (`learning-corroboration`), `learning-tidy` (`learning-consolidation`), or `learning-fade` (`learning-decay`). The older names in brackets still work, and the keys in the files keep their names.
- `superaligned config set <key> <value> [--restart]`: set the names above, other top-level, `curator.*`, `embeddings.*`, or `learning.*` keys (kebab-case or snake_case).
- `superaligned config reset <key> [--restart]`: remove a key so its default applies.

You can also run `superaligned-worker` directly in the foreground or under your own service manager:

```sh
superaligned-worker
```

It reads `~/.superaligned/worker.toml`, binds ACLP on `127.0.0.1:<aclp_port>`, replays the spool, and runs until SIGTERM or Ctrl-C. A standalone systemd user unit at `~/.config/systemd/user/superaligned-worker.service`:

```ini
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

Use `superaligned connect` to wire both Streamable HTTP MCP and zero-Node Rust ACLP hooks. Pass `--list` to see every supported agent and whether it is connected, `--all` to connect every agent it finds, `<agent>` to connect one, or `--dry-run` to preview edits without writing files:

```sh
superaligned connect --list
superaligned connect --all
superaligned connect claude-code
superaligned connect codex --dry-run
```

`superaligned-worker install` also installs zero-Node Rust ACLP hooks directly via `aclp-hooks` (no Node.js or `npx` required) and registers the worker in `~/.config/aclp/servers.json` (pass `--dry-run` to print planned changes only):

```sh
superaligned-worker install claude-code
superaligned-worker install codex --dry-run
```

## Verify the provider

Run `superaligned doctor` to verify config, engine, daemon, and provider, or `superaligned-worker --check` to run the standalone worker provider probe:

```sh
superaligned doctor
superaligned-worker --check
```

`superaligned-worker --check` prints the provider, checks that `<server_url>/mcp` lists the six core extraction graph tools, then gives the agent one read-only task: call `schema_get` on `default`. Prints `verified: ...` and exits 0, or `failed: <error>` and exits 1. It writes nothing and needs the engine running but not ACLP. With `passthrough` only the tool listing is checked, and with `cloud` only the learning state of the account.

## Learn for a Superaligned Cloud account

`superaligned-worker fetch` learns from the sessions that wait in your Superaligned Cloud account, with your own model. It asks the platform for the next session, runs it with your model, saves the memories through the platform, and asks again. It needs no engine and no `worker.toml`, and nothing has to reach it from outside. With Claude Code or Codex it also listens on a random port of `127.0.0.1` while a session is open: the program reaches the memory tools there with a key that works only for that run. The key of your model is sent only to the address of that model.

Create the command in Superaligned under **Settings > AI > Your own worker**. With an Anthropic key it is:

```sh
docker run -d --name superaligned-worker --restart unless-stopped --pull always \
  -e SUPERALIGNED_FETCH_TOKEN=sa_worker_... \
  -e ANTHROPIC_API_KEY=YOUR_KEY \
  ghcr.io/superaligned-to/superaligned-worker:latest fetch
```

Choose the model with one of these:

| Model                                                   | Settings                                                                                         |
| ------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Anthropic                                               | `ANTHROPIC_API_KEY`                                                                              |
| OpenAI                                                  | `OPENAI_API_KEY`                                                                                 |
| Any address that speaks OpenAI Chat, for example Ollama | `SUPERALIGNED_LLM_BASE_URL`, `SUPERALIGNED_LLM_MODEL` and, if needed, `SUPERALIGNED_LLM_API_KEY` |
| Claude Code or Codex, without Docker                    | `superaligned-worker fetch --provider claude-code` or `--provider codex`                         |

`SUPERALIGNED_LLM_MODEL` also changes the model for the two keys. The model must call tools and read at least 32,000 tokens; Ollama needs `OLLAMA_CONTEXT_LENGTH=32768` or more.

- `SUPERALIGNED_FETCH_TOKEN` works only for the sessions that wait, and for the memory tools while one of them is open. Removing the worker in Superaligned ends it.
- `SUPERALIGNED_FETCH_URL` is the address of the platform, by default `https://platform.superaligned.to`. It must start with `https://`; `http://` works only for this computer.
- When the worker stops, it gives an open session back at once. If the machine goes off, the session waits again after 15 minutes.
- A session counts as learned only after the model used the memory tools for it and its memories arrived. Otherwise the session is given back, for example when the answer was declined, or was cut off before anything was saved.
- A session that fails or is interrupted four times is given up. Superaligned deletes the text of a session six days after the session was made, also when it was never learned.
- When the model refuses the key, has no credit left, or does not answer, the page in Superaligned says so, and the worker tries again after at most 5 minutes.
- When the model cannot be used at all, for example because it cannot call tools, the sessions wait and the worker tries again more and more slowly, at most once an hour.

To update the worker, or to change its model or another setting, remove the container and run the command again. `docker restart` keeps the old image and the old settings.

```sh
docker stop superaligned-worker && docker rm superaligned-worker
```

## Import documents and OpenClaw history

Use `superaligned import` to backfill `~/.openclaw` into the active graph (pass `--dry-run` to preview discovered files and sessions) or import standalone documents:

```sh
superaligned import openclaw
superaligned import openclaw --dry-run
superaligned import runbooks/payments.md notes.md --graph ops
```

You can also invoke the worker's document importer directly:

```sh
superaligned-worker import --graph ops runbooks/payments.md notes.md
cat notes.md | superaligned-worker import -
```

Each file is split on paragraphs into chunks of up to 16,000 characters. The agent gets one run per chunk; `cloud` sends each chunk to Superaligned Cloud, and secrets that Superaligned recognizes are removed on this computer first; `passthrough` writes each chunk as a memory with its path as `document_ref`.

## Configuration

Example `~/.superaligned/worker.toml` (`token` is required when the engine runs with `auth_mode = "tokens"`, and `llm_base_url` / `llm_api_key` apply to `provider = "openai"`):

```toml
server_url = "http://127.0.0.1:8787"
token = "..."
aclp_port = 8788
state_dir = "~/.superaligned/worker"
idle_flush_ms = 30000
max_concurrency = 4

inject_max_items = 3
inject_max_tokens = 300
inject_min_score = 0.85
inject_playbook_max_tokens = 600
mid_turn_injection = true
session_instructions = true
session_rules = true
session_dedup = true
session_dedup_turns = 0
strict_workspace = true
include_playbooks = true
playbook_index = true
min_relevance = 0.42
holdout_rate = 0.0
usefulness_signal = true

provider = "claude-code"
llm_model = "sonnet"
llm_base_url = "https://api.openai.com/v1"
llm_api_key = "sk-..."
harness_bin = "/opt/bin/claude"

[curator]
mode = "async"
base_url = "https://api.openai.com/v1"
model = "gpt-6-luna"
api_key = "sk-..."
timeout_ms = 8000
max_items = 3
max_tokens = 450
ttl_secs = 300
min_interval_ms = 1500
candidate_limit = 16

[learning]
enabled = true
correction_detection = true
inferred_corroboration = true
consolidation = true
playbooks = true
consolidation_interval_secs = 1800
consolidation_batch_limit = 100
corroboration_threshold = 2

[graphs.ops]
instructions = "Track P0/P1 incidents and affected services."
```

On Personal Cloud, leave `token` out: the worker then reads the `superaligned login` session from `~/.superaligned/cloud.json` for each request and refreshes it when it expires. A new login or a logout takes effect without a restart. An agent that the worker starts never gets this session: its calls go through the worker.

### Top-level keys

| Key                          | Default                       | Flag / environment                                                                   |
| ---------------------------- | ----------------------------- | ------------------------------------------------------------------------------------ |
| config file                  | `~/.superaligned/worker.toml` | `--config`, `SUPERALIGNED_WORKER_CONFIG`                                             |
| `server_url`                 | `http://127.0.0.1:8787`       | `--server`, `--server-url`, `SUPERALIGNED_URL`                                       |
| `token`                      | none                          | `--token`, `SUPERALIGNED_TOKEN`                                                      |
| `aclp_listen_address`        | `127.0.0.1`                   | `--listen`, `--aclp-listen-address`                                                  |
| `aclp_port`                  | `8788`                        | `--port`, `--aclp-port`                                                              |
| `aclp_token`                 | none                          | `--aclp-token`, `SUPERALIGNED_WORKER_TOKEN`                                          |
| `state_dir`                  | `~/.superaligned/worker`      | `--state-dir`                                                                        |
| `idle_flush_ms`              | `30000`                       | `--idle-flush-ms`                                                                    |
| `max_concurrency`            | `4` (harness), `8` (API/pass) | `--concurrency`, `SUPERALIGNED_WORKER_MAX_CONCURRENCY` (`concurrency` alias in TOML) |
| `default_graph`              | `default`                     | `--default-graph`, `SUPERALIGNED_GRAPH`                                              |
| `allow_dm_in_groups`         | `false`                       | `--allow-dm-in-groups`                                                               |
| `capture_subagents`          | `false`                       | `--capture-subagents` (env: `SUPERALIGNED_CAPTURE_SUBAGENTS`)                        |
| `inject_max_items`           | `3`                           | `--inject-max-items`, `SUPERALIGNED_INJECT_MAX_ITEMS`                                |
| `inject_max_tokens`          | `300`                         | `--inject-max-tokens`, `SUPERALIGNED_INJECT_MAX_TOKENS`                              |
| `inject_min_score`           | `0.85`                        | `--inject-min-score <score>`, `SUPERALIGNED_INJECT_MIN_SCORE` (`0` disables bar)     |
| `inject_playbook_max_tokens` | `600`                         | `--inject-playbook-max-tokens`, `SUPERALIGNED_INJECT_PLAYBOOK_MAX_TOKENS`            |
| `mid_turn_injection`         | `true`                        | `--mid-turn-injection <bool>`, `SUPERALIGNED_MID_TURN_INJECTION`                     |
| `session_instructions`       | `true`                        | `--session-instructions <bool>`, `SUPERALIGNED_SESSION_INSTRUCTIONS`                 |
| `session_rules`              | `true`                        | `--session-rules <bool>`, `SUPERALIGNED_SESSION_RULES`                               |
| `session_dedup`              | `true`                        | `--session-dedup <bool>`, `SUPERALIGNED_SESSION_DEDUP`                               |
| `session_dedup_turns`        | `0` (whole session)           | `--session-dedup-turns <n>`, `SUPERALIGNED_SESSION_DEDUP_TURNS`                      |
| `pretool_max_injections`     | `8` (`0` = unlimited)         | `--pretool-max-injections <n>`, `SUPERALIGNED_PRETOOL_MAX_INJECTIONS`                |
| `strict_workspace`           | `true`                        | `--strict-workspace <bool>`, `SUPERALIGNED_STRICT_WORKSPACE`                         |
| `include_playbooks`          | `true`                        | `--include-playbooks <bool>`, `SUPERALIGNED_INCLUDE_PLAYBOOKS`                       |
| `playbook_index`             | `true`                        | `--playbook-index <bool>`, `SUPERALIGNED_PLAYBOOK_INDEX`                             |
| `min_relevance`              | unset (engine default `0.42`) | `--min-relevance <0..1>`, `SUPERALIGNED_MIN_RELEVANCE` (`0` disables threshold)      |
| `holdout_rate`               | `0.0` (off)                   | `--holdout-rate <0..0.5>`, `SUPERALIGNED_HOLDOUT_RATE`                               |
| `usefulness_signal`          | `true`                        | `--usefulness-signal <bool>`, `SUPERALIGNED_USEFULNESS_SIGNAL`                       |
| `provider`                   | `passthrough`                 | `--provider`, `SUPERALIGNED_PROVIDER`                                                |
| `llm_model`                  | none                          | `--llm-model`, `SUPERALIGNED_LLM_MODEL`                                              |
| `llm_base_url`               | none                          | `--llm-base-url`, `SUPERALIGNED_LLM_BASE_URL`                                        |
| `llm_api_key`                | none                          | `--llm-api-key`, `SUPERALIGNED_LLM_API_KEY`                                          |
| `harness_bin`                | the CLI on `PATH`             | `--harness-bin`                                                                      |
| `[graphs.<g>]`               | none                          | `--graph-instructions <g>=<text>`                                                    |

### `[curator]` keys

| Key                       | Default                                        | Flag / environment                                                               |
| ------------------------- | ---------------------------------------------- | -------------------------------------------------------------------------------- |
| `curator.mode`            | `off`                                          | `--curator-mode`, `SUPERALIGNED_CURATOR_MODE` (`config learning --helper-model`) |
| `curator.base_url`        | inherits `llm_base_url` (`openai`), else none  | `--curator-base-url`, `SUPERALIGNED_CURATOR_BASE_URL`                            |
| `curator.model`           | inherits `llm_model` (`openai`), else none     | `--curator-model`, `SUPERALIGNED_CURATOR_MODEL`                                  |
| `curator.api_key`         | inherits `llm_api_key` if `base_url` inherited | `--curator-api-key`, `SUPERALIGNED_CURATOR_API_KEY`                              |
| `curator.timeout_ms`      | `8000`                                         | `--curator-timeout-ms`                                                           |
| `curator.max_items`       | `3`                                            | `--curator-max-items`                                                            |
| `curator.max_tokens`      | `450`                                          | `--curator-max-tokens`                                                           |
| `curator.ttl_secs`        | `300`                                          | `--curator-ttl-secs`                                                             |
| `curator.min_interval_ms` | `1500`                                         | `--curator-min-interval-ms`                                                      |
| `curator.candidate_limit` | `16`                                           | `--curator-candidate-limit`                                                      |

### `[learning]` keys

| Key                                    | Default | Flag / environment                                                    |
| -------------------------------------- | ------- | --------------------------------------------------------------------- |
| `learning.enabled`                     | `true`  | `SUPERALIGNED_LEARNING_ENABLED` (`config enable\|disable learning`)   |
| `learning.correction_detection`        | `true`  | `config enable\|disable learning-corrections`                         |
| `learning.inferred_corroboration`      | `true`  | `config enable\|disable learning-confirm`                             |
| `learning.consolidation`               | `true`  | `config enable\|disable learning-tidy`                                |
| `learning.playbooks`                   | `true`  | `SUPERALIGNED_LEARNING_PLAYBOOKS`, `SUPERALIGNED_PLAYBOOK_EXTRACTION` |
| `learning.consolidation_interval_secs` | `1800`  | `config set learning.consolidation-interval-secs <secs>`              |
| `learning.consolidation_batch_limit`   | `100`   | `config set learning.consolidation-batch-limit <n>`                   |
| `learning.corroboration_threshold`     | `2`     | `config set learning.corroboration-threshold <n>`                     |

Flags override `SUPERALIGNED_*` environment variables, which override `~/.superaligned/worker.toml`. Put listener, spool, routing (`[agent_graphs]`, `[workspaces]`), `capture_tools`, `allow_dm_in_groups`, and `[graphs.<g>]` settings in `worker.toml` or CLI flags. An unknown key in `worker.toml` is an error. Session turns go to `default_graph` unless matched by `[agent_graphs]` or `[workspaces]` in `worker.toml`. See [memory-scope.md](memory-scope.md) for the scope model: which graph a session reads and writes, how worktrees route, and which memory kinds cross workspaces.

Routing applies in this order, and recall and extraction use the same route:

1. An `[agent_graphs]` entry for the session's agent id.
2. The longest `[workspaces]` prefix that matches the session path, then the workspace name.
3. The session's git repo identity, when no prefix matches. The worker reads the `.git` file or directory above the session path (it never runs `git`). A linked worktree resolves through `gitdir` and `commondir` to the repository's root, and that root is matched against `[workspaces]`, so a worktree under `/private/tmp` routes like the repo. If the root matches no prefix, the repo's `origin` remote is compared with the remotes of the repos the `[workspaces]` paths point to, so a separate clone routes to the same graph.
4. `default_graph`.

When a session routes to a graph other than `default_graph`, prompt recall also reads `default_graph` and adds only its `preference`, `correction`, `principle`, and `decision` memories, deduplicated by id. Playbooks come only from the routed graph. Group sessions and sessions on `default_graph` send one recall. No stored memory is moved.

`superaligned doctor` warns when a `[workspaces]` route points to a graph with fewer than a tenth of the nodes that `default_graph` holds for that workspace (the route path's last segment).

## Retrieval, deduplication, and async context curator

On every `input.submitted` hook, the worker recalls memories from the routed graph under tight injection budgets (`inject_max_items`, `inject_max_tokens`). The recall query is the prompt alone; the workspace is sent as a scope, and the workspace and branch names are not added to the query:

- **Strict workspace scoping (`strict_workspace = true`):** restricts recall to memories in the active workspace plus global memories, preventing cross-project leakage. Group sessions remain isolated to their group scope unless `allow_dm_in_groups = true`. See [memory-scope.md](memory-scope.md#which-kinds-cross-workspaces) for the kinds that cross workspaces.
- **Read-only subagents by default (`capture_subagents = false`):** detected subagent sessions (via `parent_session_id`/`parentConversationId`, explicit subagent flags, `SubagentStart`, or `SUPERALIGNED_SUBAGENT=1`) still receive recall and injection, but skip spool capture unless `capture_subagents = true` (or `--capture-subagents` / `SUPERALIGNED_CAPTURE_SUBAGENTS=true`). `scope = "task"` memories are isolated to their originating `threadId`/`sources[].sessionKey`, and `role:<role>` memories are only admitted when the session's `agent_type`/`agent_id` matches case-insensitively.
- **Minimum relevance threshold (`min_relevance`, engine default `0.42`) and prompt score bar (`inject_min_score`, default `0.85`):** `min_relevance` drops low-signal candidates on the engine side (`min_relevance = 0.0` or `superaligned config disable relevance-threshold` disables it). On prompt recall (`input.submitted`), the worker also requests recall trace scores (`trace`, which the engine keeps to the selected scores and the ids below `min_relevance`) and drops any selected memory whose ranked score is below `inject_min_score` (reported with reason `relevance`), injecting nothing when no memory clears the bar. It also drops a memory that shares only one meaningful word with the prompt (`matchedWords` is `1`, same reason), unless the prompt ends with `?` and has no other meaningful word (`queryWords` is `1`), such as "when is standup?"; direct recall still returns those; remaining items are capped at `inject_max_items` (`3`) and `inject_max_tokens` (`300`). Set `inject_min_score = 0.0` (`--inject-min-score 0` or `SUPERALIGNED_INJECT_MIN_SCORE=0`) to disable the score bar. `PreToolUse` constraint delivery and the separate playbook budget (`inject_playbook_max_tokens`) are unchanged.
- **Session-start orientation (`session_instructions = true`):** emits a single concise `<superaligned-memory>` orientation block on `session.started` (and once more after `context.compaction.requested`) telling the agent which workspace is active, when to call `recall`, `remember`, and `correct`, and to report playbook outcomes with `playbook_report`. Toggle with `superaligned config disable session-instructions --restart`.
- **Saved rules at the session start (`session_rules = true`):** on the same session start, adds one `<superaligned-memory>` block with the saved `principle`, `preference` and `correction` memories the user stated, so a rule is there even when the prompt shares no word with it. Rules of the session's workspace come first, then global ones, each group by importance and then by date. The block holds at most 10 rules and about 400 estimated tokens; a rule that does not fit is left out whole. Inferred, replaced and task memories are left out, and so are rules about another workspace, project, person, space or agent role. Group chats get no rules. The rules come from the session's routed graph and, when the session routes elsewhere, also from `default_graph`. For each category the worker reads the newest 100 rules of the workspace and the newest 100 global ones. A rule shown here is not added again by a prompt in the same session while `session_dedup` is on. With no rules, or when the engine is slow (about 1.5 s) or fails, no block is sent. Toggle with `superaligned config disable session-rules --restart`.
- **Session-start memory index (`playbook_index = true`):** on the same session start, adds one `<superaligned-memory>` block listing the id, name, and clipped trigger intent of active playbooks for the session's workspace plus global ones (marked `[global]`), deduplicated by name, and up to 3 `decision` memories for the workspace (id and about 80 characters each). Playbooks and decisions are read from the session's routed graph and, when the session routes elsewhere, also from `default_graph`. The block is capped at 150 estimated tokens with a `+N more` line, and tells the agent to call `get` with a playbook id or `recall` with its name to load steps (then `playbook_report`) and to `get` a decision id for its full text. Steps are never inlined here. Each fetch is bounded (about 1.5 s), so a slow or failing engine drops only its part of the index; with no playbooks and no decisions, no block is sent.
- **Per-session deduplication (`session_dedup = true`):** tracks memory IDs, playbook IDs, and curated `source_ids` already injected in the active session so the same memory or playbook is not repeated across turns or mid-turn hooks. A memory whose content changed, or a playbook whose intent or step titles changed, is injected again. The worker also stores the recall ranked score from `trace.selected` with each shown memory. After `scale_hits`, that score is a fraction of the top hit on the query, then multiplied by importance, recency, and workspace boosts, so injected values commonly sit around the `inject_min_score` bar (`0.85`) up through about `2.0`. An unchanged memory may return when a later prompt scores at least `1.25` times the score stored at the last injection. That `25%` lift is larger than ordinary re-ranking of the same match and small enough that a weak hit near `0.85`–`1.0` can return once a later prompt scores in the usual strong band (`1.3`–`2.0`). A match at the same or lower score stays hidden. Marks recorded without a score keep the previous hide-for-session behaviour. With `session_dedup_turns = N`, an unchanged item may also return once N prompts have passed since it was last injected; `0` keeps the turn window open for the whole session (until compaction), while the score lift can still reopen a weak early match. Memories cut for space are not marked as shown.
- **No same-session echoes:** prompt, `PreToolUse`, and curator recalls set `excludeSameSession`, so a memory whose `threadId` or `sources[].sessionKey` is the current session is never injected back into it; dropped ids are reported with reason `same_session`.
- **Task-context registration:** prompt-time recall on `input.submitted` sends `taskContext: "record"`, keeping the scrubbed prompt in server memory (30 min TTL, never written to Postgres) so subsequent MCP `recall` and `search` calls from the same session or workspace can add what the prompt finds to what the agent's query finds; `PreToolUse` constraint recalls and curator recalls do not overwrite it.
- **Constraints before the tool, not after:** on `PreToolUse` for a mutating tool (shell commands that are not read-only, edits, writes), the worker recalls `principle`, `preference`, and `correction` memories for that call and injects them alongside any curated items. The recall query is only the call's command, paths, URL, or channel (absolute paths cut to their last two segments), never the tool description or workspace name, and it skips graph hops. For an ordinary shell command, the query holds only the parts that can change something: parts that only read (`cat`, `git grep`, `gh run list`), run a script, or set up the shell are left out, and when nothing is left there is no recall. At most 2 memories are injected for such a command, and only those that clear `inject_min_score` and share two meaningful words with the query (one, when the query has only one). Shell calls that commit (`git commit`, `git merge`, annotated `git tag`), open or edit a PR, issue, or release (`gh`/`glab` `pr`/`mr` `create`, `edit`, `comment`, `review`, `gh issue create`/`comment`, `gh release create`), push (`git push`), or deploy (`deploy`/`publish` of `wrangler`, `vercel`, `fly`, `netlify`, `railway`, `cf`, plus `kubectl apply`, `helm install`/`upgrade`, `terraform apply`, `docker push`, `cargo`/`pnpm publish`) are keyed on that action: the query starts with fixed terms for it (for example commit message, trailer, attribution; or pull request title, body, description, attribution) followed by the command words, with message, title, body, notes, and description values dropped. With session dedup on, delivered memory IDs are shared across all hooks and actions and persisted under `state_dir/session-dedup.json` (pruned after 48 hours), so a rule delivered once is not re-injected across actions or worker restarts. At most `pretool_max_injections` (default `8`, `0` = unlimited) non-empty `PreToolUse` deliveries occur per session. Only memories the engine ranked and selected above its `minRelevance` floor are injected; thread neighbours packed with them and candidates the engine dropped below the floor are reported with reason `relevance`, and nothing is injected when none qualify. `PostToolUse` injects only when the tool failed; curated items queued after a successful tool wait for the next hook.
- **Stale repo memories:** when the session cwd is inside a git repo, memories from the session's workspace are checked against the checkout before injection (cached per repo root): structured `codePaths` (including dot-prefixed paths such as `.github/workflows/*.yml`) and `codeSymbols` are checked against repo files and marked `dormant` unless kept (`anchorsKept`), while GitHub workflow names/files, `pnpm run` scripts (or `pnpm <script>` inside a code span) in the nearest `package.json`, and Rust toolchain pins against `rust-toolchain.toml` are dropped before injection without mutating the graph. Dropped items are reported with reason `stale`.
- **Injection events:** after each hook that injects context (`UserPromptSubmit`, `SessionStart`, `PreToolUse`, `PostToolUse`), the worker emits one `memory.injected` event with the injected item ids, kinds, and token estimates, the total tokens, and the candidates it dropped (`budget`, `size`, `dedup`, `workspace`, `same_session`, `role`, `relevance`, `stale`). Direct failure recall on `PostToolUseFailure` runs even when `curator` is off (with `include_playbooks: true` and a 2 s bound) and still reports under hook `"PostToolUse"` so late-rule accounting stays consistent. `superaligned playbook stats` reads these to report delivered counts next to selected ones, and injection quality per session and harness: same-session echo, age, kind mix, and late rules (`principle`, `preference`, `correction` injected on `PostToolUse`). Curator recalls skip playbooks so they do not count as playbook recalls.
- **Session usefulness signal (`usefulness_signal = true`):** tracks salient evidence (file paths, identifiers, quoted spans, and rare tokens) for every item delivered in a session (expanding curated items to their source ids), matches it against tool calls, assistant replies, and `correct`/`retract`/`forget` calls naming an injected id, and emits one `memory.usefulness` event on `session.ended` with per-item verdicts (`used` with signal `tool_path` or `quote`, `misleading` with signal `correct`, or `unused`) and session totals (`used`, `unused`, `misleading`). Judging runs once at session end with no extra network or LLM calls on the hook hot path, and skips holdout sessions, empty sessions, and sessions when `usefulness_signal = false`. The engine folds non-holdout `memory.injected`, `memory.usefulness`, and direct `memory.used` events into per-memory `usage` counters (`delivered`, `judged`, `used`, `misleading`), multiplies recall rank by `0.6` for unpinned memories with `judged >= 5` and `used == 0` (pinned memories are exempt), and surfaces live memories with `misleading >= 3` as `retractionCandidates` in `superaligned playbook stats` (review list only; never auto-retracted). Locally, the worker persists rolling per-item `injected_count` and `used_count` stats (with scrubbed label previews) atomically to `<state_dir>/usefulness.json` (mode `0600`). Unpinned items injected at least 20 times with `used_count == 0` enter a decaying cooldown penalty starting at `0.25x` and recovering linearly to `1.0x` over 7 days (clearing immediately on reuse or when pinned), suppressing cooling-down `session_rules` and demoting cooling-down recall candidates. `superaligned playbook stats` also joins `memory.usefulness` onto `injectionQuality` to report `used`, `judged`, `misleading`, and `utilization` (`used / judged`) in totals, per harness, and per session.
- **No-injection holdout (`holdout_rate`, off by default):** set a share between `0.0` and `0.5` to measure what injection changes on your own sessions. A session is in the holdout when a hash of its session key falls under the rate, so every hook of a session lands in the same arm. Holdout sessions still recall, pack, and deduplicate as usual, emit `memory.injected` with `"holdout": true` and the items and tokens they would have injected, and are captured and extracted as usual, but receive no context on any hook (no orientation, playbook index, prompt, `PreToolUse`, `PostToolUse`, or curator items) and record no delivered playbooks. `superaligned playbook stats` leaves holdout events out of its injection counts and quality.
- **Cross-harness recall attribution and playbooks (`include_playbooks = true`):** every prompt and curator recall stamps `agent` with the active harness identifier (`claude-code`, `cursor`, `codex`, `antigravity`, `opencode`, `pi`, and so on) so the engine's reuse ledger tracks cross-harness transfers. When the graph's schema declares `role: composite` and `include_playbooks` is enabled, matched playbooks are rendered into injected context under their own `inject_playbook_max_tokens` budget, separate from flat memories. Full actionable steps are packed whenever they fit within `inject_playbook_max_tokens`, falling back to compact form (name, intent, numbered step titles, and the playbook ID with a pointer to `get` or `superaligned playbook show`) only on overflow. With `strict_workspace = true`, playbook matching admits only same-workspace and truly workspace-less global playbooks, rejecting playbooks from other workspaces. Delivered and fetched playbook IDs are recorded on the session (`delivered_playbook_ids`) for outcome reporting and a single concise `playbook_report` nudge on the next turn if still unreported. Inspect playbooks and cross-harness reuse with `superaligned playbook list|show|verify|stale|remove|reuse`.
- **Async context curator (`[curator]`):** runs out-of-band after `session.started`, `input.submitted`, and captured or failed `tool.finished` signals without adding latency to the hook turn. It fetches up to `curator.candidate_limit` candidates (honoring `strict_workspace` and `min_relevance`), calls the configured OpenAI-compatible chat completions endpoint to synthesize up to `curator.max_items` concise guidance notes citing explicit candidate IDs, discards any item citing unknown IDs, replaces any item that adds paths, numbers, identifiers, proper nouns, or recency words absent from its cited sources (or drops their project or role scope) with the source text verbatim, deduplicates items by normalized text, and queues results in a per-session outbox with TTL `curator.ttl_secs` and per-session cooldown `curator.min_interval_ms`.
- **Mid-turn injection (`mid_turn_injection = true`):** drains queued curator items at the next hook boundary, including `tool.requested` (`PreToolUse`), failed `tool.finished`, and subsequent `input.submitted` / re-invocation hooks, capped by `inject_max_items`, `inject_max_tokens`, and `curator.max_tokens`.

Inspect live feature toggles, learning configuration, `ignored_memories` (top chronically ignored items with cooldown state and penalty factor), and curator counters (`runs`, `queued`, `delivered`, `dropped_ungrounded`, `rewrites_rejected`, `dropped_dedup`, `errors`, `timeouts`) via `superaligned config show --all`, `superaligned status --verbose`, or `GET http://127.0.0.1:8788/healthz`.

## Asynchronous learning and background consolidation

When `[learning]` is enabled (on by default, toggleable globally with `superaligned config disable learning --restart` or per-capability via `learning-corrections`, `learning-confirm`, `learning-tidy`, and `learning-fade`):

- **Explicit corrections & durable constraints (1-shot active):** extraction writes explicit user directives and corrections with `origin: "explicit"`, `status: "active"`, `scope: "user" | "workspace" | "org"`, and `supersedes: [...]` + `corrects` links so prior outdated facts are superseded while preserving `as_of` time-travel history.
- **Inferred candidate corroboration:** inferred preferences or patterns enter with `origin: "inferred"` and `status: "candidate"` and stay hidden from default recall until corroborated across distinct sessions (`corroboration_threshold`, default `2`), explicitly confirmed, or saved again with the same text as an explicit memory. Org-level rules always require explicit evidence (never inferred from a single session). A `procedure` written through `batch` without an `origin` or `status` is treated as inferred, so a procedure derived from one observed command is not injected until another session corroborates it; pass `origin: "explicit"` for a procedure the user stated. The `remember` tool, command and SDK call do this themselves.
- **Role-scoped instructions:** instructions addressed to a delegated role (a subagent brief, a Task or Agent prompt, or a user message telling a reviewer or worker how to behave) are kept only when durable for that role, with the role named in the content and a `role:<role>` tag. Hooks and the curator inject a memory tagged `role:<role>` only into a session whose agent id is that role; other sessions, including the orchestrating session, never receive it. Prompts that open a subagent, Task, or automation session and imperative orders for a single task, card, ticket, run, or session are task-scoped and never stored as standing rules; the engine rejects untagged rule writes that read as task briefs (`rejected` with reason `task_brief`).
- **Task-scoped instructions:** one-off task instructions worth keeping while a PR, ticket, or session is open are written with `scope: "task"` and tagged `task:<ref>` (for example `task:pr#84` or `task:orb-785`). Any write with `scope: "task"` or a `task:<ref>` tag and no explicit `invalid_at` automatically receives `invalid_at = created + 3 days` so recall drops it once the TTL elapses; an explicit `invalid_at` takes precedence, and durable scopes (`user`, `workspace`, `org`) are unchanged. When a later session shows that task merged or closed, extraction finds its `task:<ref>` memories and ends them early via `update_lifecycle` with `invalid_at = now`. Any durable preference underneath is written separately with `scope: "user"`.
- **Scheduled background consolidation:** when `learning.enabled` and `learning.consolidation` are both true, the worker runs a periodic background task every `learning.consolidation_interval_secs` (default `1800`s) that calls `POST /v1/internal/graphs/{graph}/consolidate` on configured graphs to corroborate/promote matching candidates, merge a memory into a newer one that repeats or completes it (`derivedFrom` + `supersedes`; memories that differ in a number, a name, a negation or any other wording stay separate), link unresolved contradictions (`contradicts`, with lower-ranked twins suppressed in recall), mark expired ephemeral `moment` memories `dormant`, and join playbooks that are the same in name, intent, workspace, state and every step (playbooks that are only alike stay separate). You can also trigger a pass manually via `superaligned tidy [--dry-run]`.

## Extraction agent

When a session is due, the worker renders its turns as a transcript (`[at role in workspace] content`, in order) and gives it to an agent together with the target graph, that graph's `instructions`, the active harness `agent`, any `delivered_playbook_ids` and compact delivered playbook summaries surfaced during the session, and the session key. When a captured tool fails (`PostToolUseFailure` / `tool.finished` failure), the spooled turn preserves a concise scrubbed `error:` snippet; once a session has delivered playbooks or recorded a tool failure, build/test/verify commands (`cargo test`, `pnpm build`, `npm test`, and similar) are retained in the spool while read-only and secret-bearing commands remain filtered. Document imports (`import`) always pass an explicit `agent` label so extraction never guesses an agent name from file paths. A transcript over 24,000 characters is cut into parts, one agent run each. The system prompt tells the agent to keep durable facts, decisions, preferences, corrections, and canonical entities and declared structured/composite node types; to skip chatter, tool noise and secrets; to read the schema and search the graph before writing; to link to existing nodes and correct them rather than add duplicates; and to write with `batch`.

Before running extraction, the worker fetches and briefly caches the target graph's schema (failing open to the default composite schema if unreachable). When `learning.enabled` and `learning.playbooks` are true and the schema declares extractable `role: composite` types or recall `channels` (`subgraph_chain`, `subgraph_bag`, `pinned`, `alerts`), the extraction prompt dynamically incorporates the schema's actual root/item types, custom properties, edge roles, `extract_guidance`, `upsert_by` keys, declared `channels`, and declared `signals`, along with an auto-generated minimal `batch` JSON example matching the active schema. It instructs the extractor to keep single-line procedures flat, deduplicate structured nodes via `list(graph, type="<root>", workspace="<ws>")` (since structured nodes carry `content: NULL`), report recovered playbook runs with `outcome="recovered"` (`playbook_report` or `emit_event` with `kind="playbook.recovered"`) so guards and recovery hints attach while keeping the playbook `active`, and emit any schema-declared custom signals via `emit_event`. When all composite root types set `extract: false`, or when the schema omits composite types and extractable channels (or `learning.playbooks = false`), structured extraction instructions are omitted cleanly.

The agent works the graph only through these MCP tools on `<server_url>/mcp`, the address that lists all tools, with `token` or the cloud session as the bearer:

`schema_get` (`ontology_get` on older servers), `search`, `list`, `get`, `neighbors`, `batch`, `playbook_report`, `emit_event`

Erase, delete, and admin tools are never offered. A run succeeds when it ends cleanly; its final text is ignored.

| Provider      | How the tools are wired                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `openai`      | The worker runs the loop: `tools/list` filtered to the allowlist becomes Chat Completions `tools`; each call goes to `tools/call`; up to 24 rounds.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `claude-code` | `claude -p` with a generated `--mcp-config`, `--strict-mcp-config`, `--allowedTools mcp__superaligned__<tool>`, `--tools ""`, hooks disabled. Claude Code waits up to 3 minutes for each memory call, so a save that hangs can be sent once more.                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `codex`       | `codex exec --ignore-user-config` with `-c mcp_servers.superaligned.url`, `enabled_tools`, auto-approval, and the token through `bearer_token_env_var`. The skills of this machine are listed first and switched off by name.                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `opencode`    | `opencode run` with `OPENCODE_CONFIG_CONTENT` adding the `superaligned` server and limiting the `build` agent to `superaligned_<tool>`. Without a model in the worker's settings it uses the model of your default agent, or else your `model` setting, or else the model of your newest session; with none of them it stops, so OpenCode never picks one by itself. Your rule files, `instructions` and the text of your own `build` agent do not reach the model; the model you chose for that agent is still used.                                                                                                                                                |
| `antigravity` | `agy --input-format stream-json --output-format stream-json --disable-slash-commands --sandbox --settings <json>`, streaming NDJSON over stdin with a temporary `.agents/mcp_config.json` that adds the MCP server under the name `superaligned_worker`, so a `superaligned` entry of your own does not replace it. The settings allow the tools of this server and deny commands, files and web pages; Antigravity refuses anything else, because nobody is there to approve it. A tool of your own MCP servers that your settings always allow stays reachable.                                                                                                    |
| `pi`          | `pi -p --mode json --no-session --no-extensions --no-skills --tools <list> -e <dir>/superaligned-tools.mjs` bridging only the allowlisted graph tools over MCP. Your `AGENTS.md`, `SYSTEM.md` and `APPEND_SYSTEM.md` do not reach the model.                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `plasma`      | `plasma serve` on `127.0.0.1` with a free port and a key made for that run, only as a way to your model and sign-in in Plasma. The worker runs the loop as for `openai`, so Plasma gets no tools of its own, and the server ends with the run.                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `cursor`      | `agent -p --output-format stream-json --force` with a temporary `.cursor/cli.json` that denies commands, files and web pages, and a temporary `.cursor/mcp.json` that adds the MCP server under the name `superaligned_worker`, so a `superaligned` entry of your own does not replace it. Your own MCP servers in `~/.cursor/mcp.json` stay reachable: `--force` approves them too.                                                                                                                                                                                                                                                                                 |
| `amp`         | `amp -x --stream-json --no-ide --plugin-ready-timeout 30 --settings-file <dir>/settings.json --mcp-config <dir>/mcp.json`. The settings admit only this MCP server and keep your `amp.url` and `amp.proxy`; a plugin in the run folder rejects every other tool. **It is not proven that Amp is limited to these tools**: this was not tested with an account, a plugin does not see tools that run on Amp's servers, and the text of a session goes to Amp.                                                                                                                                                                                                         |
| `goose`       | `goose run --no-session --output-format stream-json --recipe <dir>/recipe.json`: the recipe holds the text and only the allowlisted tools. The path of a picture that exists on this computer gets a space, so the picture is not sent. Goose has no switch for its own `load_skill` tool, so the worker puts an empty skill with the same name in front of each of your skills: the model sees the names, but no description and no text. An older Goose without `goose skills list` still shows them, and so does a skill whose name has a vertical bar between spaces, a line break or a space at the end. When the list fails for another reason, the run stops. |
| `copilot`     | `copilot --output-format json --disable-builtin-mcps --additional-mcp-config @<dir>/mcp.json --allow-tool superaligned --available-tools=<list>`; an `@` before a path to a place outside the empty run folder gets a space, so no file is attached.                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `cloud`       | No model on this computer: each transcript part is sent to `POST /v1/graphs/{graph}/learn`, and Superaligned Cloud runs the model with the AI provider connected in the account.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `passthrough` | No model: each turn is written as a `fact` memory through `/v1/graphs/{graph}/apply`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

With `passthrough`, recall treats a saved turn that only asks a question, or repeats the prompt word for word, as a last resort: it comes back only when nothing else matches. When a memory saved any other way matches the prompt, the best one always comes first. `search` finds every saved turn.

A harness CLI runs headless, one process per run, in an empty temporary directory that only you can read, with its built-in tools disabled as far as the table says and Superaligned secrets removed from its environment. It gets an address on `127.0.0.1` and a key made for that run in place of the server and its token; the worker passes each call on and sees its answer. A save that gets no answer is sent once more with the same `idempotency_key`, so the server stores it only once. Before each run the worker asks the server itself. While the server cannot be reached or answers 502, 503 or 504, no program starts, nothing goes to the model, and the session waits. A session runs again, at most three times, when the last save of its run also got no answer the second time, when the server rejected every save, or when the program never asked for the memory tools. A rejected operation beside a good save does not make it run again.

A chat in a space of Superaligned Desktop names its space with `space` in the `structuredContent` of its events: 1 to 64 ASCII letters, digits, `-` or `_`. An event without it keeps the last known space of the session. What is learned on this computer from such a session stays in that space. Every memory gets the tag `space:<id>`. The agent reads general memories and those of this space, and it changes only those of this space. It does not see a merged memory without a `space:` tag, because its text can come from another space. It writes with `write`, `retract` and `update_lifecycle` only, so it creates no playbooks and sets no links itself, and `playbook_report` and `emit_event` are not offered, because a playbook belongs to all spaces. The engine still derives entities and their links from a write: the names of these entities, but not the text of the memory, can be seen outside the space. The worker takes `condition` and `derived_from` out of a write, because both can act on memories of other spaces. The worker checks each call itself: an agent CLI gets the address of a relay on `127.0.0.1` and a key for that one run, not `<server_url>` and its token. `antigravity`, `cursor` and, on Windows, `goose` also load your own MCP servers, which would go around these checks, so they do not run for such a session: its turns go to `failed.jsonl`, and `superaligned doctor --retry` sends them again after you choose another provider. Recall for such a session leaves out the memories of other spaces, and the curator does not run for it. With `provider = "cloud"` the worker sends the space with each part, and Superaligned Cloud applies the same rules to the calls.

## Learning through Superaligned Cloud

With `provider = "cloud"` the worker still handles the hooks and the capture on this computer. It sends the text of a finished session to Superaligned Cloud. Secrets that Superaligned recognizes are removed on this computer first. Superaligned Cloud learns from it with the AI provider connected at `<server_url>/settings/inference`. No agent CLI sign-in and no API key is needed on this computer.

- It is the first choice in `superaligned init` when memory is in Superaligned Cloud, also before an AI provider is connected there. A setup without questions (`--yes`) never chooses it by itself, because session text leaves this computer. Choose it there, with `superaligned init --cloud --provider cloud`, or with `superaligned config learning` while Personal Cloud is active. It needs a worker of version 0.6.32 or later: setup refuses it while an older one runs. It learns only in cloud mode. `superaligned use local`, `superaligned use cloud`, and `superaligned logout` never change the choice.
- In local memory the worker runs but does not learn: it takes the hook calls and stores no new turns, so text from local memory never goes to the cloud later. Turns that already wait stay in the spool and are sent after `superaligned use cloud`. Documents are refused. `superaligned use local`, `superaligned status`, `superaligned doctor`, and `learning.off_reason` in `/healthz` say so. To learn in local memory, choose a model on this computer with `superaligned config learning`.
- Each part has a stable id, so a restart never makes the cloud learn the same part twice.
- Only turns that were stored while Superaligned Cloud was the chosen provider in cloud mode are sent. Turns from another provider, from local memory, or from a worker before 0.6.32 stay in the spool, and `superaligned status` and `superaligned doctor` count them as `not sent`. A model on this computer learns from them after `superaligned config learning`.
- When the cloud cannot take a session now (no connection, no AI provider, learning paused, the monthly limit reached, a problem at the AI provider, too many sessions waiting, or an ended sign-in), the session stays in the spool without using up its three tries. The worker waits 5 seconds and then longer, up to 5 minutes, or as long as the server asks.
- While sessions wait for the cloud, the spool keeps at most 32 MiB of their text and drops the oldest turns first. Turns that are not sent do not count and are never dropped. Turns that the cloud may already have are kept too, so that a retry sends the same parts.
- A text that the cloud refuses goes to `failed.jsonl` after three tries.

## Session buffer

Turns are appended to `<state_dir>/spool.jsonl`, one JSON object per line: `{"session", "id", "role", "content", "at", "workspace"?, "space"?}`. On start the worker replays the file and rewrites it without any torn last line. A session is extracted when the harness sends `session.ended` or after `idle_flush_ms` without a new turn; once every turn is written the session is dropped from the file. A failed run leaves the session in the spool and is retried on the next pass; after three failures its turns move to `<state_dir>/failed.jsonl`. After the worker learns another session it sends them again by itself, at most once an hour and three times for each turn. Turns of a session that has newer turns waiting stay there until those are learned. `superaligned doctor --retry` sends all of them again at once. On Linux and macOS only your own account can read these files. When an agent CLI or a provider says that its usage limit is reached, the session stays in the spool without using up its three tries, and the worker tries again every 30 minutes. The same happens when the provider or the Superaligned server cannot be reached, or when a sign-in has ended or could not be refreshed. The worker then tries again after 5 seconds, then waits longer each time, up to 5 minutes, and starts with the session that has waited longest. A model that takes too long and an API key that is refused do use up a try. `<state_dir>/learning.json` keeps the time of the last learned session and the last problem with its provider, without session text and without the output of an agent CLI. That output is in the worker log. `<state_dir>/replaced.json` keeps the ids of the replaced memories that you were already told about, without their text; see [tools.md](tools.md). `<state_dir>/usefulness.json` (mode `0600`) keeps rolling per-item injection and reuse counts, cooldown timestamps, and scrubbed label previews so cooldowns survive worker restarts and `superaligned status --verbose` / `superaligned doctor` can inspect ignored memories offline.

## Session usage

At the end of each turn and on `session.ended` the worker appends a `session.usage` event to the session's graph, keyed by `sessionKey`. Its payload is a cumulative snapshot: `harness`, `model`, `startedAt`, `turns`, `toolCalls`, `explorationCalls` (read-only tools and read-only shell commands before the first edit or final answer), `edits`, `failedToolCalls`, `timeToFirstActionMs` (first prompt to first edit or final answer), `tokens` (`input`, `cacheRead`, `cacheWrite`, `output`; `null` when the harness reports no usage), and, when `holdout_rate` is above `0`, `holdout` (`true` for holdout sessions, `false` for treated ones). Claude Code and Codex token counts come from the transcript usage that their command hooks read on `Stop`; the payload holds only counts and the model id. The engine lists these events only to the account that recorded them, so in a graph shared by several accounts nobody, administrators included, sees another person's numbers. `superaligned events usage [--days n]` reports per-day, per-harness sessions, exploration calls and time to first action at p50, and token totals. When any session carries `holdout`, it adds a holdout comparison per harness: holdout and treated session counts with per-session medians of tool calls, exploration calls, edits, failed tool calls, time to first action, and total tokens, each median with the number of sessions it covers. These are measured values from your sessions, not estimates; with few sessions per arm the difference is noise.

## Embedding in an application

The crate is a library as well as a binary (`run` binds `127.0.0.1:<aclp_port>`, `serve` uses a listener you bound, and `import` chunks and imports files):

```rust
superaligned_worker::run(cfg, shutdown).await?;
superaligned_worker::serve(cfg, listener, shutdown).await?;
superaligned_worker::import(&cfg, "ops", &paths).await?;
```
