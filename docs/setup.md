# Set up memory by superaligned

The OSS release is a local memory engine and standalone HTTP/MCP service with
the simple3D graph UI. Run it on the same machine as your agents, or connect a
client to an already-secured remote deployment.

Local `http://127.0.0.1:8787` access needs no login. The OSS CLI also supports
generic client authentication for remote deployments that provide OAuth or
Bearer access; it does not include a hosted authorization server or hosted
account administration. Google sign-in, allow-lists, team administration,
private/shared tiers, owner selection, and machine-credential administration
are deployment features documented by the hosted edition.

## Install the CLI

The `memory` binary is the whole service and CLI. Node.js is not required to
install or run it.

### Install from source

No tagged binary release is published yet. Build the `memory` CLI and server
from the private OSS repository; the Rust toolchain is pinned in
`rust-toolchain.toml`.

```bash
git clone git@github.com:superaligned-to/memory.git
cd memory
cargo build --release --locked -p memory-cli
install -m 0755 target/release/memory ~/.local/bin/memory
```

The browser UI is a separate bundle and is the one place Node is still needed.
It needs Node.js 22.12 or newer and pnpm 10.30.3:

```bash
pnpm install --frozen-lockfile
pnpm --filter memory-ui build
export MEMORY_UI_DIR="$PWD/apps/ui/dist"
```

