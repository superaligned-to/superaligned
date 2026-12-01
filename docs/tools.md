# Tools and commands

Every MCP tool is also a `superaligned` command (`bfm` remains available as a compatibility alias) and an HTTP route, with the same arguments and the same JSON result. The command is the tool name with spaces for underscores; `recall` is short for `recall_run`. Arguments are the tool's own as `--kebab-case` flags, and required ones other than `graph` can be given positionally. `--graph` defaults to `default`. `superaligned <command> --help` lists every flag, and `superaligned tools` prints this list.

## MCP tools

| MCP tool                | `superaligned` command        | HTTP route                                              | Scope          | What it does                                                              |
| ----------------------- | ----------------------------- | ------------------------------------------------------- | -------------- | ------------------------------------------------------------------------- |
| `recall_run`            | `recall <prompt>`             | `POST /v1/recalls` or `POST /v1/graphs/{graph}/recalls` | read           | Packed memory context for a prompt, under a token budget                  |
| `graph_list`            | `graph list`                  | `GET /v1/graphs`                                        | admin          | List graphs and their ontology bindings                                   |
| `graph_create`          | `graph create <name>`         | `POST /v1/graphs`                                       | graph-create   | Create a graph bound to the default, none, metamodel or a pinned ontology |
| `graph_get`             | `graph get`                   | `GET /v1/graphs/{graph}`                                | read           | A graph's metadata, ontology binding and revision                         |
| `graph_delete`          | `graph delete`                | `DELETE /v1/graphs/{graph}`                             | admin          | Delete a graph and everything stored in it                                |
| `graph_ontology_get`    | `graph ontology get`          | `GET /v1/graphs/{graph}/ontology`                       | read           | The node and edge types of a graph's ontology                             |
| `graph_ontology_import` | `graph ontology import`       | `POST /v1/graphs/{graph}/ontology/import`               | ontology-admin | Import node and edge types into an ontology graph                         |
| `graph_nodes_list`      | `graph nodes list`            | `GET /v1/graphs/{graph}/nodes`                          | read           | List nodes by type, revision or validity instant                          |
| `graph_node_get`        | `graph node get <id>`         | `GET /v1/graphs/{graph}/nodes/{id}`                     | read           | One node, optionally at a revision or instant                             |
| `graph_node_erase`      | `graph node erase <id>`       | `DELETE /v1/graphs/{graph}/nodes/{id}`                  | erase          | Erase a node and its edges, for good                                      |
| `graph_edges_list`      | `graph edges list`            | `GET /v1/graphs/{graph}/edges`                          | read           | List edges by type, endpoints, revision or instant                        |
| `graph_edge_get`        | `graph edge get <id>`         | `GET /v1/graphs/{graph}/edges/{id}`                     | read           | One edge, optionally at a revision or instant                             |
| `graph_apply`           | `graph apply <operations>`    | `POST /v1/graphs/{graph}/apply`                         | write          | Apply an atomic batch of node, edge and memory operations                 |
| `graph_search_lexical`  | `graph search lexical <text>` | `POST /v1/graphs/{graph}/search/lexical`                | read           | BM25 search over nodes                                                    |
| `graph_query`           | `graph query`                 | `POST /v1/graphs/{graph}/query`                         | read           | Structured property query over nodes                                      |
| `graph_traverse`        | `graph traverse <seeds>`      | `POST /v1/graphs/{graph}/traverse`                      | read           | Bounded best-first walk from seed nodes                                   |

Every command also takes `--json <object|@file|->` for all arguments at once, `--url` and `--token`. Array and object arguments take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`.

## Built-in commands

| Command                            | What it does                                                                                                                       |
| ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `superaligned init`                | Provision local PostgreSQL 18 and write `bfm.toml`; or take `--docker` or `--database-url`                                         |
| `superaligned serve`               | Run the server in the foreground                                                                                                   |
| `superaligned service <action>`    | `install`, `uninstall`, `restart` or `status` of the per-user launchd agent or systemd user unit                                   |
| `superaligned install <harness>`   | Register the Superaligned MCP server with `claude-code`, `claude-desktop`, `openclaw`, `codex`, `cursor`, `opencode`, `gemini-cli` |
| `superaligned uninstall <harness>` | Remove the Superaligned MCP server from a harness                                                                                  |
| `superaligned doctor`              | Check config, PostgreSQL connectivity and MCP registration (`--fix` installs missing local PG18 binaries)                          |
| `superaligned mcp-bridge`          | MCP over stdio for clients that launch a command                                                                                   |
| `superaligned tools`               | List every tool command                                                                                                            |
