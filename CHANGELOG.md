# Changelog

All notable changes to Superaligned. Generated from conventional commits with `git cliff -o CHANGELOG.md`.

## [0.6.58] - 2027-01-01

### Fixes

- **memory:** A recall waits at most 2.5 seconds for a query embedding and then falls back to keyword search while the provider call keeps running, so a model that is still loading is ready for a later prompt
- **cli:** Setup, import and doctor messages now say learning instead of extraction

## [0.6.57] - 2026-12-31

### Fixes

- **memory:** A repeated `update` of an entity, or `correct` without a type, with the same `idempotency_key` gets the answer of the first call, also when the memory was changed, closed or erased in between. Before, the repeat could answer 409 or 404 although the first call was saved. A call that an older server saved can still answer 409 when it is repeated after the update

## [0.6.56] - 2026-12-31

### Changes

- **worker:** OpenCode and Pi no longer read your own rule files when the worker learns with them, and OpenCode no longer gets the text of your own `build` agent. With Goose, the model sees only the names of your skills, not their descriptions or texts, except for a skill whose name has a vertical bar between spaces, a line break or a space at the end. An older Goose without `goose skills list` still shows them all
- **worker:** A run with Goose stops when `goose skills list` fails, except in an older Goose that does not have this command

### Fixes

- **worker:** A save whose answer gets lost is sent once more with the same key and stored once. Before, the session ran again and memories could be stored twice. When the second answer is lost too, this can still happen
- **worker:** A save is no longer refused because the model used the same key in another session. Before, such a save could be missing, in some cases without a word
- **cli:** `superaligned init` and `config learning` keep the old worker configuration beside the new one when a saved API key would go, and print where it is. Before, the key was lost

## [0.6.55] - 2026-12-31

### Features

- **memory:** Pin and unpin a memory with `update_lifecycle` and `pinned`. A pinned memory stays pinned when the clean-up joins it with another one
- **playbooks:** The clean-up and `superaligned tidy` join playbooks that are the same in name, goal, workspace and every step, and move their links to the one that stays. Playbooks that are only alike still wait for your yes

### Changes

- **worker:** When the worker learns with Claude Code, Codex, OpenCode, Pi, Goose, Copilot or Plasma, that program gets only the memory tools for the run: no shell, no files and no other MCP servers. Goose can still read the skills on your computer, and OpenCode and Pi your own rule files
- **worker:** Cursor, Antigravity and Amp are told to use no shell and no files. This is not yet seen in a run with an account. Cursor still reaches your own MCP servers, Antigravity the tools that you always allow, and Amp the tools on its own servers
- **worker:** OpenCode learns with the model in your configuration, or else with the one of your newest session. The worker stops with a clear message when there is none
- **cli:** The learning options have the same names as the settings
- **logs:** Service logs have a size limit and a time on every line, and a successful read is no longer logged

### Fixes

- **worker:** Sessions wait when the memory server is stopped, restarting or offline before their run starts, and are learned once it is back. Before, a session could count as learned in that time although nothing was saved
- **worker:** Sessions also wait while the network is away, and failed ones are tried again
- **worker:** A session counts as learned only when a save went through or the model had nothing to save, with every program
- **worker:** When a save of a session never arrives, also because the server went away during the run, the worker tries the session three times and then sets it aside, so the other sessions go on
- **worker:** A path to a picture in a session no longer attaches that picture with Copilot and Goose
- **worker:** A prompt says when memory was not available for it
- **worker:** Run folders are readable only by you on macOS and Linux. Those that a stopped run left behind are removed after a day, when the worker starts
- **worker:** The background worker changes an existing playbook without dropping the properties it does not mention
- **playbooks:** A playbook counts one outcome per session, so its "VERIFIED" number no longer grows when the same session is reported again
- **playbooks:** Replacing the properties of a playbook keeps its success and failure counts, last check time and last agent
- **playbooks:** An outcome reported for a playbook that was joined with another counts for the one that was kept
- **memory:** The clean-up reports proposed memories that were seen in one more session
- **engine:** Two servers that start at the same time on an empty database both start. Before, one could answer 503 until it was restarted

## [0.6.54] - 2026-12-31

### Features

- **worker:** Learn for a Superaligned Cloud account on your own machine with `superaligned-worker fetch` and your own model. Superaligned Cloud does not offer the token for it to every account yet

### Fixes

- **worker:** When the worker learns with Claude Code, a path such as `@/path/to/file` in a session no longer attaches that file from your machine to the request. Update if your worker uses the `claude-code` provider
- **worker:** A session counts as learned only when the model gave a proper ending. With Claude Code and Codex, a save that did not arrive makes the worker try the session again
- **worker:** A model account without credit is reported at once instead of being tried again like a rate limit
- **worker:** Codex runs with its browser, computer and image tools turned off

## [0.6.53] - 2026-12-30

### Changes

- **installers:** The Windows setup and the macOS package show colored squares, and the logo is gone from the Windows pages

## [0.6.52] - 2026-12-30

### Features

- **worker:** Give agents your saved rules when a session starts (`session_rules`, on by default; turn off with `superaligned config disable session-rules`)
- **worker:** Show you once at the next prompt when an agent or the background worker replaces a memory you stated, with the old text, new text, and `superaligned memory restore <id>` command (shown in Claude Code, Codex, Droid and Qwen Code without sending it to the model)

### Fixes

- **openclaw:** `superaligned connect openclaw` installs `@superaligned/openclaw@0.3.6` and prints how to accept plugin capabilities when run without a terminal

## [0.6.51] - 2026-12-30

### Changes

- **openclaw:** `superaligned connect openclaw` always uses the npm plugin `@superaligned/openclaw`. Before, a local setup got a separate extension named `aclp` when `openclaw` was not on the PATH. Connect now changes nothing in that case and prints the command that installs the plugin. An extension that is already there keeps working until you connect again

### Fixes

- **recall:** In a small graph, a question finds both memories when two are about the same topic, for example an old and a new launch city. Before, a second memory on the topic could hide both

## [0.6.50] - 2026-12-30

### Changes

- **migrate cloud:** The graphs that Superaligned Desktop made for each project now go to the `default` cloud graph instead of a graph with a name like `p_550e8400e29b41d4`. Memories that are already there are not copied twice. Your own named graphs keep their names

### Fixes

- **init:** The local database installs on Ubuntu 22.04. A Linux system that is too old for it, with glibc before 2.35, gets a message that names the other choices

## [0.6.49] - 2026-12-30

### Fixes

- **import:** Sessions of chats in Superaligned Desktop are skipped, because the app sends them for learning itself. The output and `--json` (`skipped_app_sessions`) show how many. This needs a version of the app that lists its sessions
- **hooks:** In a chat of Superaligned Desktop, the hooks of an agent such as Cursor no longer send the chat to Superaligned a second time. A chat that you continue in a terminal is still learned, unless it is in a space
- **worker:** Learning from a chat in a space of Superaligned Desktop can no longer change a playbook, which belongs to all spaces. It also no longer reports whether a playbook worked; the agent in the chat still can
- **worker:** With `provider = "cloud"`, what is learned from a chat in a space now stays in that space too. Superaligned Cloud checks this itself, so versions from 0.6.47 on get it without an update

## [0.6.48] - 2026-12-30

### Fixes

- **engine:** The first search in a large graph gives results again. After a start, or when nobody had searched for 15 minutes, the engine builds its word index, and with 43,000 memories on one CPU this took longer than the limit of 5 seconds, so the search failed. The index is now built about five times faster with the same results, the first recall is about twice as fast, and a search without `timeout_ms` may take 15 seconds

## [0.6.47] - 2026-12-30

### Fixes

- **engine:** A memory with a `space:` tag stays in its space when memories are merged, corrected or replaced. A merged memory keeps that tag, and `correct` keeps it unless you name another space. Other tags are not taken over, as before
- **engine:** The same text can be saved in more than one space. Before, only the first space kept it, and the second one never found it
- **worker:** What is learned on this computer from a chat in a space of Superaligned Desktop stays in that space. No playbooks are learned from such a chat, and Cursor, Antigravity and, on Windows, Goose cannot learn from it. Learning in Superaligned Cloud does not ensure this yet
- **worker:** Long sessions are learned to the end with newer Claude models, which can refuse a request when the list of tools changes on the way
- **worker:** OpenAI models from GPT-5.6 on work for learning and as the helper model

### Changes

- **config learning:** The setup offers current models for learning on this computer: Claude Haiku 5.5 or Sonnet 5.6, GPT-6 Luna or GPT-5.6 Luna, and Gemini 3.5 Flash-Lite or 3.8 Flash. A model that you chose before stays. If you use `gpt-4.1-mini` with an OpenAI key, run `superaligned config learning` before 14 January 2027, when OpenAI shuts it down

## [0.6.46] - 2026-12-30

### Features

