# Tools and commands

Superaligned exposes MCP tools and the MCP prompts (`memory-brief`, `capture-decision`, `record-correction`) at `/mcp` (negotiating MCP protocol up to `2025-11-25`, with server `instructions`, tool `title`, and `annotations`) alongside matching `superaligned` CLI commands and HTTP routes. Every graph-scoped MCP tool accepts an optional `graph` parameter (defaulting to `default`), except `graph_get` and `graph_delete` which require `graph`. CLI commands default to the active graph (`SUPERALIGNED_GRAPH`, `~/.superaligned/graph`, or `default`), overridden by `--graph <name>`. `recall` prints only the memories by default (pass `--json` for the full response, with the active schema and dates). Run `superaligned <command> --help` for any command's flags, and `superaligned graph --help` for graph subcommands.

## MCP tools

An MCP client can connect to two addresses. They differ in the tools they list:

| Address           | Lists                          | Who uses it                                                                                                       |
| ----------------- | ------------------------------ | ----------------------------------------------------------------------------------------------------------------- |
| `/mcp?tools=core` | 8 tools, about 1,800 tokens    | Agents set up by `superaligned connect`, `superaligned init` or a plugin, and the `superaligned mcp` STDIO bridge |
| `/mcp`            | All tools, about 10,700 tokens | The background worker and your own programs                                                                       |

Every tool can be called by name at both addresses. Any other value of `tools` lists all tools.

### Short list

| Tool              | Arguments                                                      | What it does                                                                   |
| ----------------- | -------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `recall`          | `query`, `project`, `limit`, `graph`                           | Look up memories that help with a question or task. Each one comes with its id |
| `search`          | `query`, `limit`, `graph`                                      | Find memories by the words in them                                             |
| `remember`        | `text`, `type`, `project`, `about`, `graph`                    | Save one memory. An exact repeat is not saved twice                            |
| `correct`         | `id`, `text`, `graph`                                          | Replace a memory. The new one keeps the type, project and topic of the old one |
| `forget`          | `id`, `graph`                                                  | Erase a memory and its history for good                                        |
| `list`            | `about`, `type`, `project`, `updated_after`, `limit`, `graph`  | List memories, newest first                                                    |
| `get`             | `id`, `graph`                                                  | Open one memory with what it is linked to                                      |
| `playbook_report` | `id`, `outcome`, `failed_step_id`, `recovery`, `note`, `graph` | Say how a playbook went                                                        |

- `query`, `text` and `project` are the same arguments as `prompt`, `content` and `workspace`. Every tool that has one of them takes both names, at both addresses. A call that gives both names with different values is refused.
- Arguments that only the full list shows also work here.
- With `project`, `recall` leaves out facts and decisions that belong to other projects. Preferences, principles and corrections of all projects, and memories without a project, still come, see [memory-scope.md](memory-scope.md).
- At this address, `list` returns only memories, newest first and 20 at a time, unless you pass `kind` or `order_by`; pass `type: "playbook"` (optionally with `project` and `limit`) to list active playbooks (`id`, `name`, `project`, `intent`, `runs`). `get` adds `linked`: up to 20 links in each direction, each with its type and the id, type and first 300 characters of the other side.

An agent that was connected before the short list existed keeps the address it has. It gets the short list when you run `superaligned connect <agent>`, `superaligned init` or `superaligned use` again. Agents that start `superaligned mcp` get it as soon as the program is updated.

### All tools

