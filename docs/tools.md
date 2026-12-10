# Tools and commands

Every MCP tool is also a `superaligned` command (`bfm` remains available as a compatibility alias) and an HTTP route, with the same arguments. The command is the tool name with spaces for underscores; `recall` is short for `recall_run` and prints formatted memories by default (pass `--json` for the raw JSON response). Arguments are the tool's own as `--kebab-case` flags, and required ones other than `graph` can be given positionally. Graph commands and `recall` default to the active graph (`SUPERALIGNED_GRAPH`, `~/.superaligned/graph`, or `default`), overridden by `--graph <name>`. `superaligned <command> --help` lists every flag, and `superaligned graph --help` lists every graph command.

## MCP tools

| MCP tool                | `superaligned` command                   | HTTP route                                              | Scope          | What it does                                                              |
| ----------------------- | ---------------------------------------- | ------------------------------------------------------- | -------------- | ------------------------------------------------------------------------- |
| `recall_run`            | `recall <prompt>`                        | `POST /v1/recalls` or `POST /v1/graphs/{graph}/recalls` | read           | Packed memory context for a prompt, under a token budget                  |
| `graph_list`            | `graph list`                             | `GET /v1/graphs`                                        | admin          | List graphs and their ontology bindings                                   |
| `graph_create`          | `graph create <name> [--use]`            | `POST /v1/graphs`                                       | graph-create   | Create a graph bound to the default, none, metamodel or a pinned ontology |
| `graph_get`             | `graph get [graph]`                      | `GET /v1/graphs/{graph}`                                | read           | A graph's metadata, ontology binding and revision                         |
| `graph_delete`          | `graph delete [graph]`                   | `DELETE /v1/graphs/{graph}`                             | admin          | Delete a graph and everything stored in it                                |
| `graph_stats`           | `graph stats [graph]`                    | `GET /v1/graphs/{graph}/stats`                          | read           | Exact live node and edge counts grouped by type                           |
| `graph_gc`              | `graph gc [graph] [--dry-run]`           | `POST /v1/graphs/{graph}/gc`                            | erase          | Prune orphan turns, drop `co_occurs` edges, and merge duplicate nodes     |
| `graph_ontology_get`    | `graph ontology get`                     | `GET /v1/graphs/{graph}/ontology`                       | read           | The node and edge types of a graph's ontology                             |
| `graph_ontology_bind`   | `graph ontology bind [graph] <ontology>` | `PUT /v1/graphs/{graph}/ontology`                       | ontology-admin | Bind a graph to an ontology profile or schemaless mode                    |
| `graph_ontology_import` | `graph ontology import`                  | `POST /v1/graphs/{graph}/ontology/import`               | ontology-admin | Import node and edge types into an ontology graph                         |
| `graph_nodes_list`      | `graph nodes list`                       | `GET /v1/graphs/{graph}/nodes`                          | read           | List nodes by type, revision or validity instant                          |
| `graph_node_get`        | `graph node get <id>`                    | `GET /v1/graphs/{graph}/nodes/{id}`                     | read           | One node, optionally at a revision or instant                             |
| `graph_node_erase`      | `graph node erase <id>`                  | `DELETE /v1/graphs/{graph}/nodes/{id}`                  | erase          | Erase a node and its edges, for good                                      |
| `graph_edges_list`      | `graph edges list`                       | `GET /v1/graphs/{graph}/edges`                          | read           | List edges by type, endpoints, revision or instant                        |
| `graph_edge_get`        | `graph edge get <id>`                    | `GET /v1/graphs/{graph}/edges/{id}`                     | read           | One edge, optionally at a revision or instant                             |
| `graph_apply`           | `graph apply <operations>`               | `POST /v1/graphs/{graph}/apply`                         | write          | Apply an atomic batch of node, edge and memory operations                 |
| `graph_search_lexical`  | `graph search lexical <text>`            | `POST /v1/graphs/{graph}/search/lexical`                | read           | BM25 search over nodes                                                    |
| `graph_query`           | `graph query`                            | `POST /v1/graphs/{graph}/query`                         | read           | Structured property query over nodes                                      |
| `graph_traverse`        | `graph traverse <seeds>`                 | `POST /v1/graphs/{graph}/traverse`                      | read           | Bounded best-first walk from seed nodes                                   |