- **init:** With memory in Superaligned Cloud, learning in the cloud is the first choice, also before an AI provider is connected in the account. A choice that you made before stays. A setup without questions still learns on this computer
- **cli:** When the cloud cannot learn yet, `init`, `config learning` and `status` say what is missing, and that finished sessions wait until then
- **cli:** `superaligned config provider` sets up the model providers of Superaligned Desktop from a terminal or a script: `list`, `show`, `add`, `update`, `test` and `set-default`, all with `--json`. The API key is read from stdin or from an environment variable and is never printed. It needs Superaligned Desktop 0.2.20 or newer

### Fixes

- **worker:** Sessions of OpenCode 2 are learned. Superaligned got the prompts but never the answers, and it took the project from the wrong folder. After the update, restart OpenCode once
- **server:** The log names the tool that an agent called, so that a slow one can be found. It never holds what the agent sent

### Changes

- **cloud:** Superaligned Cloud is now at `https://platform.superaligned.to`. `superaligned login`, `superaligned use cloud` and `superaligned use local` change a saved `https://app.superaligned.to` to it, for the worker too. You stay signed in, and the old address keeps working. A sign-in of the desktop app keeps its address until the app changes it
- **worker:** A worker of an older version that still runs after `superaligned login` needs a restart. `superaligned update` and `superaligned use cloud` restart the background worker. If OpenClaw is connected, run `superaligned use cloud` after `superaligned login`
- **cloud:** Both addresses count as the same cloud. Files you already imported are not imported again, and `superaligned migrate cloud --resume` accepts either address
- **connect:** Agents with their own sign-in, such as Claude Code and Codex, may ask you to sign in again at the new address

## [0.6.45] - 2026-12-29

### Features

- **mcp:** Agents see 8 tools instead of 26: `recall`, `search`, `remember`, `correct`, `forget`, `list`, `get` and `playbook_report`. Their descriptions are short and take about 1,800 tokens instead of 10,700. The list is at `/mcp?tools=core`. `/mcp` still lists all tools, and every tool can be called by name at both addresses
- **mcp:** The arguments are now called `query`, `text` and `project`. The names from before, `prompt`, `content` and `workspace`, keep working on every tool
- **mcp:** `correct` keeps the type of the old memory, unless you give another one. In the short list, `get` also shows what a memory is linked to, and `list` shows only memories, newest first
- **mcp:** `search` looks only for the words you give it. Pass `task_context: true` to also use the current task, as before
- **connect:** `connect`, `init`, `use`, the plugins and `superaligned mcp` give agents the short list. Agents that are already connected get it when you run `superaligned connect <agent>` again
- **cli:** The commands have plain names. `superaligned --help` shows 24 of them in four groups: Memory (`recall`, `search`, `remember`, `correct`, `forget`, `list`, `show`), Set up, Look after and More. The old commands and options still work, except the two named below. In a terminal it prints one line that names the new one
- **cli:** `superaligned start` runs Superaligned in the background, `superaligned stop` stops it, and `superaligned start --here` runs the server in the terminal
- **cli:** `superaligned status` also shows the background service, the worker and whether search by meaning is on. `superaligned status --logs` prints the log, and `superaligned doctor --retry` tries conversations again that could not be saved
- **cli:** `superaligned doctor` also checks the model that learns from your conversations
- **cli:** `superaligned forget <id>` erases a memory for good and asks first in a terminal. `--yes` skips the question
- **cli:** `superaligned tidy` cleans up memories, leftovers and playbooks that are the same in one go. It erases and joins only after a yes, with `--yes` or with `--merge`, and `--dry-run` shows what would change
- **cli:** `superaligned export --pack` writes a pack file, and `superaligned import <file>` recognises one. The help of `import` lists every source, among them ChatGPT, Claude and Obsidian
- **cli:** `superaligned import claude-memory` says that Claude Code may keep its memory in your account when it finds none on this computer
- **cli:** `superaligned config` shows the ten settings a person changes most, and `superaligned config show --all` shows all of them. `config learning` chooses the model that learns, and `config embeddings` sets up search by meaning
- **cli:** `superaligned graph rename <graph> <name>` renames a graph

### Fixes

- **worker:** An agent that learns keeps all its tools when Cursor or Antigravity has its own `superaligned` entry in its settings

### Changes

- **worker:** The helper model that rewrites found memories stays off until you turn it on with `superaligned config enable helper-model`. Before, it started by itself when a base URL and a model were set, also when it took both from the settings of the learning model. A `mode` in your `worker.toml` keeps its meaning

### Removed

- **worker:** The worker no longer exports metrics and traces. `[telemetry]` and `metrics_address` in `worker.toml`, `--metrics-listen` and `SUPERALIGNED_WORKER_METRICS_ADDRESS` are ignored with one line in the log. The metrics and traces of the engine stay as they are
- **cli:** `superaligned uninstall` and `superaligned memory briefs` are gone. Use `superaligned disconnect <agent>` and `superaligned list`

## [0.6.44] - 2026-12-29

### Features

- **engine:** The list of graph events accepts `since`, a point in time, and returns only the events from then on
- **migrate:** The dry run of a move to the cloud names the types that the cloud schema does not have

### Fixes

- **engine:** A corrected memory stays in the project and topic of the memory it replaces, and one that applies everywhere still does, unless you give new values
- **engine:** Correcting a memory to a text that is already known retires the old memory. Before, both stayed active
- **engine:** Saving something on purpose that Superaligned had already learned by itself makes that memory active at once
- **engine:** A procedure that you save with `remember` is used at once. Before, it was held back like one that Superaligned learned by itself
- **engine:** Search by meaning finds a changed memory by its new text right away. A memory whose search data is not ready yet no longer makes the search fail, and a change to a model with another vector size no longer stops the rest from being prepared
- **engine:** A search that ran into its time limit no longer slows down the next request to the same graph
- **engine:** The number of active memories no longer includes retracted ones
- **hooks:** Before an ordinary shell command, an agent gets at most two rules, and only rules that fit the command. Commands that only read or look something up get none. Before, almost every command got several rules that had nothing to do with it
- **worker:** When the agent that learns reaches its usage limit, sessions wait and are tried again every 30 minutes. Before, they were given up after a few tries
- **worker:** `superaligned worker retry` leaves failed turns in place when the running worker refuses or does not answer, and says what to do next. Turns also keep waiting when the file for failed turns cannot be written
- **worker:** Only you can read the prompts and replies that the worker keeps on disk
- **worker:** When learning moves to another agent, the path of the old agent is forgotten
- **hooks:** Pi, OpenCode, Amp, Cline and OpenClaw keep running when a turn is too large for the hook. Run `superaligned connect <agent>` again to get the new plugin file
- **import:** `superaligned import` imports files again when the server is a different one
- **migrate:** A move to the cloud that resumes after the local graph changed copies everything that is left
- **update:** The update notice names the right way to update for your installation
- **hermes:** A memory that is corrected to the text it already has is kept

### Performance

- **engine:** Requests to a graph with a schema wait less for the database, and opening one graph no longer holds up requests to the others
- **engine:** The server frees the memory of a word search index 15 minutes after its last use, and closes graphs that were not used for a day also when search by meaning is off
- **hooks:** In very long sessions only the end of the transcript is read to count tokens and find the last reply

## [0.6.43] - 2026-12-29

### Fixes

- **hooks:** `superaligned connect` replaces the entries that an old version of the desktop app left in the settings of an agent

### Performance

- **recall:** The first question after a break is as fast as the others. The engine keeps a graph open for 24 hours without use. Before, it closed a graph after 15 minutes and had to load it again, which took about 3 seconds with 40,000 memories. The limits for memory use stay the same

## [0.6.42] - 2026-12-28

### Performance

- **engine:** Large graphs open faster on a small or hosted database. When a graph opens, the engine tidies the tables of its nodes and edges if they need it, and the database repeats that after 2 percent of changes. A page far back in a graph no longer reads the whole table. The graph stays in use meanwhile

## [0.6.41] - 2026-12-28

### Features

- **engine:** Keys, passwords and card numbers are removed from what agents save, before it is stored. The agent is told that something was removed

### Performance

- **engine:** Usage numbers of a graph with 40,000 recalls take under a second. Before, they took close to a minute, and they stopped working at 30 days
- **recall:** Recall in a graph with long sessions uses about a seventh of the processor time. Finding the memories before and after a match no longer compares the ids of the whole session letter by letter
- **engine:** The size of a graph is counted once per change. Reading it again takes 2 milliseconds, down from 45
- **engine:** Reading a graph with 42,000 memories page by page takes about 2 seconds on a small database, down from 38. A page no longer sorts the whole graph. New indexes are added when the engine starts, and the graph stays in use while they are built

## [0.6.40] - 2026-12-28

### Fixes

- **engine:** The cleanup of duplicate memories merges two memories only when one repeats or completes the other. Before, facts that only looked alike, such as two different numbers or a rule and its exception, could be merged and one was lost
- **cli:** `superaligned import` of a document that changed since the last import retracts the memories whose text is no longer in it. Memories that you corrected by hand stay, and so does text that another imported document still has

### Documentation

- The HTTP quick start finds the procedure it saves

## [0.6.39] - 2026-12-28

### Features