| MCP tool          | `superaligned` command                                  | HTTP route                                               | Scope        | What it does                                                                                                        |
| ----------------- | ------------------------------------------------------- | -------------------------------------------------------- | ------------ | ------------------------------------------------------------------------------------------------------------------- |
| `recall`          | `recall <question>`                                     | `POST /v1/recalls` or `POST /v1/graphs/{graph}/recalls`  | read         | Packed memory context for a prompt, under a token budget                                                            |
| `search`          | `search <words>`                                        | `POST /v1/graphs/{graph}/search/lexical`                 | read         | BM25 lexical search over nodes                                                                                      |
| `remember`        | `remember <text>`                                       | `POST /v1/graphs/{graph}/apply`                          | write        | Store a durable memory with optional tags, attributes, links, and edges                                             |
| `get`             | `show <id>` / `entity get <id>`                         | `GET /v1/graphs/{graph}/nodes/{id}` or `/edges/{id}`     | read         | Read a single node or edge by id, optionally at a revision or instant                                               |
| `list`            | `list` / `entity list` / `graph query`                  | `POST /v1/graphs/{graph}/query` or `GET .../edges`       | read         | List or filter nodes (by type, `about`, `workspace`, `where`) or edges                                              |
| `update`          | `memory update <id>`                                    | `POST /v1/graphs/{graph}/apply`                          | write        | Patch memory attributes/links/lifecycle or replace an entity node                                                   |
| `correct`         | `correct <id> <text>`                                   | `POST /v1/graphs/{graph}/apply`                          | write        | Write the new text with the type, project and topic of the old memory, add a `corrects` edge, and supersede the old |
| `retract`         | `memory retract <id>`                                   | `POST /v1/graphs/{graph}/apply`                          | lifecycle    | Soft-retract an outdated memory while preserving bitemporal history                                                 |
| `forget`          | `forget <id>`                                           | `DELETE /v1/graphs/{graph}/nodes/{id}`                   | erase        | Permanently erase a node and its edges across all revisions                                                         |
| `link`            | `memory link` / `entity link`                           | `POST /v1/graphs/{graph}/apply`                          | write        | Add a typed relationship edge between two nodes                                                                     |
| `neighbors`       | `show <id> --related`                                   | `POST /v1/graphs/{graph}/traverse`                       | read         | Bounded best-first k-hop walk from a node id or seed list                                                           |
| `entity_create`   | `entity add <type> <name>`                              | `POST /v1/graphs/{graph}/apply`                          | write        | Create a typed canonical entity node                                                                                |
| `entity_close`    | `entity close <id>`                                     | `POST /v1/graphs/{graph}/apply`                          | write        | Close an open entity node                                                                                           |
| `batch`           | `graph apply <operations>` / `graph batch <operations>` | `POST /v1/graphs/{graph}/apply`                          | write        | Apply an atomic multi-operation batch with `$ref_id` cross-references                                               |
| `playbook_report` | none                                                    | `POST /v1/internal/graphs/{graph}/playbooks/{id}/report` | write        | Record how a playbook went, with the step that failed and what fixed it                                             |
| `emit_event`      | `events emit`                                           | `POST /v1/graphs/{graph}/events`                         | write        | Append an event that the schema of the graph declares                                                               |
| `graph_list`      | `graph list`                                            | `GET /v1/graphs`                                         | admin        | List graphs and their schema bindings                                                                               |
| `graph_create`    | `graph create <name> [--use]`                           | `POST /v1/graphs`                                        | graph-create | Create a graph bound to the default, none, metamodel or a pinned schema                                             |
| `graph_get`       | `graph show [graph]`                                    | `GET /v1/graphs/{graph}`                                 | read         | A graph's metadata, schema binding and revision                                                                     |
| `graph_rename`    | `graph rename <graph> <name>`                           | `PATCH /v1/graphs/{graph}`                               | admin        | Rename a graph, and make it the default one with `is_default`                                                       |
| `graph_delete`    | `graph delete [graph]`                                  | `DELETE /v1/graphs/{graph}`                              | admin        | Delete a graph and everything stored in it                                                                          |
| `graph_stats`     | `graph show [graph]`                                    | `GET /v1/graphs/{graph}/stats`                           | read         | Exact live node and edge counts grouped by type                                                                     |
| `graph_gc`        | `tidy [--dry-run]`                                      | `POST /v1/graphs/{graph}/gc`                             | erase        | Prune orphan turns, drop `co_occurs` edges, and merge duplicate nodes                                               |
| `schema_get`      | `graph schema show`                                     | `GET /v1/graphs/{graph}/schema`                          | read         | The node and edge types of a graph's schema                                                                         |
| `schema_bind`     | `graph schema use [graph] <schema>`                     | `PUT /v1/graphs/{graph}/schema`                          | schema-admin | Bind a graph to a schema profile or schemaless mode                                                                 |
| `schema_import`   | `graph schema import`                                   | `POST /v1/graphs/{graph}/schema/import`                  | schema-admin | Import node and edge types into a schema graph                                                                      |

`update` with `properties`, like `set_node` in a batch, replaces all properties of an entity node, but a playbook keeps its `success_count`, `failure_count`, `last_verified_at` and `last_agent` when they are left out.

The older `ontology` names (tools, commands, flags, routes, fields and the `ontology-admin` scope) still work.