Every tool command also takes `--input <object|@file|->` for all arguments at once, `--url <base>`, and global `--config <path>`. For authenticated servers, set `SUPERALIGNED_TOKEN` (fallback `BFM_TOKEN`) in the environment. `recall` also takes `--json` to print the full JSON payload instead of formatted memories. Array and object arguments take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`.

## Active graph commands

| Command                      | What it does                                                                                                     |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `superaligned graph use`     | Print the active graph name, or pass `<name>` to verify it exists on the server and save `~/.superaligned/graph` |
| `superaligned graph current` | Print the resolved active graph name (`SUPERALIGNED_GRAPH`, `~/.superaligned/graph`, or `default`)               |

## Built-in commands

| Command                                         | What it does                                                                                                                                                                                                             |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `superaligned init`                             | Set up local storage, config, and worker defaults (`--yes`, `--force`, `--docker`, `--database-url <url>`, `--provider <name>`, `--llm-base-url <url>`, `--llm-model <model>`, `--llm-api-key <key>`, `--config <path>`) |
| `superaligned config [action]`                  | Inspect, toggle, and tune worker retrieval, injection, and async curator settings in `~/.superaligned/worker.toml` (`show`, `enable`, `disable`, `set`, `reset`; `--restart`)                                            |
| `superaligned serve`                            | Run the local server in the foreground                                                                                                                                                                                   |
| `superaligned service <action>`                 | Manage the background server and worker services (`install`, `uninstall`, `restart`, or `status`)                                                                                                                        |
| `superaligned worker <action>`                  | Configure and inspect the memory worker (`status`, `setup`, `check`, `logs`, or `retry`)                                                                                                                                 |
| `superaligned import <openclaw\|file...>`       | Backfill OpenClaw workspace memories and sessions (`openclaw`) or import local documents into a graph (`--concurrency <n>`)                                                                                              |
| `superaligned remember <content\|@file\|->`     | Store a structured memory without hand-crafting raw JSON (`--type`, `--about`, `--workspace`, `--tag`, `--attr`, `--link`, `--rel`, `--supersede-by-key`, `--if-absent`)                                                 |
| `superaligned memory <action>`                  | Manage memories without raw JSON (`add`, `get`, `list`, `search`, `update`, `correct`, `retract`, `forget`, `link`, `neighbors`)                                                                                         |
| `superaligned entity <action>`                  | Manage graph entity nodes without raw JSON (`add`, `get`, `list`, `link`, `close`)                                                                                                                                       |
| `superaligned connect <harness\|--all\|--list>` | Connect any of the 31 supported agent harnesses (20 Streamable HTTP MCP + 27 zero-Node ACLP hooks); pass `--list` to inspect all 31                                                                                      |
| `superaligned disconnect <harness\|--all>`      | Disconnect agent harnesses                                                                                                                                                                                               |
| `superaligned hook <harness> <event>`           | Run an ACLP lifecycle hook for an agent harness, reading the event payload as JSON from stdin                                                                                                                            |
| `superaligned doctor`                           | Check harness registrations, ACLP hooks, storage, background service, and worker health (`--fix` installs missing local PostgreSQL binaries)                                                                             |
| `superaligned update`                           | Update `superaligned` and `bfm-worker` to the latest release (`--check`, `--version <tag>`, `--force`, `--no-restart`, `--json`)                                                                                         |
| `superaligned mcp [harness]`                    | STDIO JSON-RPC 2.0 MCP bridge forwarding to `/mcp` (`[harness]` is an optional compatibility label for desktop/editor hosts)                                                                                             |