- **cli:** `superaligned init` first asks where your agents keep their memory: on this computer or in Superaligned Cloud. Choosing the cloud signs you in, moves every agent that is already connected, and offers to copy the memories of this computer. Choosing this computer moves the agents back
- **cli:** Agents that are installed but not connected are offered in a list when you set up the cloud. Before, all of them were connected without asking
- **cli:** If the sign-in fails or you press Ctrl+C, setup lets you try again or use this computer
- **cli:** After a move to the cloud, `superaligned init` and `superaligned use cloud` say how each agent signs in, such as `/mcp` in Claude Code
- **cli:** The browser page after sign-in has a new look

### Fixes

- **cli:** `superaligned init --cloud` no longer signs in again when you are already signed in to that server
- **cli:** `superaligned init --cloud` names `superaligned migrate cloud` for local memories. Before, it printed two commands for a context pack

## [0.6.38] - 2026-12-27

### Features

- **engine:** `vector_memory_mb` (`SUPERALIGNED_VECTOR_MEMORY_MB`) sets how many megabytes of search vectors stay in memory across all graphs. The default is 512. Before, it was always 192, and recall got slow when several large graphs shared one server

### Fixes

- **recall:** A question with a word that no memory contains, or with the wording of a replaced memory, finds the memory
- **recall:** The task prompt of a session can add memories and no longer hides the ones the question finds. A prompt from another session or workspace is never used
- **recall:** With `passthrough`, saved questions no longer hide memories or come ahead of them
- **worker:** A memory is added to a prompt only when both share two meaningful words, or one if the question has only one
- **worker:** With `passthrough`, importing a document again after its text changed saves the new text. Before, the change was ignored
- **engine:** An idempotency key that is used again with a different body is refused with 409. Before, the new body was ignored
- **cli:** `superaligned recall` prints only the memories. `--json` prints the full answer
- **cli:** `superaligned init` checks that Ollama runs and offers to download the model
- **cli:** `superaligned init` asks where memories should be stored
- **install:** Run as root without an existing setup, `install.sh` stops before it installs anything and says what to do instead, because the local database cannot run as root

### Performance

- **engine:** Imports are much faster: 3,600 memories into a graph with 30,000 take 18 seconds instead of 8 minutes
- **engine:** Recall needs fewer trips to the database, which helps most when the database is on another machine
- **engine:** At the first start, three indexes are built in the background for each graph. Saves and recalls keep working meanwhile

## [0.6.37] - 2026-12-26

### Features

- **cli:** `superaligned memory replaced` shows the memories that a newer one replaced in the last days: old text, new text, when, who and why
- **cli:** `superaligned memory restore` brings a replaced memory back
- **engine:** `list` and the query API take `replaced: true`

### Fixes

- **engine:** Correcting a memory that was already replaced now replaces its newest version. Before, two active memories stayed that contradicted each other
- **engine:** `retract` with the id of a replaced memory names the current one
- **worker:** A memory that was shown early in a session for a weak match is shown again when a later prompt fits it clearly better (thanks to @trixxlab)

### Performance

- **engine:** `list` on large graphs is much faster: about 20 ms instead of 620 ms of server time with 40,000 memories

## [0.6.36] - 2026-12-26

### Performance

- **engine:** Recall on large graphs is much faster: about 50 ms instead of 190 ms of server time with 30,000 memories, without the time to embed the question
- **engine:** The first recall after a save no longer rebuilds every index of the graph
- **engine:** A question asked again within an hour needs no new embedding call
- **engine:** Hooks get about 10 KB per recall instead of more than 1 MB with 30,000 memories. A recall with `trace` and `withMemories` and without context now returns a short trace; `fullTrace: true` returns the whole trace

## [0.6.35] - 2026-12-26

### Fixes

- **cli:** On Windows, `superaligned init` and `superaligned serve` no longer wait forever after they start the local database, and `init` leaves no database running behind it

## [0.6.34] - 2026-12-26

### Features

- **cli:** With Superaligned Cloud, `superaligned service` runs only the worker in the background, on macOS, Linux and Windows. No local server is started, and one that is already installed stays as it is
- **cli:** `superaligned init --cloud` asks in a terminal whether to keep the worker running in the background
- **cli:** `superaligned service install` says so when another worker, such as the one of the desktop app, already runs, and installs no second one

### Fixes

- **worker:** Superaligned access tokens are removed from session text, like other keys and passwords
- **cli:** `superaligned use local` tells you how to start the local server when only the worker is installed

## [0.6.33] - 2026-12-26

### Features

- **cli:** After `superaligned login`, the browser shows the result in the same look and font as Superaligned Cloud, in light and dark

## [0.6.32] - 2026-12-26

### Features

- **worker:** The worker can learn through Superaligned Cloud with the AI provider connected in your account: `superaligned worker setup --provider cloud`. Session text is sent to Superaligned; secrets that Superaligned recognizes are removed on your computer first, and only text collected while this choice is active is sent
- **cli:** `status` and `doctor` say whether learning works, what waits, what failed and how to fix it
- **cli:** ChatGPT sign-in is no longer part of the local setup and `--provider chatgpt` is gone. `--provider codex` learns with your own Codex login, and accounts connected in Superaligned Cloud work through `--provider cloud`

### Performance

- **worker:** With an Anthropic key, the prompt and the conversation are cached between steps, which lowers the cost of learning

### Fixes

- **worker:** A session that is sent again after a lost connection is sent in the same parts, so it is not learned twice
- **worker:** The output of a failed agent CLI no longer appears in `status`
- **worker:** A spool line that was cut in the middle of a character no longer stops the worker from starting
- **cli:** In cloud mode, `status` no longer suggests `superaligned service install`, which also starts a local server

## [0.6.31] - 2026-12-26

### Fixes

- **playbooks:** A playbook without steps no longer appears in lists, recalls, duplicates or reuse, and agents can no longer save one
- **pack:** An import links playbooks to their steps before it sends memories, so an import that stops early no longer leaves playbooks without steps
- **pack:** An import skips only the items that the server refuses and reports them, instead of stopping at the first one; `migrate cloud` does the same for edges

## [0.6.30] - 2026-12-26

### Performance

- **engine:** A usage report updates only the memories it names, instead of making the next recall load the whole graph again
- **engine:** A save changes the graph held in memory in place, and vectors in memory take half the space, so twice as many fit

### Fixes

- **cli:** First run and `superaligned doctor` say more clearly what to do next

## [0.6.29] - 2026-12-26

### Performance

- **engine:** Recalls keep the vectors of a graph in memory when the database has no vector extension, instead of reading all of them from the database each time

## [0.6.28] - 2026-12-26

### Performance

- **engine:** Saving a memory no longer reads every other memory of the same session, so saves stay fast in large graphs

## [0.6.27] - 2026-12-26

### Fixes

- **cli:** On Windows, `superaligned update` no longer fails when another program still has the previous version's backup open

## [0.6.26] - 2026-12-25

### Changes

- **schemas:** Ontologies are now called schemas in the CLI, the API, the agent tools and the docs. The old names still work
- **cli:** `superaligned graph schema` replaces `superaligned graph ontology`, and `--schema` takes a YAML file or a schema name such as `default` or `coding@2`
- **api:** `/v1/graphs/{graph}/schema` replaces `/ontology`. Requests accept `schema` or `ontology`, and responses carry both. The scope is now `schema-admin`
- **mcp:** The tools are now `schema_get`, `schema_bind` and `schema_import`. Update the server and the worker together: a 0.6.25 worker looks for `ontology_get` in the tool list of the server
- **cli:** `superaligned graph create --schema <file>` names the paired schema `<graph>_schema`. It was `<graph>_ontology`

### Fixes