Every tool command also takes `--input <object|@file|->` for all arguments at once, `--url <base>`, and global `--config <path>`. For self-hosted authenticated servers, set `SUPERALIGNED_TOKEN` in the environment; Personal Cloud uses the `superaligned login` session. `recall` also takes `--json` to print the full JSON payload instead of formatted memories. Array and object arguments take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`.

Over MCP, `recall` defaults `taskContext` to `"use"` (pass `"off"` to disable or `"record"` with `sessionKey` to note the prompt): it also looks for the in-memory task prompt of the same session or, without a session key, of the only recent session in the same workspace. `search` does that only with `task_context: true` and a `session_key` or `workspace`. A prompt from another session or workspace is never used, and a call with neither argument uses the query alone. The query is ranked on its own first: in `recall` the task prompt only adds memories after the ones the query finds, and takes at most one place in five when `limit` is reached; in `search` it fills every fifth hit.

Every MCP tool that writes removes the passwords, keys, and card numbers that Superaligned recognizes from its arguments before anything is saved, and puts a placeholder such as `[REDACTED_API_KEY]` in their place. The result then has a second text that says so. The HTTP `apply` route saves text as it was sent.

## Commands

The commands a person needs. [cheatsheet.md](cheatsheet.md#cli-commands) lists every option, and the old names with their new ones.

### Memory

| Command                                          | What it does                                                                       |
| ------------------------------------------------ | ---------------------------------------------------------------------------------- |
| `superaligned recall <question>`                 | Ask your memory a question                                                         |
| `superaligned search <words>`                    | Find memories with these exact words                                               |
| `superaligned remember <text\|@file\|->`         | Store a memory                                                                     |
| `superaligned correct <id> <new text\|@file\|->` | Replace a memory that is wrong; the old one stays in the history                   |
| `superaligned memory replaced`                   | Show the memories that a newer one replaced: old text, new text, when, who and why |
| `superaligned memory restore <old_id>`           | Bring a replaced memory back                                                       |
| `superaligned forget <id>`                       | Erase a memory for good; asks once in a terminal                                   |
| `superaligned list`                              | List memories, newest first                                                        |
| `superaligned show <id>`                         | Print a memory, or what is linked to it                                            |

When an agent or the background worker replaces a memory that was stated and not inferred, the next prompt shows it to you once, with the old text, the new text and the command that undoes it:

```text
Memory changed: "Invoices go out on Monday" is now "Invoices go out on Friday". Undo: superaligned memory restore mem-123
```

Claude Code, Codex, Droid and Qwen Code show this notice, and the model does not get it. In other agents, use `superaligned memory replaced`. There is no notice for a memory that you correct or restore yourself in a terminal, for repeats that were joined, in group chats, or for a memory that belongs to another project, space or agent role. A notice waits up to 7 days for a session that may see it.

### Set up

| Command                                       | What it does                                                                                                                                                                       |
| --------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `superaligned init`                           | Set up memory on this computer or in the cloud                                                                                                                                     |
| `superaligned login`                          | Sign in to Superaligned Cloud                                                                                                                                                      |
| `superaligned logout`                         | Sign out and disconnect the agents that used the cloud                                                                                                                             |
| `superaligned use [local\|cloud]`             | Show or choose where memories are kept                                                                                                                                             |
| `superaligned connect <agent\|--all\|--list>` | Give an agent access to your memory                                                                                                                                                |
| `superaligned disconnect <agent\|--all>`      | Take that access away                                                                                                                                                              |
| `superaligned import <source> [path...]`      | Bring in memories from `openclaw`, `claude-memory`, `chatgpt`, `claude`, `obsidian`, `claude-md`, `agents-md`, `cursor-rules`, `skill-md`, markdown and text files, or a pack file |
| `superaligned export`                         | Write your memories to a file; `--pack` keeps everything, with a checksum                                                                                                          |

### Look after

| Command               | What it does                                                                                                                                                                    |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `superaligned status` | Show where memories are kept and what is running; `--logs` prints the worker log                                                                                                |
| `superaligned doctor` | Check the database, the server, the background service, the learning model and the connected agents                                                                             |
| `superaligned update` | Install the newest version                                                                                                                                                      |
| `superaligned start`  | Run Superaligned in the background                                                                                                                                              |
| `superaligned stop`   | Stop it                                                                                                                                                                         |
| `superaligned tidy`   | Confirm what was learned more than once, join repeats and playbooks that are the same, pause what is out of date; erase leftovers and join playbooks that are alike after a yes |
| `superaligned config` | Show and change settings, choose the learning model (`config learning`), set up search by meaning (`config embeddings`)                                                         |

### More

| Command                                                                       | What it does                                                            |
| ----------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| `superaligned graph <list\|create\|show\|use\|rename\|delete\|schema>`        | Keep separate memories, for example one graph for work and one for home |
| `superaligned playbook <list\|show\|worked\|outdated\|delete\|stats\|export>` | See and manage saved steps that worked                                  |

The active graph is the one in `SUPERALIGNED_GRAPH`, else the one saved by `superaligned graph use <name>` in `~/.superaligned/graph`, else `default`.
