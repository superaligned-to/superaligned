# Memory scope model

- **Status:** accepted, 2026-12-18 (user decision).
- **Applies to:** `superaligned-worker` graph routing and hook recall, and engine workspace scoping (`strict_workspace`).

## Context

A session's memory is shaped by two things:

- **Graph routing:** which named graph the worker reads from and writes to for a session.
- **Workspace scoping:** which memories inside that graph recall admits for the session's workspace.

Routing today, in `GraphRouter::graph_for_scoped` (`workers/default/src/config.rs`):

1. An `[agent_graphs]` entry for the session's agent id (exact, then case-insensitive).
2. Otherwise the longest matching `[workspaces]` prefix, tried on the session path and then on the workspace name. A prefix matches whole path segments only (`/work` matches `/work/acme`, not `/workshop`).
3. Otherwise `default_graph`.

Recall and extraction use the same route, so a session reads and writes one graph.

Workspace scoping today, with `strict_workspace = true` (`crates/superaligned-engine/src/core/rank.rs`), has two rules: one for lexical candidates and a stricter one for vector seeds.

Lexical candidates (`workspace_admits`):

- A memory with a `workspace` tag is admitted only when the tag matches the session workspace (or is a `-`/`_` suffixed variant of it).
- A memory without a `workspace` tag but with an `entityRef` to a project is admitted only in that project's workspace.
- Any other memory is admitted everywhere, except in `openclaw:group:` workspaces.
- `openclaw:` workspaces never match by prefix. Group sessions recall only their own group scope unless `allow_dm_in_groups = true`.

Vector seeds (`workspace_admits_vector`) must pass `workspace_admits` and then, when they carry no `workspace` tag, one of:

- `scope` is `user` or `org`.
- `entityRef` is `user`, `person:…` or `workflow:…`.
- Any other `entityRef` matches the session workspace.
- With no `entityRef`, the category is `principle`, `preference` or `correction`.

So an untagged `preference`, `correction` or `principle` already reaches every non-group workspace on both paths, while an untagged memory of another kind with no `entityRef`, such as a plain fact, reaches other workspaces only lexically and is scoped out of vector seeds.

Measured on one user's setup (about 35,600 memories, Claude Code, Superaligned 0.6.13 to 0.6.16):

- The user's repos routed by path prefix to a graph of 177 nodes with no playbooks, while the knowledge and all 7 playbooks lived in `default`. Worktrees under `/private/tmp` matched no prefix and wrote to `default`. With the live routing, 2 of 46 injected items were useful.
- With `strict_workspace`, the memories a task needed were scoped out in 7 of 9 tasks, because the session that wrote them ran in another workspace. Scoped recall returned none of the needed memories for two tasks where unscoped recall found 5 and 2.

User-level rules and decisions about a project are often recorded from a different directory or worktree than the one that needs them.

## Decision

### Which graph a session writes to

The routing precedence stays `[agent_graphs]`, then the longest `[workspaces]` prefix, then `default_graph`. One step is added to the `[workspaces]` match: when the session path matches no prefix, the worker resolves the path's git repo identity and routes by that.

- **Git common dir:** a linked worktree resolves through its `.git` file to the repository's common git dir. The repo root (the parent of the common dir) is matched against `[workspaces]`, so every worktree of a routed repo, wherever it is checked out, routes to the repo's graph.
- **Remote:** when the repo root matches no prefix either, the repo's `origin` remote is compared with the remotes of the repos the `[workspaces]` prefixes point to, so a separate clone of a routed repo routes to the same graph.

An explicit prefix match still wins over repo identity, and a path that resolves to no routed repo still goes to `default_graph`. Extraction writes to the graph the session routes to.

### Which graphs a session reads

- **Routed graph:** recall reads the routed graph as today, with the session's workspace scoping. Playbooks come only from the routed graph.
- **Default graph, user-level kinds only:** when the routed graph is not `default_graph`, recall also reads `default_graph` and keeps only user-level kinds: `preference`, `correction`, `principle`, and `decision` about a project. Other kinds from `default_graph` are not injected. A session already on `default_graph` reads it once.

### Which kinds cross workspaces

Under `strict_workspace = true`:

- `preference`, `correction` and `principle` memories cross workspaces under `strict_workspace = true` only when they have no `workspace` or are explicitly tagged `scope = "user"` or `scope = "org"`, and carry no foreign `project:<name>` in `entityRef` or tags.
- Memories explicitly tagged `scope = "user"` or `scope = "org"` (such as shared org operational pointers like password-manager vault/item locations, org account plans, or personal cross-repo pointers) are also admitted across every non-group workspace unless bound to a different project via `entityRef`.
- A `decision` about a project (its `entityRef` resolves to that project) is admitted in that project's workspace, whatever workspace the writing session ran in, and stays excluded from other projects' workspaces.
- Every other memory keeps today's `strict_workspace` rules, lexical and vector, as described above. This decision does not widen the vector-seed rule for untagged memories of other kinds.

### Unchanged

- `openclaw:` group and DM isolation: group sessions recall only their group scope unless `allow_dm_in_groups = true`, and user-level kinds do not cross into `openclaw:group:` workspaces.
- `strict_workspace = false` admits every memory in the routed graph, as today.

### Configuration

No new knob. The existing ones keep their defaults:

| Key                  | Default   | Role                                                                   |
| -------------------- | --------- | ---------------------------------------------------------------------- |
| `default_graph`      | `default` | Fallback route, and the graph user-level kinds are also read from      |
| `[agent_graphs]`     | empty     | Agent id to graph; wins over every other route                         |
| `[workspaces]`       | empty     | Path or workspace prefix to graph; also matched by git repo identity   |
| `strict_workspace`   | `true`    | Workspace scoping inside a graph, with the cross-workspace kinds above |
| `allow_dm_in_groups` | `false`   | Lets group sessions recall outside their group scope                   |

See [worker.md](worker.md#configuration) for flags and environment variables.

### No data migration

Stored memories, their graphs and their `workspace` tags are not changed. The decision changes only how sessions route and what recall admits.

## Consequences

- Worktree sessions of a routed repo read and write the repo's graph instead of `default_graph`.
- A routed session sees the user's preferences, corrections, principles and decisions about its project even though they live in `default_graph`.
- Memories already written to `default_graph` by worktree sessions stay there; only user-level kinds among them reach routed sessions.
- A routed session can issue one extra recall against `default_graph`.

## Implementation

- Workspace scoping of user-level kinds and project decisions: `superaligned#1332`.
- Worktree routing by git repo identity and the default-graph read: `superaligned#1301`.