- **worker:** On Personal Cloud the worker no longer asks for clean-up that the cloud runs itself, so its log stays quiet
- **cli:** Without systemd, `superaligned service install` tells you to keep `superaligned-worker` running too (#115)

## [0.6.25] - 2026-12-24

### Changes

- **cli:** `superaligned login` signs in with OAuth in the browser, or with a page and a code when there is no browser. The session refreshes itself. `--token` and `--token-stdin` still work, for example in CI
- **cli:** `superaligned connect` writes no token into an agent's config on Personal Cloud, and a second `connect` removes one from an earlier version. Agents that support OAuth sign in themselves; the others use `superaligned mcp <harness>`, which follows your session
- **worker:** The worker and the hooks follow and refresh the same session. An agent whose token was replaced while it ran runs again, so its memories are not lost
- **sdk:** The Rust client takes a token source that can refresh after a 401
- **openclaw:** `superaligned connect openclaw` lets OpenClaw ask for your consent in the terminal. On Personal Cloud it needs `@superaligned/openclaw` 0.3.5, and changes nothing if that version cannot be installed
- **plugins:** The Personal Cloud plugin also works in ChatGPT and Codex

### Security

- **cli:** Tokens go only to the server they belong to, sign-in over plain `http` to another computer is refused, and config backups no longer hold tokens

## [0.6.24] - 2026-12-24

### Changes

- **recall:** With embeddings off, recall also finds other forms of a word, so "can I run the migration" finds "Never run migrations before 6pm". The exact form still counts more
- **recall:** A folder path as workspace (`/Users/me/repos/shop`) finds memories saved under the project name (`shop`)
- **cli:** Procedures saved with `superaligned remember` come back in recall. Before, they waited for another session to confirm them
- **cli:** `superaligned service install` says what to run instead when there is no systemd, and the installer prints the `export PATH` line
- **mcp:** The `remember` tool lists its default types

## [0.6.23] - 2026-12-24

### Changes

- **engine:** `session.usage` events are listed only to the account that recorded them, so people who share a graph no longer see each other's session stats
- **engine:** Gave the `ontology` parameter of `graph_create` and `ontology_bind` a type in the MCP tool list
- **packaging:** The Windows installer stops the service before setup and starts it again after
- **hermes:** Added a native memory plugin for Hermes Agent
- **plugins:** Added a plugin for Claude Code, Cursor and Gemini CLI, and a Personal Cloud plugin that connects to the hosted server
- **cli:** Setup shows the GitHub link once when it is done

## [0.6.22] - 2026-12-24

### Changes

- **migrate:** Added the shared `superaligned-migrate` crate and one-command `superaligned migrate cloud` (plus `superaligned use cloud --migrate`) with exact content-hash/entity-key diffing, normalized ontology migration, playbook-scoped step dedup, 402/413/10-graph preflight, byte-bounded 413-bisecting batches, `429 Retry-After` backoff, resumable `0o600` checkpoints, `--scrub-pii`, `--ndjson` progress events, and lossless `pack export`/`pack import` delegation
- **engine:** Extended `POST /v1/graphs/{graph}/apply` with lossless `"write"` metadata/timestamp/provenance preservation (with collision-free IDs and reserved-key/provenance hardening), idempotent `"add_node"` (`if_absent_by_name`, `if_absent_by_fields`) and `"add_edge"` (`if_absent`) deduplication, per-batch lookup caching, and multi-window hash matching
- **cli:** Protected Desktop-managed `sa_desktop_` tokens from `superaligned logout` revocation and added live loopback `service.url` discovery in `use local` with TCP reachability fallback to `config.toml`
- **worker:** Added Unix `SIGHUP` reload with persistent signal receivers so config and token updates reload cleanly without dropping shutdown signals

## [0.6.21] - 2026-12-23

### Changes

- **worker:** Stale-memory filtering now detects bare `nightly-YYYY-MM-DD` and Rust-context toolchain pins without requiring the word `"toolchain"`, checks untagged memories referencing the active repository (with `cwd` git-root fallback), and filters stale candidates before async background curation (`dropped_stale` reported in worker health metrics)
- **extraction:** Extractor guidance now tags shared organization operational pointers (such as password-manager vault/item references without raw secrets, org account plans, and shared deployment infrastructure) with `scope="org"` and personal cross-repo pointers with `scope="user"` so workspace-scoped recall admits them across repositories

## [0.6.20] - 2026-12-20

### Changes

- **graphs:** Graphs can now be renamed via `PATCH /v1/graphs/{name}` and the MCP `graph_rename` tool, and the default graph designation can be moved across data graphs cleanly without hardcoded `"default"` restrictions
- **mcp:** Setting `SUPERALIGNED_MEMORY_READ_ONLY=1` enforces a read-only guard across the MCP bridge and hook runtime so temporary chats can recall memory without writing back

## [0.6.19] - 2026-12-20

### Changes

- **recall:** User-level preferences, principles, corrections and project decisions cross workspaces under strict scoping; worktrees route to their repository's graph and read user-level rules from the default graph
- **recall:** Relevance floor and neighbour checks now apply on the vector path, and broad common-word partial BM25 hits require a rare-term anchor so narrow prompts stop filling the token budget
- **worker:** Prompt-time injection defaults to at most 3 items / 300 tokens above `inject_min_score` (0.85, configurable); `PreToolUse` recalls rules for commit, PR, push and deploy actions; `SessionStart` includes a short index of playbooks and workspace decisions
- **search:** MCP `recall` and `search` combine the session's current task prompt with the query by default (opt-out supported), and lexical search patches its BM25 index incrementally with single-flight builds instead of timing out on large graphs
- **hygiene:** Untagged subagent briefs and one-off orders are rejected as standing rules (`superaligned memory briefs` lists existing candidates in dry-run mode); task-scoped instructions (`scope: "task"` or `task:<ref>`) auto-expire after 3 days; stale repo workflows, pnpm scripts, Rust toolchains and dot-paths are dropped before injection
- **usefulness:** Sessions emit `memory.usefulness` verdicts (`used`/`unused`/`misleading`), ranking demotes memories judged unused at least 5 times (`0.6x`), `superaligned playbooks reuse` reports utilization, recall latency p50/p95 and review-only retraction candidates, and `playbook_report` appends recovery guidance instead of overwriting
- **reliability:** Server binds early and warms the default graph in the background with bounded `503 warming` responses and per-phase startup timings in `superaligned service status`; concurrent recalls no longer serialize on projection locks; hooks surface visible `memory offline` / `memory degraded` notices and `service status` explains missing macOS GUI sessions

## [0.6.18] - 2026-12-20

### Changes

- **engine:** Graph statistics now include per-status node counts (`node_statuses`) so dashboards and clients can show exact candidate and active memory totals

## [0.6.17] - 2026-12-19

### Changes

- **engine:** Memories anchored to code are checked against the repository and flagged stale when their file or symbol is gone; unused memories expire
- **worker:** Anchor paths resolve from the session directory, constraint memories are kept, and anchor checks run off the request path with per-repository caching

## [0.6.16] - 2026-12-17

### Changes

- **recall:** Linked memories and memories from the same session are only added when they match the question themselves, so narrow questions return a few relevant memories instead of filling the budget
- **worker:** Optional holdout: set `holdout_rate` to leave a share of sessions without injected context, and compare them with the rest in `superaligned events usage`

## [0.6.15] - 2026-12-17

### Changes

- **playbooks:** The playbook you asked for now ranks above similarly named ones, including playbooks from your other workspaces
- **recall:** Recall stops when relevance drops sharply instead of filling the whole budget, so narrow questions get shorter answers
- **worker:** Rules recalled before a tool runs are matched against the actual command or path, so unrelated preferences are no longer injected

## [0.6.14] - 2026-12-17

### Changes

- **memory:** Agents no longer get back memories written earlier in the same session, so injected context is new information instead of an echo
- **memory:** Rules and corrections about a tool now arrive before the tool runs, and nothing is injected after a tool succeeds
- **curator:** Curated context quotes your memories instead of rewriting them; an item that adds a path, number, name or scope its sources lack is replaced by the source text
- **learning:** A procedure seen once is kept as a candidate until another session confirms it, and instructions given to a subagent stay with that role instead of becoming workspace rules
- **reuse:** `superaligned playbooks reuse` reports injection quality per session and harness: same-session echoes, late warnings, age and kind of what was injected

## [0.6.13] - 2026-12-17

### Changes

- **playbooks:** Playbooks now reach your agents: they get their own context budget, fall back to a compact form instead of being dropped, and are found across workspaces when the current one has none
- **playbooks:** Saving a playbook with an existing name updates it instead of creating a duplicate; `superaligned playbooks duplicates` and `merge` clean up the ones already there
- **playbooks:** `superaligned playbooks export-skills` writes your playbooks as agent skills, and sessions start with a short index of the playbooks available
- **reuse:** Superaligned records what it actually injects into each session, what it left out and why, so `superaligned playbooks reuse` shows delivered versus selected, repeats and tokens per injection
- **usage:** `superaligned events usage` reports per-session tool calls, edits, failures and time to first useful action
- **tools:** Clearer tool descriptions and a shorter rules block help agents use memory at the right moment

## [0.6.12] - 2026-12-16

### Changes

- **recall:** Recall is up to 30x faster on large graphs; searches that match nothing no longer stall
- **sdk:** Retire the Python SDK and Hermes plugin

## [0.6.11] - 2026-12-14

### Changes

- **brand:** Switch README banner and Windows installer icon to Official Black (`#0C0F17`) monochrome C01 identity

## [0.6.10] - 2026-12-14

### Changes

- **brand:** Adopt the canonical C01 logo and Manrope ExtraBold wordmark in the README banner and Windows installer icon
- **worker:** Rename `workers/superaligned-worker` directory to `workers/default` (#66)

## [0.6.9] - 2026-12-14

### Features

- **worker:** Add native Anthropic Messages API provider and tool loop (`provider = "anthropic"`)
- **cli:** Redesign `superaligned init` and `superaligned worker setup` with live probing — Local agent CLI first and recommended, direct ChatGPT sign-in, native Anthropic / OpenAI / Gemini APIs, live Ollama & LM Studio model discovery, OpenRouter, custom OpenAI-compatible endpoints, off, and live Docker status flagging
- **cli:** Add Pi (`pi`) harness support across `aclp-hooks` and `superaligned connect` (30 connectable harnesses: 26 ACLP hooks, 25 MCP clients) and remove `moltis`

### Fixes

- **cli:** Write `"oauth": false` for OpenCode MCP config and honor `CLAUDE_CONFIG_DIR` and `OPENCODE_CONFIG_DIR` across MCP, ACLP hooks, and instructions
- **cli:** Decouple service and worker startup failures, verify live server/MCP/worker health in `init`, and print actionable recovery commands and log paths in `superaligned status` for both local and Cloud modes
- **cli:** Validate full YAML files (`goose`, `hermes`) and preflight ACLP hook configs atomically before writing MCP configs, with file paths in parse errors

## [0.6.8] - 2026-12-14

### Features

- **cli:** Add explicit Local/Cloud mode (`active` in `cloud.json`) and `superaligned use local|cloud` across status, logout, and `init --cloud`
- **cli:** Add `claude-memory` import source for Claude Code auto-memory, plus `superaligned import --dry-run --json` counts and NDJSON progress output
- **cli:** Make `pack export` and `pack import` carry graph edges so local memory moves intact to cloud
- **engine:** Tag extracted memories with `sessionKey` and writer harness provenance and support filtering by both in memory list queries (OpenAPI and TypeScript/Python/Rust SDKs updated)

### Fixes

- **cli:** Default `init --cloud` to the detected harness provider instead of passthrough, skip ACLP hook install when the worker service cannot run, and make `superaligned logout` revoke its token server-side and disconnect harnesses
- **cli:** Retry `ETXTBSY` when smoke-testing freshly staged update binaries on Linux
- **engine:** Default the OpenAI embeddings base URL, log the PostgreSQL error text when `vector` cannot be installed, and invalidate pinned-ontology cache entries safely across overlapping replicas

### CI

- Run engine and SDK CI against a digest-pinned `pgvector/pgvector:pg18` service image

## [0.6.7] - 2026-12-13

### Security

- **openclaw:** The OpenClaw plugin neutralizes `superaligned-memory` tags in recalled content, so a stored memory cannot close the memory block (#59)

### Bug fixes

- **cli:** `connect` and `disconnect` keep a third-party MCP server named `memory`, `bfm` or `bfm-local*`; only loopback entries under those legacy names are treated as Superaligned (#62)
- **sdk:** A recalled memory larger than the context budget is skipped instead of dropping every item after it, in the TypeScript, Python and Rust SDKs (#58)
- **openclaw:** Capture hooks send only the last turn's messages, so long sessions stay under the worker's 1 MiB hook limit (#61)

### CI

- **release:** npm publish jobs check the OIDC token exchange first and name the Trusted Publisher fields npm expects when it fails (#63)

## [0.6.6] - 2026-12-13

### Features

- **embeddings:** Vectors are no longer held in server memory. Each query reads them from PostgreSQL: with an exact scan on plain PostgreSQL, or with a `halfvec` HNSW index when the database offers the `vector` extension, which the server detects and installs on its own with no setting. Stored vectors are kept, so nothing is re-embedded (#49)
- **embeddings:** Named entities such as repositories, tools and people are embedded from their type, label and attributes, so recall finds them by meaning as well as by name (#49)

### Bug fixes

- **embeddings:** Consolidation finds vector duplicates in a freshly started process; before, it read an in-memory index that stayed empty until recall had loaded it (#49)
- **rank:** With no vector hit above the cosine floor, hybrid recall keeps the BM25 order instead of re-sorting it (#49)
- **cli:** `superaligned embeddings status` reports `dims` instead of `ramBytes` (#49)

## [0.6.5] - 2026-12-13

### Bug fixes

- **cli:** `superaligned doctor` reads the storage schema version instead of opening the store, so it no longer creates or migrates schemas. A missing, older or newer schema is reported; only `--fix` creates or migrates it (#50)
- **cli:** `superaligned import openclaw` exits non-zero when it cannot read OpenClaw's database, and an unreadable session is recorded as a failure instead of stopping every session after it (#51)
- **cli:** Worker-mode import writes session transcripts to temporary files with private permissions (#52)
- **cli:** Import idempotency keys include the source, so identical content under two paths is no longer skipped as a replay (#53)
- **cli:** `superaligned update` keeps the `--config` path from the installed service instead of rediscovering one from the current directory (#54)
- **cli:** `superaligned update` stages and checks every binary before swapping any, and reports both the hook and restart warnings when both fail (#55)
- **python:** Hermes requires the SDK release that ships `superaligned.aclp`, and Hermes releases are blocked while a dependency is unpublished (#57)
- **worker:** Lock the Rust SDK at 0.5.0 so `--locked` worker builds pass (#56)

## [0.6.4] - 2026-12-13

### Bug fixes

- **deps:** Bump webpki-root-certs for RUSTSEC-2026-0383 and replace the yanked sha2 release
- **sdk-py:** Validate timeouts and graph names, and enforce the sync client's deadline (#46)
- **hermes:** Surface server error messages and stop work after shutdown (#48)

### Refactor

- Remove unused functions and redundant re-exports (#44)

## [0.6.3] - 2026-12-13

### Fixes

- **worker:** Two rounds before the tool round cap, extraction tells the model to write what it found with `batch` and finish, and the last round offers only `batch`. Chunks where the model kept reading until the cap now end with a write instead of failing (#42)

## [0.6.2] - 2026-12-13

### Security

- **openclaw:** In an isolated group session, `superaligned_apply` checks every node and edge an operation references (`target_id`, `id`, `from`/`to`, `supersedes`, `derived_from`, `superseded_by`, link targets) against the group workspace and rejects the whole batch if any is outside it. Before, a group chat could retract or edit direct-message memories by id (#41)

### Fixes

- **worker:** When extraction hits the 24 tool round cap after at least one successful write, the chunk counts as done instead of failing the whole item. Long sessions no longer fail `superaligned import` on every attempt (#38)
- **cli:** `superaligned connect openclaw` and `disconnect openclaw` change OpenClaw's config through `openclaw plugins install|uninstall` and `openclaw config patch --stdin` when the `openclaw` binary is on PATH, so changes are validated, backed up and hot-reloaded. Direct file edits remain only as the fallback (#40)
- **hermes:** Hermes memory replace and remove are mirrored: the provider finds the previous entry from `previous_content`, then supersedes or retracts it instead of adding a duplicate or doing nothing (#37)
- **sdk-ts:** A non-integer or out-of-range `timeoutMs` returns a typed `ConfigError` or `InvalidRequest` instead of a raw `RangeError` (#39)

## [0.6.1] - 2026-12-12

### Fixes

- **cli:** `superaligned import openclaw` streams each session's events from OpenClaw's SQLite store instead of loading the whole session before parsing. Peak memory no longer grows with the largest session: a 490 MB session had pushed a dry run to ~756 MB RSS on a 4 GB host (#36)

## [0.6.0] - 2026-12-12

### Breaking changes

- **rename:** "bfm" is gone. The crates are `superaligned-engine`, `superaligned-tests` and `superaligned-worker`. Every `BFM_*` env var is now `SUPERALIGNED_*`, with no fallbacks. The `BFM-On-Behalf-Of` header is now `Superaligned-On-Behalf-Of`. The SDKs export `SuperalignedClient` and `SuperalignedError` (TypeScript: `makeSuperalignedClient`). The `bfm.toml` config fallback is removed; `~/.superaligned/bfm.toml` is moved to `config.toml` once (#34)

### Migrations

- **storage:** On first start, the PostgreSQL schemas `bfm` and `bfm_g_<graph>` are renamed to `memory` and `memory_g_<graph>` in one transaction. Graph names can be up to 54 bytes. The engine never touches Superaligned Desktop's `superaligned` role and schema (#34)
- **local:** The managed cluster and `init --docker` rename the role `bfm` to `memory` and the database `bfm` to `superaligned`. The database rename waits until nothing else is connected, then the config's `database_url` is updated. The docker container becomes `superaligned-postgres`, and compose gets a one-shot `db-rename` service (#34)

## [0.5.9] - 2026-12-12

### Fixes

- **worker:** On an HTTP 429 from the LLM provider, the worker waits for `Retry-After` or the provider's "back in Ns" hint (capped at 5 minutes, with jitter) and pauses every call to that provider for the window. Rate limits no longer use up the 3-attempt budget, so a backlog re-queued with `superaligned worker retry` no longer floods a rate-limited pool and fails its turns into `failed.jsonl` (#35)

## [0.5.8] - 2026-12-12

### Security

- **server:** Creating a graph pinned to another graph's ontology now needs `read` on that graph, and the internal embedding routes check scope against the requested graph instead of `default` (#33)

### Fixes

- **cli:** `superaligned import openclaw` streams sessions from OpenClaw's SQLite store one at a time instead of holding every transcript in memory; cold archives are decompressed as a stream (#29)
- **cli:** `superaligned import` stops starting new items when the provider reports a usage or quota limit and says how many were not attempted; a re-run continues where it stopped (#32)
- **hooks:** The default hook URL uses the worker's `aclp_listen_address`, `superaligned-worker install` registers that address and stores `aclp_token` as the server credential, and `.deb` prerelease versions sort below the release (#31)
- **hooks:** `doctor` no longer reports managed marker comments as legacy hook commands (#27)
- **openclaw:** `doctor` skips the `aclp-hook` binary check when only the native OpenClaw plugin uses ACLP, and `disconnect openclaw` removes the legacy copied `aclp` extension next to the native plugin (#30)
- **hermes:** `superaligned-hermes` registers the `hermes_agent.memory_providers` entry point, so Hermes finds a pip-installed plugin (#28)

## [0.5.7] - 2026-12-12

### Security

- **cli:** `superaligned update` no longer keeps the release archive's file owner. Run as root on Linux, it used to install `superaligned` owned by uid 1001, so another local user could replace a root-run binary. Every binary is now installed as the invoking user, mode 0755 (#23)
- **hooks:** Connecting or disconnecting a harness no longer rewrites shared configs (Gemini, Qwen, Hermes, Codex, Claude Code) as 0644, which exposed the MCP bearer token to every local user. Existing modes are kept, new files are 0600, symlinked configs stay symlinks, JSONC originals are backed up to `.memory-bak`, and writes are atomic (#25)

### Fixes

- **cli:** `superaligned update` installs every binary in the release (`superaligned-worker` and `aclp-hook` too) and reinstalls the background services, so 0.3.x `bfm*` units move to the new binaries; `doctor` warns when the worker and CLI versions differ (#23)
- **cli:** `superaligned import openclaw` reads sessions from OpenClaw 2026.11+'s per-agent SQLite database, including zstd-compressed and cold-archived transcript events (#24)
- **store:** `serve` and `doctor` print the Postgres error cause (message, SQLSTATE, detail, hint) instead of a bare `db error`, and the managed Linux cluster uses `dynamic_shared_memory_type = mmap` so systemd `RemoveIPC` cannot break new connections (#21)
- **worker:** `superaligned worker retry` re-queues failed turns in the running daemon through `POST /retry` instead of appending to a spool the daemon would overwrite; provider failures keep the stderr tail and redact keys; `doctor` counts only errors since the last worker start (#22)
- **engine:** Refuse to drop an ontology graph other graphs are pinned to (409); validate `valid_at`/`invalid_at` on graph operations; MCP `update` keeps unspecified entity fields; reject NUL characters with 400 instead of 500; node GET/list `as_of` uses the same visibility rules as query and search; reject revisions beyond the current one (#26)
- **engine:** Node and edge lists are paged: without `limit` they return 100 rows with `has_more` and `next_offset` instead of the whole graph (maximum 1000) (#26)
- **openclaw:** Install from npm (`npm:@superaligned/openclaw`) and write `allowPromptModification`, the hook key OpenClaw accepts (#20)

## [0.5.6] - 2026-12-12

### Fixes

- **engine:** Bound open graphs with idle and LRU eviction, backfill only open graphs, and prune old idempotency rows (#18)

## [0.5.5] - 2026-12-12

### Features

- **server:** Turn on embeddings from `SUPERALIGNED_EMBEDDINGS_MODE`, `SUPERALIGNED_EMBEDDINGS_BASE_URL` and `SUPERALIGNED_EMBEDDINGS_MODEL`, so a hosted server can enable semantic recall without a config file. The API key stays in `SUPERALIGNED_EMBEDDINGS_API_KEY`.

### Chores

- **release:** Prepare 0.5.5

## [0.5.4] - 2026-12-12

### Features

- **cli:** Add universal importers, lossless markdown/jsonl export, and context packs

### Removals

- **inference:** Remove Sign in with ChatGPT from the CLI and worker. The `superaligned inference` command and `provider = "chatgpt"` are gone; ChatGPT subscription access now lives in Superaligned Desktop and Cloud. Use `openai`, `passthrough`, or a harness provider (`codex`, `claude-code`) instead.

### Chores

- **deps:** Drop the direct `ring` dependency from the CLI
- **docs:** Update install URLs and Windows installer notes in the quickstart
- **release:** Prepare 0.5.4

## [0.5.3] - 2026-12-11

### Fixes

- **ci:** Create docker-container buildx builder for image push-by-digest
- **embeddings:** Calibrate hybrid recall gating and raise query timeout to 20s

### Chores

- **release:** Prepare 0.5.3

## [0.5.2] - 2026-12-11

### Fixes

- **cli:** Migrate legacy 0.3.2 daemons on restart and harden openclaw connect
- **openclaw:** Enforce group isolation across search, traverse, and aclp-hooks

### Documentation

- Align readme, docs, and nanoclaw skill with writing guidelines
- **changelog:** Update for v0.5.2

### Build and CI

- Harden workflows for zizmor, upgrade node24 actions, and fix docker cache race

### Chores

- **rust:** Adopt clippy.toml, align lints and worker msrv, and bump yanked serde
- **release:** Prepare 0.5.2

## [0.5.1] - 2026-12-11

### Features

- **cli:** Add MCP support for all 26 harnesses and OSS community files
- **sdks:** Simplify SDKs to elemental verbs, fix Windows tests, and refresh README
- **release:** Build native installers for all desktop platforms

### Fixes

- Align openclaw plugin contracts and resolve engine, worker, cli, and sdk bugs
- **ci:** Align typescript live example query and windows cli test assertions
- **worker:** Percent-decode file URI paths on Windows and align doc examples
- **release:** Use macos-15 runner and handle CRLF manifests on Windows
- **release:** Assign static WiX component GUIDs and cache release builds
- **release:** Omit wixpdb files from Windows MSI output

### Documentation

- **cli:** Update MCP harness count to 26 and document cloud login
- **changelog:** Update for v0.5.1

### Tests

- **aclp-hooks:** Match windows double quotes in legacy command migration test
- **aclp-hooks:** Json-escape transcript fixture path for windows

### Build and CI

- Enable workflow\_dispatch on CI and SDK workflows
- Support npm trusted publishing oidc in release workflows and format tools docs
- **windows:** Run non-postgres workspace crates in windows test job

### Chores

- **sdks:** Update yanked serde 1.0.229 to 1.0.230 and enable PyPI trusted publish
- **release:** Prepare 0.3.0 SDKs and fix CI live tests
- **release:** Prepare 0.5.1

## [0.5.0] - 2026-12-10

### Features

- **engine:** Recalibrate importance scoring to remove critical inflation
- **engine:** Add strict scoping, relevance threshold, and lexical ranking
- **worker:** Add async context curator and mid-turn hook injection
- **cli:** Add config feature toggles and worker setup options
- **cli:** Add structured remember, memory, and entity commands
- **mcp:** Replace MCP tools with elemental CRUD verbs
- Add optional zero-pgvector embeddings and toggleable async learning
- **cloud:** Shared Postgres graph pool, CLI cloud login, and standalone cloud worker (#16)
- Add mcp 2025-11-25 instructions, session orientation, and managed harness rules
- **inference:** Add official Sign in with ChatGPT support for CLI and worker (#17)
- Add principal anchoring in recall and harden consolidation for legacy entity refs

### Fixes

- **engine:** Align starter ontologies, fallback importance, and default ontology upgrade
- **engine:** Resolve retrieval review findings across scoping, ranking, and workspace build
- **worker:** Harden async curator security, concurrency, and hook parity
- **cli:** Harden config path isolation, URL credential redaction, and curator validation
- **cli:** Address review findings on memory, entity, and flag parsing
- **engine:** Smooth OOV query term IDF for small-corpus relevance invariance
- **engine:** Prevent subcomponent archival poisoning, support worktree scoping, and calibrate relevance saturation
- **engine:** Smoothly blend coverage on small corpora where IDF is low
- **engine:** Gate short generic 1-2 term queries by matched term rarity
- **engine:** Use combined matched IDF for 1-2 term rarity gating
- **engine:** Apply rarity gating specifically to single-term queries

### Performance

- Optimize hybrid embeddings recall, i8 vector index, and consolidation

### Refactors

- Rename public bfm binaries, services, and config to superaligned

### Documentation

- Refresh CLI, worker, API, and self-hosting docs for v0.5.0
- **skills:** Remove em dash from portable SKILL.md
- **release:** Update changelog for 0.5.0

### Chores

- **integration:** Wire worker recall options, default importance constant, and parity checks
- **cleanup:** Remove dead code, obsolete shims, and vacuous tests
- **cleanup:** Prune dead code, duplicate helpers, and vacuous or racy tests
- **release:** Prepare 0.5.0

## [0.4.1] - 2026-12-09

### Fixes

- **worker:** Support OpenCode v2 code-mode tool permissions and detection
- **cli:** Map IPv6 wildcard bind host to ::1 and strengthen test assertions

### Documentation

- **release:** Restore full changelog for 0.4.0
- **release:** Update changelog and self-hosting version for 0.4.1

### Tests

- **crates:** Fix vacuous isolation, artifact, diversification, and TTY tests

### Chores

- **worker:** Prune dead code, duplicate helpers, and obsolete tests
- **crates:** Prune dead code, obsolete tests, and duplicate helpers
- **release:** Prepare 0.4.1

## [0.4.0] - 2026-12-09

### Features

- **aclp-hooks:** Ship one versioned aclp-hook binary that every installer references
- **engine:** Let a recall request choose its own abstain floor
- **engine:** Publish abstainFloor in the HTTP, MCP and SDK contracts
- **sdk-ts:** Expose abstainFloor on the recall request and ACLP options
- **openclaw:** Make recall abstention configurable in the plugin
- **openclaw:** Add an eval script for picking a recall abstain floor
- **sdks:** Expose includeContext option on recall requests

### Fixes

- **aclp-hooks:** Fail open when an ACLP request fails and log each hook run
- **openclaw:** Return a core-shaped MemoryFlushPlan from flushPlanResolver
- **worker:** Extract harness stdout errors and fail on fatal stream events
- **worker:** Redact harness error secrets and harden stream error parsing
- **engine:** Guard apply writes and repair malformed memories in graph\_gc
- **engine:** Finalize graph\_gc derivation, UUID memory targets, and namespace hygiene
- **worker:** Preserve session workspace, subagent scoping, and assistant prose
- **worker:** Harden group isolation, transcript reads, and workspace merge
- **mcp:** Use targetId in graph\_apply link input schema
- **worker:** Filter noisy hook events, redact secrets, and tighten prompt
- **worker:** Harden secret scrubbing, shell filtering, and prompt schema

### Performance

- **engine:** Optimize hub entity recall, add includeContext, and lap rank stage
- **worker:** Skip markdown context assembly on ACLP recall

### Refactors

- Remove recall abstain concept and BM25 floor

### Documentation

- **release:** Update changelog and self-hosting version for 0.4.0

### Chores

- **release:** Prepare @superaligned/openclaw 0.1.1
- **release:** @superaligned/sdk 0.2.1, @superaligned/openclaw 0.2.0
- Prune dead code, unused deps, and stale docs (#14)
- Remove unused smoke and meta-guard scripts (#15)
- **lint:** Add zero-comments linter to check-all and CI
- **lint:** Run ast-grep directly without custom comment script
- **release:** Prepare 0.4.0

## [0.3.2] - 2026-12-04

### Features

- **engine:** Normalize entity prefixes, drop co\_occurs chaining, and add graph gc
- **worker:** Filter read-only shell noise, raise chunk cap, and add bounded concurrency
- **cli:** Add graph stats --all, fix bar scaling, and speed up openclaw import

### Fixes

- **cli:** Repair antigravity aclp hook and surface empty routed graphs in doctor

### Documentation

- **release:** Update changelog and self-hosting version for 0.3.2

### Chores

- **ci:** Update deny allowlist, boot\_admin test keys, and biome formatting
- **release:** Prepare 0.3.2

## [0.3.1] - 2026-12-04

### Features

- **ontology:** Enrich default and coding profiles and add founder preset
- **cli:** Add graph stats endpoint/cli, live-loop recall framing, and concise setup prompt
- **recall:** Add ontology-aware recall, indexed lookups, cached search, and pagination
- **cli:** Add plasma-style help, paginated lists, 11 worker harnesses, and docs sync

### Fixes

- Harden cross-platform launch across windows, linux, macos and add cheatsheet tables

### Documentation

- **release:** Update changelog and self-hosting version for 0.3.1

### Chores

- **release:** Prepare 0.3.1

## [0.3.0] - 2026-12-03

### Features

- Fix mcp transport, add agent setup prompt, prune dead code
- **sdks:** Add aclp integration helpers and worker compaction flush
- **cli:** Add active graph selection and strip legacy harness flags
- **ontology:** Add ontology profiles, safe graph rebinding, and starter schemas
- **plugins:** Add openclaw plugin, hermes memory provider, and agent skills
- **aclp-hooks:** Add zero-node rust aclp hooks crate for 27 harnesses
- **cli:** Add superaligned update command and release latest.json manifest
- **cli:** Unify service, zero-node aclp hooks, 20+ mcp targets, and worker routing
- **cli:** Add superaligned connect --list --json for harness discovery
- **ontology:** Switch ontology configs to yaml and add bind\_ontology to sdks
- **harnesses:** Fix capture, cwd routing, and tests across all 27 harnesses
- **worker:** Add llm setup, worker cli, openclaw import, docker stack, and superaligned env vars

### Documentation

- **readme:** Switch to cobalt designkit banner and refresh feature overview

### Chores

- **release:** Prepare 0.3.0

## [0.2.1] - 2026-12-02

### Features

- **server:** Let a host process supply the model transport and embeddings at boot
- **reldate:** Re-export chrono so callers can name NaiveDate
- **cli:** Build and run bfm on Windows
- **api:** Add links to a stored memory with POST /v1/memories/{id}/links
- **server:** Add serve --no-worker to run without ingestion or a model
- **profile:** Load the default memory ontology from data
- **core:** Add Personalized PageRank over a graph view
- **core:** Add Leiden community detection over a weighted graph
- **store:** Add the graph catalog with one PostgreSQL schema per graph
- **server:** Record the ontology the default graph resolved at start
- **service:** Add llm\_provider and llm\_command to the config
- **worker:** Run harness CLIs as an inference transport
- **cli:** Offer harness CLIs in init and check them in doctor
- **service:** Hold projections per graph under one memory budget
- **service:** Open one service per graph over the catalog
- **server:** Take the default service from the graph registry
- **store:** Add the users and tokens tables to the catalog
- **api:** Name the caller with GET /v1/me
- **auth:** Require a bearer token with auth\_mode "tokens" and drop allow\_open\_network
- **auth:** Admit the caller of an ingest stream again for every batch
- **store:** Store memories as node versions in schema version 7
- **store:** Add typed node and edge writes that keep an edge inside its graph
- **vectors:** Per-graph vector spaces and caller-supplied embeddings (END-3482)
- **store:** Migrate v6 stores to schema v7
- **config:** Refuse auth\_mode "none" with a public\_url off loopback
- **auth:** Add graph scopes, token grants and the access a token resolves to
- **auth:** Enforce per-graph token scopes across all surfaces
- **service:** Add atomic conditional mutation batch with validation and screening (END-3486)
- **erase:** Erase primitive with content-free tombstones and audit (END-3487)
- **ontology:** Store ontology as a graph and validate mutations against it (END-3488)
- **server:** Add graph-shaped routes under /v1/graphs/{graph} (END-3489)
- **projections:** Add projection definitions per graph (END-3496)
- **graph:** Add traverse, paths, and pagerank routes (END-3492)
- **search:** Add lexical, vector, hybrid and structured query routes (END-3491)
- **server:** Add graph-scoped worker routes and BFM-On-Behalf-Of attribution (END-3493)
- **sdks:** Add graph API, as-of params, and BFM-On-Behalf-Of across SDKs
- **mcp:** Route MCP through the public API with generic graph tools
- **worker:** Standalone bfm-worker binary with own PostgreSQL schema (END-3499)
- **communities:** Add derived community runs pinned to a graph revision (END-3500)
- **worker:** Extract against destination graph ontology with pluggable connectors and harness providers (END-3501)
- **retrieval:** Add community-aware retrieval expansion, filtering, and ranking weight (END-3503)
- **mcp:** Expose community runs as MCP tools and CLI commands
- **recall:** Add graph-scoped recalls and plain-postgres acceptance suite
- **cli:** Provision local pg18, unify seven harnesses, preserve tokens, and scope worker tools
- **cli:** Rebrand public surface to superaligned with bfm compatibility alias
- **cli:** Tighten command surface and format recall output by default
- **cli:** Add interactive init wizard and move state directory to ~/.superaligned
- **cli:** Drop mcp-bridge and connect harnesses over direct http mcp

### Fixes

- **aclp:** Bound recall embedding time
- **cli:** Start embedded Postgres tools with a fixed locale
- **cli:** Start the service at boot with --boot and find it in every launchd domain
- **cli:** Own the boot service folder through the platform module
- **cli:** Redact the embedded password and tighten the platform module
- **cli:** Run PATHEXT names first, uppercase Windows env keys, narrow file mode before writing
- **profile:** Preserve legacy relation labels and validate written links
- **profile:** Preserve writes and corrections across ontology changes
- **config:** Give projection\_memory\_mb its own read-only registry slot
- **store:** Replace a stored token whose declared hash changed
- **store:** Take link and endpoint locks in an order concurrent writers share
- **audit:** Persist provenance actor, fix pre-upgrade vector backup, gate vector ops, and fix clippy
- **tests:** Borrow GraphName in vectors\_by\_driver permits
- **worker:** Screen observe turns and corrections before persistence
- **server:** Require ontology graph Read and pinned revision on export
- **ingest:** Close never-store bypasses in imports, ingest, write, and persist
- **store:** Prevent dropped graph paths from falling back to default
- **vectors:** Reject writes to configured embedding space and treat unhashed rows as unverified
- **service:** Make erase and purge scrub all versions, vectors, ledgers, logs, and ontology cache
- **service:** Validate ontology document limits in memory before mutating
- **server:** Require admin auth on non-loopback metrics and clear dropped graph series
- **server:** Filter MCP tools by graph grants, admit graph-create on POST /v1/graphs, key SNAPS by instance id
- **cli:** Tighten usage help text to single-line aligned descriptions
- **cli:** Detect service and serve instances in bfm status (END-3687)
- **recall:** Abstain when recall degrades and drop packed items under the relevance floor
- **worker:** Skip recall on low-information prompts and give it a 3s semantic budget
- **worker:** Parse the first JSON object in a model answer and park sessions that fail three times
- **worker:** Show the head of an unparsable model answer in the parse error
- **worker:** Drop unsupported workspace.changed event from aclp install

### Performance

- **engine:** Load only the nodes and edges an apply batch references
- **engine:** Deduplicate memory writes without loading the namespace

### Refactors

- **core:** Fold bfm-scrub into bfm-core as the scrub module
- **cli:** Remove the replay-transcripts command
- **recall:** Keep only the explain diagnosis and drop sweep, probe and the probe set
- **server:** Remove the overview route, its stats timer, token usage and bfm stats rebuild
- **service:** Remove per-agent settings
- **config:** Move stored-only settings into the config file and drop the settings store
- **core:** Resolve the home directory in one place
- **worker:** Move agent, LLM client, extraction, observe and imports into bfm-worker
- **service:** Narrow unreachable pub items and unused re-exports
- **service:** Split service/mod.rs into clock, deps and ids
- **service:** Group correction, embeddings, ingest log, recall and sources by use case
- **core:** Replace closed memory types with a compiled vocabulary
- **recall:** Drop the keep set and stage wrappers the removed sweep left behind
- **core:** Rank candidates in one call with request-supplied weights
- **service:** Rank in one engine call and record what a recall served
- **recall:** Move packing, sections, surfaces and recall settings into a bfm-memory crate
- **store:** Drop the namespace columns in schema version 7
- **core:** Tell an entity node by its kind instead of its id prefix
- **service:** Split batch.rs tests into batch/tests.rs under module-size ceiling
- **engine:** Remove memory-shaped HTTP routes and wire MemoryFile schemas (END-3502)
- **tests:** Split acceptance\_isolation.rs under module-size ceiling
- Retire legacy crates/bfm-worker in favor of standalone workers/bfm-worker
- **engine:** Consolidate engine crates and libs into publishable bfm-engine
- Consolidate into bfm-engine and prune dead correction, store, llm, daemon, and config code
- Make bfm core a model-free graph engine on a PostgreSQL DSN
- **sdks:** Align the SDKs with the slimmer core API
- **worker:** Make bfm-worker the standalone ACLP and extraction service
- Rename graph mutate to apply across API, MCP, CLI, SDKs and worker
- Replace the state-store emulation with an idempotency table and cut cache, data\_dir and namespace sets
- **worker:** Extract through allowlisted MCP graph tools instead of a JSON plan
- Cut community detection, named projections, pagerank and paths
- Cut embeddings and pgvector, add bm25 abstain gate and cap recall limit
- **cli:** Rename bfm-cli crate to superaligned-cli and add pty stdin fallback
- **cli:** Replace hand-rolled tui with rprompts 0.1.1

### Documentation

- **release:** Start the public changelog at 0.2.0
- **service:** Add a use-case header to every module
- **config:** List the default ontology environment variable
- **config:** Describe the harness inference providers
- Rewrite docs for graph engine, ontology, worker, and SDKs (END-3504)
- Describe the DSN-only core, the CLI tools and the separate worker
- Add the MCP tool and CLI command tables

### Tests

- **graph:** Check supersession as an engine lifecycle edge
- **bench:** Add the PostgreSQL recall latency runner and record its baseline
- **store:** Cover concurrent writers and counter bumps on one record
- **acceptance:** Add END-3497 two-graph isolation, temporal stability, erase, credential, and v6 recall suite
- Prune tests that guard no behavior
- Prune tests and test-only seams that guard no behavior

### Build and CI

- **release:** Bundle bfm-worker and add windows target

### Chores

- **license:** Name Superaligned as the copyright holder
- Format after the diagnostics cuts
- Remove dead code, stale config and redundant check lanes
- Finish dead code removal, refuse profile color and narrow unreachable pub
- **service:** Delete the cost ledger
- **lint:** Satisfy strict workspace clippy lints in tests
- **tests:** Prune 12 legacy port-golden and bench test targets
- **cli:** Prune 10 legacy/internal CLI commands, dead stubs, and 8 orphaned fixtures
- Remove dead backfill module, clean stale comments/docs, and format workspace
- Remove dead embeddings rebuild, doctor probe-hooks, and TUI init wizard
- **cli:** Unify daemon lifecycle on OS service + status, remove PID daemon/
- **mcp:** Remove legacy memory\_\* MCP shims and dead admin/changes module
- Remove 11 legacy non-graph HTTP routes, dead activity/queue code, and jargon
- Remove dead MemoryStats, ingest rollups, purge/confirm/undo, and orphan modules
- Close standalone worker parity gaps, remove dead store/memory/server code, fix stale refs
- Cut orphaned fixtures, dead CLI/worker code, and pre-rename memory migration compat
- Cut dead engine pipelines, pre-v7 migrations, and direct form\_urlencoded dep
- Cut write-only recall feedback and dead llm\_concurrency/judge\_model/model\_deep config keys
- Drop the openclaw plugin, embedded-pg CI and guards for removed code
- **repo:** Update repository and image references to superaligned-to/superaligned
- **deps:** Bump rprompts to 0.1.2
- Strip comments, slop, and dead code
- **release:** Prepare 0.2.1

## [0.2.0] - 2026-11-18

### Features

- **sdk-rust:** Read the memory graph and show linking and ingest in the README
- **api:** Accept sources and links on writes, patch attributes in place and keep replaced memories readable

### Fixes

- **guards:** Count bfm-scrub as an internal shipped crate
- **deps:** Pin the bfm-scrub path dependency version for cargo-deny
- **service:** Answer 503 unavailable when the extraction model refuses the key
- **store:** Refuse a store that holds data under an old namespace
- **server:** Accept a null namespace argument and run queued jobs in the one pool
- **server:** Time out stalled headers and long requests
- **server:** Keep panic, 500 and readiness detail out of responses
- **server:** Refuse a non-loopback listen address without allow\_open\_network
- **server:** Take ACLP and background access from the auth
- Require a dry-run count to apply a purge, check model names, keep metrics on loopback
- **config:** Renumber the read-only settings after the merges
- **server:** Write whole numbers as integers in serialised responses
- **store:** Merge every old namespace in the printed statements with one update per table
- **server:** Hide internal failure text from mcp callers and code the timeout as unavailable

### Refactors

- **scrub:** Keep bfm-scrub as an internal crate
- **sdk-ts:** Rename the npm scope to @superaligned
- Rename gate to auth, checks and locks
- Remove namespaces from the engine, server and CLI
- **sdks:** Remove namespaces and sync contracts
- Remove the dashboard and desktop app
- **settings:** Stop converting stored namespace entries
- **scripts:** Drop dashboard rules from the typescript check
- Drop the transfer service, dead namespace parameters and stale namespace texts
- **server:** Inline the edition trait into boot
- Drop the namespace arguments, log field, metric label and fake route
- Share the json helpers, drop the s3 backup value and the unused libc dependency
- **server:** Remove dashboard-only routes, browser origins and non-http model urls
- **llm:** Keep the openai-compatible provider only
- **store:** Drop the sqlite engine and the migrate-store command
- **store:** Run every test on postgres and drop the sqlite dependency
- **config:** Turn 22 tuning settings into constants
- **cli:** Reduce init to endpoint, key, models, embeddings and storage
- **store:** Drop the earlier log key names and their one-time rename
- **settings:** Stop seeding a stored settings document from the config file

### Documentation

- **libs:** Shorten the crate READMEs
- **api:** Show linking, ingest and the graph, not just one write
- **changelog:** Separate the package changelog sections
- Remove namespaces
- Drop mentions of the dashboard, editions and namespaces
- Correct install commands and remove the dashboard recording

### Tests

- **cli:** Refuse a bad embedding driver in the reconfigure test
- **store:** Log a left-behind test schema instead of printing it
- **curation:** Share the memory-ops helper from the test library without a dead-code allowance
- **sdk-ts:** Give the live server a temporary home instead of the real one
- **settings:** Expect no stored document until one is written

### Chores

- Apply biome formatting to the SDK docs and hook test
- **release:** Prepare bfm-reldate 0.1.1
- **release:** Prepare bfm-beam 0.1.1
- **release:** Prepare bfm-ctxpack 0.1.1
- **release:** Prepare bfm 0.1.1
- **deps:** Ignore the chrono unmaintained advisory until 2027-02-01
- **scripts:** Delete the custom typescript checker
- **sdks:** Refresh the recorded contract commit
- **release:** Prepare 0.2.0
- **release:** Regenerate the api contract and changelog for 0.2.0
- **release:** Let the changelog repeat section headings per release
- **release:** Regenerate the changelog for 0.2.0
- **release:** Regenerate the 0.2.0 changelog
