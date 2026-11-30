# bfm-worker

`bfm-worker` is a program we ship on top of the public BFM API. It listens to agent harnesses over ACLP, answers prompts with recalled context, buffers each session, extracts it, and writes the result to the engine over HTTP. The engine has no worker-specific routes, settings or behaviour, and `bfm` does not start or manage the worker. Anything the worker does, another client could do with the same API.

```text
harness ──ACLP──▶ bfm-worker ──HTTP API──▶ bfm engine
                    │  recall on input.submitted
                    │  session buffer + spool
                    └─ extract (passthrough | openai | harness CLI) ─▶ mutate
```

## Run

```sh
bfm-worker
```

It reads `~/.bfm/worker.toml`, binds ACLP on `127.0.0.1:<aclp_port>`, replays the spool, and runs until SIGTERM or Ctrl-C. Run it in the foreground or under your own service manager. A systemd user unit:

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

Prints the provider, then sends one synthetic note through it: `extraction: verified` and exit 0, or `extraction: failed: <error>` and exit 1. It needs neither the engine nor ACLP.

## Import documents

```sh
bfm-worker import --graph ops runbooks/payments.md notes.md
cat notes.md | bfm-worker import -
```

Each file is split on paragraphs into chunks of up to 4000 characters, extracted, and written with its path as `document_ref`.

## Configuration

```toml
# ~/.bfm/worker.toml
server_url = "http://127.0.0.1:8787"
token = "..."                    # when the engine runs with auth_mode = "tokens"
aclp_port = 8788
state_dir = "~/.bfm/worker"
idle_flush_ms = 30000

provider = "claude-code"         # passthrough, openai, claude-code, codex, opencode, agy, pi
llm_model = "sonnet"             # optional for a harness CLI, required for openai
llm_base_url = "https://api.openai.com/v1"   # openai only
llm_api_key = "sk-..."                       # openai only
harness_bin = "/opt/bin/claude"              # optional harness CLI path

[graphs.ops]
instructions = "Track P0/P1 incidents and affected services."
```

| Key             | Default                 | Flag / environment                    |
| --------------- | ----------------------- | ------------------------------------- |
| `server_url`    | `http://127.0.0.1:8787` | `--server-url`, `BFM_SERVER_URL`      |
| `token`         | none                    | `--token`, `BFM_WORKER_TOKEN`         |
| `aclp_port`     | `8788`                  | `--aclp-port`                         |
| `state_dir`     | `~/.bfm/worker`         | `--state-dir`, `BFM_WORKER_STATE_DIR` |
| `idle_flush_ms` | `30000`                 | `--idle-flush-ms`                     |
| `provider`      | `passthrough`           | `--provider`, `BFM_WORKER_PROVIDER`   |
| `llm_model`     | none                    | `--llm-model`, `BFM_LLM_MODEL`        |
| `llm_base_url`  | none                    | `--llm-base-url`, `BFM_LLM_BASE_URL`  |
| `llm_api_key`   | none                    | `--llm-api-key`, `BFM_LLM_API_KEY`    |
| `harness_bin`   | the CLI on `PATH`       | `--harness-bin`, `BFM_HARNESS_BIN`    |
| `[graphs.<g>]`  | none                    | `--graph-instructions <g>=<text>`     |

Flags override the environment, which overrides the file. An unknown key in the file is an error. Session turns go to the `default` graph.

A harness provider runs the CLI headless, one process per extraction, with its tools disabled, in an empty temporary directory, with BFM secrets removed from its environment.

## Session buffer

Turns are appended to `<state_dir>/spool.jsonl`, one JSON object per line: `{"session", "id", "role", "content", "at", "workspace"?}`. On start the worker replays the file and rewrites it without any torn last line. A session is extracted when the harness sends `session.ended` or after `idle_flush_ms` without a new turn; once every turn is written the session is dropped from the file. A failed write leaves the session in the spool and is retried on the next pass.

## Embedding in an application

The crate is a library as well as a binary:

```rust
bfm_worker::run(cfg, shutdown).await?;            // binds 127.0.0.1:<aclp_port>
bfm_worker::serve(cfg, listener, shutdown).await?; // uses a listener you bound
bfm_worker::import(&cfg, "ops", &paths).await?;
```