The browser bundle is built separately; no binary release archive is published
yet. A host that wants the browser UI points `MEMORY_UI_DIR` at the built bundle
(as the systemd unit's `env` file does). The container image carries the bundle
at `/app/ui`.

## Local setup

Run the guided setup:

```bash
memory init
```

Choose **A memory server** to configure this machine's local service. Setup asks
for:

1. The data directory and namespaces.
2. An OpenAI-compatible model endpoint or the signed-in Codex CLI.
3. An embedding provider and key.
4. Where to keep memories (see [Storage](#storage)).
5. The agents to wire up on this machine.

The local service at `http://127.0.0.1:8787` does not require sign-in. To
configure a client for a server someone else runs, choose **An agent on this
machine** instead.

Start memory in the foreground while trying it:

```bash
memory serve
```

Or keep it running in the background:

```bash
memory start
memory status
```

On macOS, install the launchd service if it should survive logouts and reboots:

```bash
memory service install
memory service status
```

Open `http://127.0.0.1:8787`, then verify the providers, hooks, namespace, and
scope:

```bash
memory doctor
```

### Storage

`memory init` offers four stores. Each one holds memories, journals, settings
and vectors; `storageDriver` in `memory.json` names the one in use.

| Choice | `storageDriver` | Where the data is |
|---|---|---|
| Managed PostgreSQL (preselected) | `postgres-embedded` | `~/.memory/postgres`, a cluster memory runs |
| Existing PostgreSQL | `postgres` plus `databaseUrl` | the database you name |
| SQLite file | `sqlite` | `<dataDir>/memory.sqlite3`, or a `sqlite:` `databaseUrl` |
| Plain files | `filesystem` | markdown and JSONL under `dataDir` |

**Managed PostgreSQL.** Setup shows the download size for this machine (about
89 MB on Apple silicon), asks before downloading PostgreSQL 18 into
`~/.memory/postgres`, checks it against the sha256 pinned in the binary,
and initialises the cluster. If that fails, setup offers SQLite instead. The
layout:

```text
~/.memory/postgres/dist/<version>-<target>/   the binaries
~/.memory/postgres/data/                      the cluster (0700)
~/.memory/postgres/postgres.log
~/.memory/postgres/install.json               the installed version and its sha256
```

The cluster listens only on a Unix socket in a directory only you can open, so
no port is used. `memory serve` starts it and stops it on exit; CLI commands
that need the store start it for their run. `serve` never downloads: install or
repair the binaries with `memory postgres install` or `memory doctor --fix`.
`memory postgres status` shows the version and whether the cluster runs, and
`memory postgres upgrade` moves the cluster to a new major version.

**Existing PostgreSQL.** Paste a `postgres://` URL. Setup connects, creates the
memory tables, and reports the vector mode: `native` when the `vector`
extension (pgvector) can be created, `portable` when it cannot, as on a managed
database that refuses `CREATE EXTENSION`. Portable mode keeps vectors as
`real[]` and searches them exactly in memory, so nothing is lost but speed.

**SQLite** needs no server; vectors are kept in the same file. **Plain files**
keep vectors in `<namespace>/vectors.jsonl` beside the memories.

If the data directory already holds memory files, setup preselects plain
files, and picking a database offers to copy those memories into it. The files
stay where they are.

### Moving between stores

```bash
memory migrate-store --to postgres-embedded
memory migrate-store --to postgres --database-url postgres://user@host/db
memory migrate-store --to sqlite
memory migrate-store --to filesystem --data-dir ~/memory-files
```
`migrate-store` copies every memory, journal, setting, token and vector, then
compares counts and sha256 digests of both stores. It rewrites `storageDriver`
(and `databaseUrl`, `dataDir`) in the config only when everything matches, and
keeps the previous config at `~/.memory/migrations/<run>/config.before.json`.
The source is never changed or deleted; remove it yourself once you trust the
copy. It refuses while a server is running, and it refuses a destination that
already holds data.

- `--dry-run` prints what would be copied and writes nothing.
- `--verify-only` compares the configured store with the destination and exits
  1 with the first difference.
- `--resume` continues an interrupted run; nothing is copied twice.
- `--no-switch` copies and verifies but leaves the config alone.

A plain-files destination holds one embedding space per namespace, so a
namespace with vectors in two spaces must be re-embedded first. `memory doctor`
reports the store, its reachability and its vector mode, and on an
install that keeps memories as files or in SQLite it offers to move them into
managed PostgreSQL. It moves nothing unless you answer yes.

## Connect to a secured remote service

The OSS CLI is a generic client for a remote service that has already been
secured by its operator. It does not configure or administer that service's
identity provider, accounts, or authorization policy.

Install hooks against the remote service URL and the namespace it has granted
to the client:

```bash
memory install <harness> --url https://memory.example.com --namespace <namespace>
```

The namespace is chosen by the operator; `team` is only an example, not a
requirement. Harness configuration contains the service URL and namespace.

For a remote server that supports OAuth device authorization, authenticate this
client before connecting:

```bash
memory auth login --url https://memory.example.com
memory auth status
```

Open the verification URL printed by the command and enter its code. The CLI
caches the resulting client credential with owner-only permissions; the bridge
renews it and attaches a Bearer token when calling the remote service. `memory
auth logout` removes the cached credential. The auth commands also accept
`--settings-file <absolute-path>` to select a non-default harness settings
profile. The CLI does not provision remote accounts or administer the
authorization server. ACLP hosts can also provide a Bearer token through the
protocol; memory forwards it to the remote service.

An interactive client setup is also available:

```bash
memory init
```

Choose **An agent on this machine**, enter the service URL, and select the
harnesses and namespace. This configures client hooks; it does not provision
the remote server or its authentication policy.

### How harnesses reach memory

Every harness except OpenClaw talks to memory over the Agent Context
Lifecycle Protocol (ACLP). The harness side is an ACLP host; `memory aclp
serve` is the ACLP server and forwards to the memory server over HTTP `/mcp`.

| Harness | What `memory install` writes |
|---|---|
| Claude Code | The hook adapter at `~/.config/aclp/bin/aclp-hook.mjs`, the memory entry in `~/.config/aclp/servers.json`, hook handlers in `~/.claude/settings.json`, and the MCP server in `~/.claude.json` |
| Codex | The same adapter and registry entry, and hook handlers in `~/.codex/hooks.json` |
| OpenCode V2 | The registry entry, the plugin bundle at `~/.config/aclp/bin/aclp-opencode.js` and a generated loader at `~/.config/opencode/plugins/aclp.js` |
| OpenClaw | A memory plugin under `~/.openclaw/extensions/memory` |

Those retained adapter files are vendored, pinned builds of
`@superaligned/aclp-harness` with the maintained selective-provider-filter
patch; their first lines identify the upstream protocol commit.

Hook handlers, per harness:

| Harness | Event | Matcher | Timeout | Mode |
|---|---|---|---|---|
| Claude Code | `UserPromptSubmit` | `*` | 10 s | recall and capture the prompt |
| Claude Code | `PostToolUse` | `Write\|Edit\|MultiEdit` | 5 s | full capture, synchronous |
| Claude Code | `PostToolUse` | `*` | 5 s | `--trace --skip-tools Write,Edit,MultiEdit`, `async` |
| Codex | `UserPromptSubmit` | `*` | 10 s | recall and capture the prompt |
| Codex | `PostToolUse` | `Bash` | 5 s | full capture, synchronous |
| Codex | `PostToolUse` | `*` | 5 s | `--trace --skip-tools Bash`, synchronous |

Each handler passes `--timeout-ms` equal to its timeout, so the adapter answers
before the harness gives up. A trace sends only the tool name and the top-level
argument keys with short scalar values; a tool result is never sent. OpenCode
gets full capture for `edit`, `patch`, `shell` and `write` and a trace for every
other tool. These retained hook registrations have no `SessionStart` or
`SessionEnd` handler: the server extracts a quiet session's tail on its own
inactivity sweep. Native targets below have different lifecycle boundaries.

The registry has one memory entry per settings file. Without
`--settings-file` the entry is `memory`; with one it is
`memory-<8 hex>` and carries `MEMORY_HARNESS_CONFIG` in its `env`. Each
harness is served by exactly one memory entry, and entries of other ACLP
servers are left alone.

### Native integrations (Rust CLI)

These eight targets use the compiled `memory hook` command and the minimally
patched, exact-pin vendored Rust ACLP SDK. Its clean-EOF drain fix preserves
queued notifications during normal stdio shutdown; it is not a delivery
acknowledgement or offline queue. The command starts the same executable's `aclp serve`,
which reuses the selected settings, authentication and HTTP `/mcp` bridge.
Shell hooks invoke an absolute Rust executable; OMP, Amp and Cline use thin
TypeScript loaders and managed MJS factories in the host's embedded runtime.
There is no additional Node runtime.

| Target ID / install command | Native injection and capture | Lifecycle and limits |
|---|---|---|
| `memory install omp` | `context` inserts delimited, untrusted historical facts as synthetic agent-attributed **user-priority** context before the current human request. Recall runs once per real human submission and is reused through tool iterations. Selected successful `tool_result` arguments are observed. | Profile-aware extension discovery; session switch/shutdown cleanup. OMP shutdown has a 2 s host limit. Not developer/custom-message or tool `additionalContext` injection. |
| `memory install cursor` | `sessionStart` supplies initial workspace-based `additional_context`. `beforeSubmitPrompt` captures the prompt but can only return continuation, not fresh per-prompt memory. Selected post-tool mutation metadata is observed. | Local desktop user hooks only, not cloud agents. `sessionEnd` is the flush boundary. |
| `memory install gemini-cli` | `BeforeAgent` observes the original prompt and returns `hookSpecificOutput.additionalContext`; `AfterTool` observes selected mutation fields. | `SessionEnd` cleanup; registration timeout is in milliseconds. |
| `memory install copilot-cli` | `userPromptTransformed` observes the original user text and prepends memory while preserving the existing `transformedPrompt` byte-for-byte. `postToolUse` observes selected mutation fields. | `sessionEnd` cleanup. `userPromptSubmitted` output is dropped by the host and is not used for injection. |
| `memory install kiro-cli` | Current V3 `UserPromptSubmit` reads stdin `session_id`, `cwd`, `prompt` and returns plain memory text. Original user-turn capture only; **mutation capture is not supported** because the tool outcome is unverified. | Current V3 `SessionEnd` means true teardown; old Stop aliases are not supported as that boundary. No `PostToolUse` registration or unverified `USER_PROMPT` environment fallback. |
| `memory install amp` | `agent.start` returns a hidden context message; `tool.result` observes selected successful mutation paths. | No `SessionEnd` API. `onDispose` is bounded best-effort cleanup, subject to the 3 s disposal limit. |
| `memory install cline-cli` | CLI/SDK `beforeModel` reads the current prompt from request messages once per run and inserts memory before the current user request. `afterTool` observes executed input, not raw result output. | **Not** the VS Code/JetBrains editor integration. `beforeRun` fires before input append and is not the recall point. Hooks have a 3 s host limit; disposal is best effort. |
| `memory install devin-cli` | CLI/Local `UserPromptSubmit` returns `hookSpecificOutput.additionalContext`; `PostToolUse` observes selected mutation fields. | Local `SessionEnd` cleanup; inherited Claude hooks must not cause duplicate capture. |

Native installation writes the following default paths, preserving unrelated
hooks and settings. Malformed config shapes and foreign loader collisions are
errors rather than permission to overwrite user configuration.

| Target | Installed registration / loader |
|---|---|
| OMP | `~/.omp/agent/extensions/memory.ts` |
| Cursor | `~/.cursor/hooks.json` (version 1) |
| Gemini CLI | `~/.gemini/settings.json`, nested `hooks` |
| Copilot CLI | `${COPILOT_HOME:-~/.copilot}/hooks/memory.json` |
| Kiro CLI V3 | `~/.kiro/hooks/memory.json`, version `v1`, `hooks` array |
| Amp | `${XDG_CONFIG_HOME:-~/.config}/amp/plugins/memory.ts` |
| Cline CLI/SDK | `~/.cline/plugins/memory.ts` |
| Devin CLI/Local | `${XDG_CONFIG_HOME:-~/.config}/devin/config.json`, nested `hooks` |

OMP, Amp and Cline loaders import managed factories from
`~/.memory/agents/native/`, alongside shared `process.mjs`. OMP's root follows
`PI_CONFIG_DIR`; `OMP_PROFILE` takes precedence over `PI_PROFILE`. A named
profile uses `<root>/profiles/<name>/agent/extensions/memory.ts` and ignores
the default profile honors `PI_CODING_AGENT_DIR`, resolving a relative value
against the working directory.

All five shell registrations allow 10 s (Gemini: 10000 ms; Copilot:
`timeoutSec: 10`) around a 9850 ms native command deadline, leaving 150 ms for
handoff. The manual hook command still defaults to 8000 ms. OMP and Amp normal
plugin calls allow 12000 ms around an
11850 ms native deadline. OMP switch/shutdown allows 1700 ms around 1550 ms;
Amp disposal shares a total 2400 ms across threads. Cline hooks and disposal
allow 2400 ms around 2250 ms. These are bounds, not guaranteed drain time.
Amp disposal is cleanup, not a synthetic session-end event.
Recall reserves `min(200 ms, remaining time / 10)` for cleanup after input and
setup, leaving the rest as the work budget for authentication and provider
HTTP calls. Capture-only and end events retain a cleanup reserve of half the
remaining time, capped at 4000 ms. These internal allocations do not extend
the host deadline or acknowledge capture delivery.

Cursor imports Claude hooks by default. Its native installation keeps imports
enabled and refreshes only the known memory-managed shared adapter with a
maintained selective provider filter. For verified Cursor event payloads, the
native memory integration takes precedence over **all** memory-owned
providers in inherited Claude hooks, including older settings/accounts.
Verification requires the documented raw `cursor_version`, `conversation_id`
and `generation_id` fields, not ambient environment markers alone. Foreign
ACLP providers and Claude preferences remain unchanged.

Selection depends on the validated native registration, not reading its
credentials. If that native account is unavailable, imported memory providers
for another account do not resume capture as a fallback. Custom or unmanaged
legacy handlers cause an explicit preflight conflict; reinstall the managed
Claude adapter before combining it with native Cursor hooks. See
[Cursor third-party hooks](https://cursor.com/docs/reference/third-party-hooks).

Devin also imports Claude hooks by default, but ambient Devin environment
markers can reach a real Claude subprocess and are not sufficient evidence to
filter its providers safely. Native Devin therefore refuses installation when
memory Claude hooks would be inherited. Standalone native Devin is supported;
coexistence requires that the user has explicitly disabled effective Claude
imports in Devin. memory does not disable them automatically. That choice
disables **all** Claude imports, not just memory hooks.
The reverse Claude installation and simultaneous Devin/Claude selection also
refuse before login when imports are enabled. This includes managed adapters;
upgrading the shared SDK does not make Devin identification safe.

Effective configuration is checked at installation time; later manual,
workspace or organization changes can reintroduce conflicts.

Examples use the canonical target IDs; existing install options still apply:

```bash
memory install omp --dry-run
memory install cursor
memory install gemini-cli --url https://memory.example.com --namespace team
memory install copilot-cli
memory install kiro-cli
memory install amp
memory install cline-cli
memory install devin-cli
```

All eight native registrations pin the resolved absolute settings path,
including the default. Selection precedence is explicit
`--settings-file /absolute/path/to/harness.json`, then
`MEMORY_HARNESS_CONFIG`, then the home default. Installed native calls isolate
ambient provider/account overrides rather than switching the selected account.
Local loopback installations do not require login. For remote services, see
[Connect to a secured remote service](#connect-to-a-secured-remote-service) for
the OAuth device flow and client token behavior; hosted identity-provider and
account administration are outside the OSS edition.
Interactive setup checks agent selection and profile/coexistence compatibility
before writing hooks. Codex, OpenCode and Hermes can share a custom native
profile when given that same settings file explicitly. A mixed selection of
custom-profile native targets with Claude Code or OpenClaw is refused before
writing because those installers cannot select that file; setup never silently
falls back to the default account.

The native command accepts one bounded JSON object on stdin:
`memory hook <harness> <event> [--settings-file <absolute path>] [--timeout-ms <milliseconds>]`.
Install generates host-specific events and response dialects; do not copy a
different host's hook JSON. Invalid command syntax is an error. Runtime,
configuration, provider and native-input failures fail open with an empty
host-valid response and bounded non-secret diagnostics, never a fabricated
capture acknowledgement or permission decision.

Native observers retain original user text and selected safe file paths and
operation metadata only, not assistant text as user instructions, raw tool
results, code, diffs, attachments or secret-bearing shell commands. Recall
uses an SDK budget of 8 items, 8192 bytes and 2000 estimated tokens; token
accounting is inexact. Host deadlines can cut cleanup short, including the
provider's four-second event drain.
Native recall automatically supplies a soft `semanticBudgetMs`, derived from
remaining work time minus roughly 1000 ms for lexical/graph retrieval, memory
fetching, rendering and IPC. The budget starts at service recall entry, so
projection/setup time consumes it. Query embedding gets one bounded attempt,
without retries. If the budget expires before embedding starts or finishes,
recall computes the existing fresh lexical/BM25+graph path for the current
query and authorized namespaces, marking the result `degraded: true`.

This is not a hard overall response-time guarantee. Cold storage or CPU work
can still exceed the native deadline, especially Cline's 3 s host limit, and
fail open without context. A warm response does not establish cold-start
reliability. No stale context, fake vectors, global model-setting changes or
retry beyond the host deadline are involved. Unbudgeted API callers retain
their existing embedding timeout/retry behavior.

Capture notifications are bounded and best effort. Already committed server
pending buffers persist, but there is no durable client offline outbox,
restart-wide pending replay, or replay of missed request-time injection.
A known threshold rollback gap can lose the triggering new turn when the
provider fails. This integration adds no queue or retry guarantee.

The frozen Node CLI does not implement or advertise these native installers or
the hook runtime. If an old Node entry point must be retained, set
`MEMORY_BIN=/absolute/path/to/memory` to forward the **whole command** to
Rust. Recognition of a target in portable identity metadata does not establish
Node installer support.

Primary host references: [OMP extensions](https://github.com/can1357/oh-my-pi),
[Cursor hooks](https://cursor.com/docs/hooks),
[Gemini hook reference](https://geminicli.com/docs/hooks/reference/),
[Copilot hook reference](https://docs.github.com/en/copilot/reference/hooks-reference),
[Kiro V3 hooks](https://kiro.dev/docs/cli/v3/hooks-migration/),
[Kiro stdin identity](https://github.com/kirodotdev/Kiro/issues/9687),
[Kiro prompt fields](https://github.com/kirodotdev/KiroCrew/blob/main/docs/reference/kiro-cli/hooks.md),
[Amp plugins](https://ampcode.com/docs/customize/plugins),
[Cline plugins](https://docs.cline.bot/sdk/plugins),
[Devin hooks](https://docs.devin.ai/cli/extensibility/hooks/overview).

### Upgrading from the HTTP hooks

Reinstalling migrates an older install in place:

- Hook handlers from earlier releases that ran `nevermem-hook.mjs` or `nevermem hook <event>` are
  removed, including the `SessionStart` and `SessionEnd` ones. Hooks you added
  yourself stay.
- A `~/.config/opencode/plugins/nevermem.ts` from an earlier release is deleted.
  A file of that name that memory did not write is kept, with a warning.
- `harness-cache.json` is deleted.

`memory install <harness> --dry-run` lists every file it would write or
remove and the commands it would run.

Verify a client:

```bash
memory doctor
```

Doctor checks that the adapter matches the version memory ships, that
the hook config runs it with `--timeout-ms` and no old handler remains, that
every registry entry is an ACLP 0.1 manifest with an executable command and
that each harness is served by exactly one memory entry. It then starts each
registered bridge, initializes it, sends one resolve and expects it to exit
within 5 s, showing the bridge's stderr when it does not. It also flags a
leftover generated plugin and any credential in a written harness file. Every
failure names the `memory install <harness>` that fixes it.

## Updating an installation

After pulling a new version:

1. Run `pnpm install --frozen-lockfile` and `pnpm build` in the checkout.
2. Restart the memory server or redeploy the container.
3. Rerun `memory install <harness>` on clients when hook behavior changed.
4. Restart the affected harness. OpenCode uses `opencode service restart`.
5. Run `memory doctor` from a client.

Stored memory remains in the configured data directory or `/data` volume. Do
not replace or remove that storage during an application upgrade.

## More detail

- [Import documents](document-import.md)
