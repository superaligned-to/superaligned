# Tools and commands

Every MCP tool is also a `bfm` command and an HTTP route, with the same arguments and the same JSON result. The command is the tool name with spaces for underscores; `recall` is short for `recall_run`. Arguments are the tool's own as `--kebab-case` flags, and required ones other than `graph` can be given positionally. `--graph` defaults to `default`. `bfm <command> --help` lists every flag, and `bfm tools` prints this list.

## MCP tools

| MCP tool                      | `bfm` command                                 | HTTP route                                             | Scope          | What it does                                                              |
| ----------------------------- | --------------------------------------------- | ------------------------------------------------------ | -------------- | ------------------------------------------------------------------------- |
| `recall_run`                  | `recall <prompt>`                             | `POST /v1/recalls`                                     | read           | Packed memory context for a prompt, under a token budget                  |
| `graph_list`                  | `graph list`                                  | `GET /v1/graphs`                                       | admin          | List graphs and their ontology bindings                                   |
| `graph_create`                | `graph create <name>`                         | `POST /v1/graphs`                                      | graph-create   | Create a graph bound to the default, none, metamodel or a pinned ontology |
| `graph_get`                   | `graph get`                                   | `GET /v1/graphs/{graph}`                               | read           | A graph's metadata, ontology binding and revision                         |
| `graph_delete`                | `graph delete`                                | `DELETE /v1/graphs/{graph}`                            | admin          | Delete a graph and everything stored in it                                |
| `graph_ontology_get`          | `graph ontology get`                          | `GET /v1/graphs/{graph}/ontology`                      | read           | The node and edge types of a graph's ontology                             |
| `graph_ontology_import`       | `graph ontology import`                       | `POST /v1/graphs/{graph}/ontology/import`              | ontology-admin | Import node and edge types into an ontology graph                         |
| `graph_nodes_list`            | `graph nodes list`                            | `GET /v1/graphs/{graph}/nodes`                         | read           | List nodes by type, revision or validity instant                          |
| `graph_node_get`              | `graph node get <id>`                         | `GET /v1/graphs/{graph}/nodes/{id}`                    | read           | One node, optionally at a revision or instant                             |
| `graph_node_erase`            | `graph node erase <id>`                       | `DELETE /v1/graphs/{graph}/nodes/{id}`                 | erase          | Erase a node with its edges and vectors, for good                         |
| `graph_edges_list`            | `graph edges list`                            | `GET /v1/graphs/{graph}/edges`                         | read           | List edges by type, endpoints, revision or instant                        |
| `graph_edge_get`              | `graph edge get <id>`                         | `GET /v1/graphs/{graph}/edges/{id}`                    | read           | One edge, optionally at a revision or instant                             |
| `graph_apply`                 | `graph apply <operations>`                    | `POST /v1/graphs/{graph}/apply`                        | write          | Apply an atomic batch of node, edge and memory operations                 |
| `graph_node_vector_put`       | `graph node vector put <id> <space> <vector>` | `PUT /v1/graphs/{graph}/nodes/{id}/vectors`            | write          | Store a vector for a node in a named space                                |
| `graph_vectors_search`        | `graph vectors search`                        | `POST /v1/graphs/{graph}/vectors/search`               | read           | Vector search by query text or a supplied vector                          |
| `graph_search_lexical`        | `graph search lexical <text>`                 | `POST /v1/graphs/{graph}/search/lexical`               | read           | BM25 search over nodes                                                    |
| `graph_search_hybrid`         | `graph search hybrid <text>`                  | `POST /v1/graphs/{graph}/search/hybrid`                | read           | Lexical and vector search combined                                        |
| `graph_query`                 | `graph query`                                 | `POST /v1/graphs/{graph}/query`                        | read           | Structured property query over nodes                                      |
| `graph_traverse`              | `graph traverse <seeds>`                      | `POST /v1/graphs/{graph}/traverse`                     | read           | Bounded best-first walk from seed nodes                                   |
| `graph_paths`                 | `graph paths <from> <to>`                     | `POST /v1/graphs/{graph}/paths`                        | read           | Shortest path between two nodes                                           |
| `graph_pagerank`              | `graph pagerank <seeds>`                      | `POST /v1/graphs/{graph}/pagerank`                     | read           | Personalized PageRank from seed nodes                                     |
| `graph_projections_list`      | `graph projections list`                      | `GET /v1/graphs/{graph}/projections`                   | read           | List projection definitions                                               |
| `graph_projection_get`        | `graph projection get <id>`                   | `GET /v1/graphs/{graph}/projections/{id}`              | read           | One projection definition, optionally at a version                        |
| `graph_projection_put`        | `graph projection put <id> <definition>`      | `PUT /v1/graphs/{graph}/projections/{id}`              | ontology-admin | Create or update a projection definition                                  |
| `graph_projection_delete`     | `graph projection delete <id>`                | `DELETE /v1/graphs/{graph}/projections/{id}`           | ontology-admin | Delete a projection definition                                            |
| `graph_projection_versions`   | `graph projection versions <id>`              | `GET /v1/graphs/{graph}/projections/{id}/versions`     | read           | Every stored version of a projection                                      |
| `graph_projection_resolve`    | `graph projection resolve <id>`               | `GET /v1/graphs/{graph}/projections/{id}/resolve`      | read           | Materialize a projection into its subgraph and digest                     |
| `graph_community_runs_list`   | `graph community runs list`                   | `GET /v1/graphs/{graph}/communities/runs`              | read           | List stored community runs                                                |
| `graph_community_run_create`  | `graph community run create`                  | `POST /v1/graphs/{graph}/communities/runs`             | read           | Run Leiden community detection, pinned to a revision                      |
| `graph_community_run_get`     | `graph community run get <id>`                | `GET /v1/graphs/{graph}/communities/runs/{id}`         | read           | One run and its level summaries                                           |
| `graph_community_run_delete`  | `graph community run delete <id>`             | `DELETE /v1/graphs/{graph}/communities/runs/{id}`      | write          | Delete a run with its levels and memberships                              |
| `graph_community_run_cancel`  | `graph community run cancel <id>`             | `POST /v1/graphs/{graph}/communities/runs/{id}/cancel` | read           | Ask an in-flight run to stop                                              |
| `graph_community_run_levels`  | `graph community run levels <id>`             | `GET /v1/graphs/{graph}/communities/runs/{id}/levels`  | read           | A run's hierarchy levels and community parents                            |
| `graph_community_run_members` | `graph community run members <id>`            | `GET /v1/graphs/{graph}/communities/runs/{id}/members` | read           | Node memberships, by level, community or node                             |
| `graph_communities_evolution` | `graph communities evolution <from> <to>`     | `GET /v1/graphs/{graph}/communities/evolution`         | read           | Compare two runs: overlaps, splits, merges, births, dissolutions          |

Every command also takes `--json <object|@file|->` for all arguments at once, `--url` and `--token`. Array and object arguments take JSON, `@file`, or `-` for stdin; an array also takes `a,b,c`.

## Built-in commands

| Command                 | What it does                                                                                              |
| ----------------------- | --------------------------------------------------------------------------------------------------------- |
| `bfm init`              | Write `bfm.toml`; start the local `bfm-postgres` Docker container, or take `--database-url`               |
| `bfm serve`             | Run the server in the foreground                                                                          |
| `bfm service <action>`  | `install`, `uninstall`, `restart` or `status` of the per-user launchd agent or systemd user unit          |
| `bfm install <harness>` | Register the bfm MCP server with `claude-code`, `cursor`, `gemini-cli`, `codex` or `opencode`             |
| `bfm doctor [--verify]` | Check config, PostgreSQL with pgvector, embeddings and MCP registration; `--verify` calls embeddings once |
| `bfm mcp-bridge`        | MCP over stdio for clients that launch a command                                                          |
| `bfm tools`             | List every tool command                                                                                   |
