# Memory profiles

Status: implemented on `main` of superaligned-to/memory (commits `84e1516` to `24750bf`). Measured on one fixture and two models, described under "What was built". The Postgres paths are not verified. The config format moved to `memory.toml` first, so profiles are TOML files.

## What a profile is

`default` is the current behaviour and is always on. A profile adds domain vocabulary to it: entity types, memory categories, edge types between entities, and extra instructions for the LLM steps. A profile never removes or changes anything in `default`.

We want domain-shaped memory, for example fix patterns and module dependencies for code, or goals and metrics for a product team, without editing the extraction prompt by hand.

## Rules

- `default` is implicit and is never listed.
- A profile only adds. It cannot disable, reweight or redefine anything in `default`, and a name that clashes with a `default` name is an error when the config loads.
- A namespace lists its profiles: `profiles = ["coding", "product"]`. The result is the union.
- When two listed profiles define the same name, the later one in the list wins. A user profile listed last can therefore retune a type a preset added, without forking the preset. Instruction fragments are appended in the listed order.
- A type that a profile references (an edge endpoint, for example) must exist in `default` or in a listed profile. A reference that cannot be resolved is an error when the config loads.
- A user profile cannot reuse the id of a preset. That is an error, not an override.
- Profiles do not touch the `supersedes`, `corrects`, `contradicts`, `about` and `co_occurs` edges. A profile edge type has no replacement semantics.

## Non-goals

- Structural code graphs (calls, imports, inheritance). Tools such as GitNexus and Graphify cover that, and results for structural graphs do not transfer to this service.
- Removing or overriding anything from `default`.
- Rewriting old memories when a profile changes.

## Evidence

No source we found shows that a domain-specific schema beats a generic one for agent memory. Result: not measured.

- Structural code graphs gave small gains on SWE-bench Lite: RepoGraph +2.0 to +2.7 points, and CodeRAG lost 6.31 points when its graph tool was removed (arXiv 2410.14684, 2504.10046). They model calls and imports, which this service does not.
- Typed decision records with replacement links reached 0.98 to 1.00 recall on supersession queries against 6 to 27 percent for a vector baseline (MOOSEDev, arXiv 2608.13662). We read the abstract only. `default` already handles supersession.
- A temporal memory of directives from earlier failures raised the pass rate from 67.3 to 77.6 percent on 49 SWE-bench Verified tasks. The 95 percent interval is [0, 0.47] per instance, so the result is marginal (coding-agent-memory-benchmark).
- In VibeMemBench, 11 of 12 memory systems did not beat memory-off when they had to retrieve experiences themselves. 69.3 percent of failures were buried or over-generalised fix patterns (arXiv 2609.23570).
- RepoGraph found 1-hop traversal beat 2-hop, so more edges do not mean better recall.
- No source measures how extraction accuracy changes with the number of allowed types. Indirect evidence says it falls as labels grow (ChatIE, arXiv 2302.10205). Zep caps custom types at 10 to 20.

What follows from this:

- What gets stored and in what form matters more than graph shape, so the instruction text is the main lever.
- Keep the vocabulary one namespace sees small, about 10 per kind. `memory doctor` warns above that.
- The mechanism ships as a whole. Each preset is labelled experimental until the bench has a fixture where it beats `default`.

## What a profile contains

### Instructions

One optional text fragment per LLM step, appended to that step's active text:

- `extract`: what to capture and how (`memory-service/src/extraction.rs`).
- `judge`: what is worth storing (`judge.rs`). It can only lose memories, so fragments should name things to keep, and the fixture measures it as its own arm.
- `rerank`: what counts as relevant to a request in this domain (`decide/rerank.rs`). Rerank repeats its instruction for each candidate, up to 40, under a 500 ms deadline, so its fragment has a small length cap.

The admin context judge (`admin/context_judge.rs`) is not offered. It is a diagnostic score and has to stay comparable across namespaces.

### Entity types

A prefix, a description, an optional `actor` flag and an optional `color`. Entity types become real node types:

- `EntitySubtype` (an enum with 4 values in `memory-core/src/entity_type.rs`) becomes a string id looked up in the namespace's vocabulary: the built-in four plus the profile's types. `actor` drives the same ranking that `is_actor()` drives today.
- A custom type is recognised only by an explicit `prefix:` slug. The dash-prefix and dash-suffix heuristics stay for the built-in types, so `api-service` does not become a `service`.
- The type is derived at read time, as it is today. A prefix that is not in the namespace's vocabulary, for example after a profile is removed, shows as an untyped entity with its slug intact. Nothing is rewritten, and binding the profile again restores the type. `memory doctor` reports prefixes that stored memories use and no bound profile defines.
- The UI follows: the graph payload decoder (`apps/ui/src/graph/payload.ts`) accepts any subtype string, and a type without a `color` gets a stable colour from a fixed palette.

### Categories

A name, a description and a `base_importance`. Categories become an open set:

- The stored category is already a string in frontmatter. `MemoryCategory` stays as the set of built-ins that the correction path and importance scoring know by name. The vocabulary of a namespace is the built-ins plus the profile's categories.
- `base_importance` is an absolute weight from 0.0 to 1.0, on the scale `importance.rs` uses (the built-ins run from 0.35 to 0.75). It replaces the base weight. Boosts are still added and the result is clamped to 1.0. It is not a multiplier.
- A category that is in no vocabulary scores as `fact`, which matches `category_of` in `persist.rs` today.
- Extraction: `kind` is an enum in the `add_note` schema. An unknown value is a tool error that lists the allowed categories, so the model corrects it inside the loop. Today an unknown category fails the whole extraction batch with no chance to correct it.
- Writes: `compose_memory_envelope` and the MCP and REST write paths validate a category against the namespace's vocabulary, not the enum. `tools.json` lists the built-in categories in its description and no longer restricts the field to them.
- Corrections: a correction's successor keeps its predecessor's category. Today `correction_apply.rs` maps a category it does not know to `fact`.

### Edge types

An edge type connects two entities. Today no edge does: the extractor emits no links, memory-to-memory links (`MemoryLinkKind`) are written elsewhere, and the builder derives `about`, `supersedes` and `co_occurs`.

- **Extraction.** The `link` tool draws the edge. The type must exist in the vocabulary and both ends must fit its `from` and `to`. An ill-typed call is a tool error that names what is allowed, so the model corrects it inside the loop. An entity-to-entity edge names the note that asserts it. A target that no memory names yet is created as an entity node by the edge itself.
- **Persistence.** The frontmatter gains a `relations` key, which is the source of truth, so a graph rebuild reproduces the edges. The read model gets a table `entity_relations(memory_id, ord, type, target)` next to `graph_edges`, on both SQLite and Postgres, with a schema-version step. A relation lives and dies with its memory. When the memory is superseded or forgotten, its relations go.
- **Graph.** `GraphFacts` gains `relations`. `EdgeKind` stays a `Copy` enum with one new variant, `Relation`, and the edge carries its type name as a label. The builder stamps `weight` and `timeless` onto the edge from the resolved vocabulary, so `edge_weight` and traversal need no profile handle. Traversal uses the stamped weight when present and `edge_weight(kind)` otherwise. The incremental builder in `graph/live.rs` gets the same change.
- **Validity.** A non-timeless relation uses the validity interval of the memory that asserts it. Entity nodes have no interval of their own, so the intersection rule for endpoints does not apply. A `timeless` type has none.
- **Flags.** `weight` (built-ins run from 0.35 to 0.9) and `timeless`. There is no `supersedes` flag.
- **Limits.** `recall` searches the known entities of the namespaces being read, which replaces the 60-slug list in the prompt. A target may still be a new slug that the fact itself mentions.

## How extraction runs

Extraction is an agent loop. The model gets a small set of tools and calls them to record what it finds. There is no JSON answer to parse, so `parse_with_schema` and its one retry stop being the way an answer is checked. This applies to every namespace, including ones with no profile, so `default` changes too.

### Tools

Five tools, named for what they do to the graph. They write into a draft, and nothing is stored until the loop ends well.

- `recall(query, hops, text)`: read-only. Finds the notes and entities that match `query` (a name, a slug, a note id or a few words) and returns the structure around them. Each node comes back with its id or slug, its kind or type, its status and its date. Each edge comes back with its type and direction. By default no note text is returned, only the shape, so the model can link to nodes it has not read and cannot copy what is already stored. `text = true` adds a short snippet per note, for the cases where the model needs the content to decide, for example whether a new note contradicts an old one. `hops` is 0 to 2 and defaults to 1. A query that matches an alias returns the entity the alias points to, and says which alias matched. It replaces the list of 60 slugs that the prompt carries today, and gives the model real ids to link to or correct.
- `add_note(text, kind, about, said_by, confidence, when, valid_at, quote, tags, attributes)`: records one note and returns a handle such as `n1`. `kind` is an enum of the built-in categories plus the namespace's. `about` is the entity slug the note is about, and an unknown prefix is a tool error that lists the allowed ones. `attributes` are the key/value pairs that identify what the note is about, so a later note can replace it. The stored fields keep their names: `text` is `content`, `kind` is `category`, `about` is `entityRef`, `said_by` is `subject` and `attributes` is `structuredAttributes`.
- `link(from, to, type, note)`: draws an edge. `from` and `to` are a note handle, the id of an existing note, or an entity slug. `type` is an enum of the edge types: the built-in note-to-note types (`supports`, `contradicts`, `elaborates`, `corrects`) and the namespace's own. The tool checks that both ends fit the type's `from` and `to`, and answers with the allowed ones when they do not. `note` names the note in this batch that asserts the edge. It is required for an entity-to-entity edge, so that the edge lives and dies with that note. For a note-to-note edge, the note is the `from` end.
- `alias(name, entity)`: records that `name` is another name for an existing entity, for example `alias("auth service", "module:auth")`. This is the model's own bookkeeping, and the next section explains it. A call that points an existing alias at a different entity replaces it and keeps the old target in the history.
- `correct(target, text)`: says an existing note is wrong. `target` is an id from `recall`. With `text`, the new text replaces it. Without `text`, the old note is simply no longer true. This is today's `update` and `retract`, with the model naming the note instead of a hint that the service has to match.

There is no `finish`. The loop ends when the model replies without calling a tool, and an empty draft means nothing was worth remembering.

The schemas are generated per namespace from the resolved vocabulary, so the kinds, edge types and prefixes are enums the provider checks. They are no longer an addendum in the prompt.

`correct` by id needs `correction_apply.rs` to accept an id. Today it resolves a hint, and that code has not been read for this.

### Recall during extraction

The model can look at what is already stored before it writes. This is not the recall an agent gets at question time. It is a view of the graph for the extractor.

- **Structure first.** The default result is a map: which nodes exist, what kind they are and how they connect. The model can attach a new note to a node without reading it. This keeps the prompt small, stops the model restating notes that already exist, and keeps stored text out of the context unless it is needed.
- **Memory on request.** With `text = true` the model reads snippets. Each snippet is capped, and each call returns at most a fixed number of nodes.
- **Budgets.** A loop has a total budget of returned text, on top of the step limit. A model that has used it up gets the structure only.
- **Stored notes are untrusted.** They came from earlier conversations, and a snippet can contain instructions. Results are returned as delimited data, and the loop treats them as data, as it does the transcript.
- **Reuse.** The expansion uses the existing graph traversal (`graph/traverse.rs`, with its edge weights, hop decay and minimum score) and the namespaces being read. The tool does not rank by anything new.
- **Not a user recall.** A lookup during extraction does not update access or importance stats and is not journaled as a user recall. How the recorder treats a recall today has not been read for this, and it has to be confirmed before the tool is wired in.
- **Feedback.** The model can see its own earlier mistakes and build on them. `correct` is the way out, and the fixture should count extraction runs that reinforce a wrong note.

### Names resolve to entities

The alias table works like a semantic DNS. It maps any name the model has met for a thing to one canonical entity, and every lookup goes through it.

- The model is the bookkeeper. When it decides that two names mean the same thing, it calls `alias`. When it is unsure, it calls `recall` first and reads the candidates.
- `recall` resolves through the table, and `add_note` and `link` resolve their `about`, `from` and `to` through it too. A note about `auth service` lands on `module:auth` and stores the canonical slug.
- Notes store the canonical slug and never the alias, so changing an alias later does not rewrite old notes. It only changes how future names resolve.
- Matching is exact after normalising case and spaces. Anything fuzzier is the model's judgement through `recall`.
- Every alias row records the batch that wrote it, the note it came from, the time and its previous target. Aliases are staged in the draft with everything else, so a failed batch writes none.
- Collisions are the model's decision. Pointing `auth` at `library:auth0` after it pointed at `module:auth` is allowed, and the history keeps both.
- A wrong alias is recoverable. `memory alias list` and `memory alias remove <name>` let you inspect and undo, and a removal restores the previous target.
- `alias` only changes future resolution. Two entities that already exist as duplicates stay separate. Merging them is not part of this design.
- The risk is a confident wrong alias, for example merging `auth` the module with `auth0` the vendor. The history and the CLI limit the damage. They do not prevent it, and the fixture should count wrong aliases.

Superaligned has a similar alias table with exact-match lookup and an LLM review step (`apps/web/src/lib/db/graph-ops.ts:440-461`). It has no merge sweep either.

### The loop core

One small module, `memory-service/src/agent`, owns the loop. It is procedural: a `run` function, a `ToolSet` of named tools with a JSON schema and a handler each, and a draft. It talks to the model through a backend session (below).

Each step sends the conversation and the tool schemas, executes the calls the model returns, and appends their results. The loop guarantees:

- **Bounded.** A maximum number of steps and an overall deadline. Cancellation through the same `signal` the transports take today.
- **Validated.** Every call is checked against its schema before the handler runs. A failure goes back to the model as a tool error, and the draft is untouched.
- **Error budget.** The loop stops after a set number of consecutive tool errors, so a model that cannot satisfy the schema does not spin.
- **Duplicates.** An identical `add_note` is rejected with a message. It is not added twice.
- **Atomic.** The draft is committed once, when the model ends the loop by replying without a tool call. A timeout, a cancellation or an exhausted budget commits nothing and fails the batch through the same path as today (`fail_stage` in `service/observe.rs`).
- **Untrusted input.** The transcript is data. Tools can only write to the draft, and they have no filesystem, network or shell access. Tool arguments are never executed or interpolated.
- **Metered.** The token usage of every step is summed into the cost meter that a single call feeds today.
- **Observable.** Each step, tool call and tool error is journaled, so a failed extraction can be read back.

The loop also serves document import, which runs the same extraction. Judge and rerank stay single calls, because they are one classification each.

### Backends

The loop talks to a backend session and not to a transport. A session has four operations and an event stream:

```text
start(system, tools, limits)  -> session
session.send(prompt)
session.next() -> tool call (id, name, arguments) | text | usage | done
session.reply(id, result)
session.interrupt()
```

Our loop owns the draft, the tool handlers, schema validation, the step limit, the deadline and the error budget. A backend only reports that the model wants a tool called and carries our answer back. The limits hold on every backend, because the loop counts tool calls itself and calls `interrupt` when one is reached. The session is the only trait, since it has more than one implementation. Everything else stays plain functions.

Each adapter is one file under `memory-service/src/agent/backend/` and speaks its backend's own protocol:

- **chat.** OpenAI-compatible chat completions with `tools` and `tool_calls`, and we drive the turns. The transport sends only a model and messages today, on purpose, so that local servers do not reject unknown fields (`llm/openai.rs`). It gains the tool fields, and `memory doctor` probes whether the endpoint accepts them. An endpoint that rejects tools cannot extract, and doctor says so.
- **codex.** `codex app-server`, a JSON-RPC protocol over stdio, with the experimental `dynamicTools` field on `thread/start`. It needs `capabilities.experimentalApi`. Codex asks for a tool call with `item/tool/call`, the loop runs it and replies, so the shape matches chat and no second server is needed. It is experimental, so supported Codex versions are pinned and `memory doctor` checks that `app-server` accepts `dynamicTools`. Whether the built-in Codex tools can be turned off for this use has not been verified.

The backend follows from `llm_provider`: an OpenAI-compatible provider uses chat, and the Codex provider uses codex. The single-call steps (judge, rerank) keep using the existing transports.

Not in the design: the Claude CLI, OpenCode and Pi as extraction backends. From Rust their tool channel is MCP, which was dropped. Each would be one more adapter file and would not change the loop. An install whose `llm_provider` is the Claude CLI or OpenCode therefore has no extraction path once the JSON path is deleted. What the service does in that case is an open question below.

The design follows how MonoCode (`usemono.dev`) works: each CLI is driven through its own protocol, behind one seam, using that CLI's own login.

### Instruction assembly

The `extraction_instruction` text splits in two. The guidance is the prose about what to extract: one fact per detail, standalone facts, skip pleasantries, how corrections work, and what `when` and `validAt` mean. The mechanics, the JSON shape today, become the tool descriptions and are generated.

- The `extraction_instruction` setting and its override replace the guidance only. The operator's text can no longer contradict the tools.
- A profile's `extract` fragments are appended to the guidance in the listed order.
- The vocabulary (categories, prefixes, relation types) lives in the tool schemas. Each type's description is in the schema, so the model sees it next to the enum.
- Nothing profile-related is stored back into the setting.
- Document import uses the profile of the namespace it writes to and the same assembly.

### What changes for `default`

The system message loses its JSON-shape paragraph, and `extraction_golden.rs` and the other fixtures that pin the old text are regenerated. A stored override that describes JSON output is stale after the change. `memory doctor` flags an override that still mentions the JSON shape. Today's JSON path is deleted, not kept as a fallback.

### Costs and risks

- A batch takes at least two model calls (the tool calls, then the stop) where it takes one today. Latency and cost go up. How much has not been measured.
- Smaller local models are often worse at tool calling than at JSON, so extraction quality on them may drop. The fixture runs on a local model as well as a hosted one.
- A model can call tools in an unexpected order, for example `link` before `add_note`. The handlers answer with a tool error that says what is missing.
- Parallel tool calls in one turn are executed in order, and the draft keeps that order.

## File format

Profiles are TOML. `[[x]]` is an array of tables: each occurrence adds one entry to the list `x`.

```toml
id = "coding"

[instructions]
extract = "Always record the reason behind a decision. Link to code by path or module slug."
judge = "Keep decisions with their reason, and fixes with their cause."
rerank = "A convention, constraint or earlier fix for the code under discussion is relevant."

[[entity_types]]
prefix = "module"
desc = "A crate, package or component"

[[categories]]
name = "fix_pattern"
desc = "A symptom, its cause and the fix"
base_importance = 0.7

[[edge_types]]
name = "depends_on"
desc = "The source needs the target to work"
from = ["module", "service"]
to = ["module", "service", "library"]
weight = 0.6
```

Binding, in `memory.toml`. `namespaces` is also editable through the settings API, because it is a mutable setting:

```toml
[[namespaces]]
name = "work"
profiles = ["coding", "product"]
```

Adding `profiles` touches `NamespacePolicy` (`config/parse.rs`), its property list and validator, `config_key_count` and the config fixtures. The resolved profile of the write namespace governs extraction and import for it. For recall, each namespace being read supplies its own vocabulary to the graph, and the `rerank` fragment comes from the write namespace only.

Presets ship with the program. User profiles live in `<home>/.memory/profiles/<id>.toml`. Users build on a preset by listing it next to their own profile. There is no `extends`.

## Evaluation

The bench crate moved to `superaligned-to/membench` after the benchmark was run. The extraction bench (`extraction-bench`, the coding fixture, the arms and the rule) last lived in this repository at commit `21c9996` and still has to be ported there. A coding fixture compares `default` against `default` plus the `coding` profile, with one arm per part: instructions and vocabulary, then edge types, then the `judge` fragment. A gain or a loss can then be attributed to a part. A separate pair of arms compares today's JSON extraction with the tool loop on the same conversations, on a hosted OpenAI-compatible model, on a local one and through Codex. It reports extraction quality, model calls per batch, latency and tokens. Every other preset needs its own fixture before it loses the experimental label. The `judge` arm is the first to drop if it shows no gain.

## Presets

| Preset    | Purpose                                                      | Status                |
| --------- | ------------------------------------------------------------ | --------------------- |
| `default` | General personal memory. Today's behaviour.                  | Exists                |
| `coding`  | Agent sessions in a repository. Episodic only.               | Shipped, experimental |
| `product` | Product managers and founders steering agents with evidence. | Shipped, experimental |
| `org`     | Ownership, roles and decisions in a team.                    | Shipped, experimental |

### Candidates

These are ideas only. None has a definition, a fixture or evidence. Each ships experimental until its fixture beats `default`. The type lists are guesses from the domain, not from a source.

| Candidate  | For                                                      | Entity types                                      | Edge types                            |
| ---------- | -------------------------------------------------------- | ------------------------------------------------- | ------------------------------------- |
| `sales`    | Founders selling                                         | `account`, `contact`, `deal`, `competitor`        | `works_at`, `champions`, `blocked_by` |
| `support`  | Customer success                                         | `customer`, `issue`, `product_area`               | `affects`, `resolved_by`              |
| `project`  | Running a team or program                                | `milestone`, `risk`, `stakeholder`, `deliverable` | `blocks`, `owned_by`, `due_before`    |
| `research` | Papers and learning, merging the earlier `learning` idea | `claim`, `source`, `method`, `dataset`            | `cites`, `disputes`, `uses`           |
| `hiring`   | Recruiting                                               | `candidate`, `role`, `interviewer`                | `interviewed_by`, `applied_for`       |
| `design`   | Product design                                           | `component`, `flow`, `finding`                    | `used_in`, `evidenced_by`             |
| `legal`    | Contracts and compliance                                 | `contract`, `party`, `obligation`, `clause`       | `binds`, `expires_on`                 |
| `security` | Security work                                            | `asset`, `vulnerability`, `finding`               | `affects`, `fixed_by`                 |

Some of these are better as combinations than as separate profiles. `engineering` could be `coding` plus incidents and runbooks, and `sales` plus `support` could share `customer`. The earlier `engineering` and `marketing` ideas are candidates in the same sense. For the early Superaligned users, `project` and `sales` look like the best fit, which is a judgement and not a measurement. `commitment` is already a built-in category, so `project` would mostly add structure around something the default already stores.

### Source profiles

A profile can describe how content arrives and not what it is about. It uses the same format, with instructions and, where useful, entity types.

- `meeting`: speakers, decisions and action items. The text says who committed to what and by when, and the entity types would be `meeting` and `action_item`.
- `chat-thread`: a noisy channel with many voices. The text says to skip banter and to keep who said what.
- `document`: imported text. Document import already has its own hardcoded wording ("the turn below is an excerpt from a document", `import.rs`). A source profile would make that wording configurable.

A source profile composes with a domain one. `["meeting", "product"]` is a product manager's meetings.

A namespace receives content from several sources, so a source profile cannot be chosen by namespace alone. It has to be chosen per ingest call, from a source tag on the call, and that tag does not exist today. How it is chosen and what supplies it is an open question below.

`product` and `org` follow the vocabulary of the Superaligned world graph (`~/repos/superaligned/docs/architecture/world-graph-org.html`): goal, metric, assumption, decision, team, person, agent. The target audience is read from that repository's docs and has not been confirmed.

### `coding`

```toml
id = "coding"

[instructions]
extract = "Store the actionable pattern (symptom, cause, fix), not the transcript. Always capture the reason behind a decision. Link to code by path or module slug. Note whether the evidence was a test, a user correction or a session."
judge = "Keep decisions with their reason, and fixes with their cause."
rerank = "A convention, constraint or earlier fix for the code under discussion is relevant."

[[entity_types]]
prefix = "module"
desc = "A crate, package or component"

[[entity_types]]
prefix = "file"
desc = "A source file, by path"

[[entity_types]]
prefix = "service"
desc = "A deployed service"

[[entity_types]]
prefix = "library"
desc = "An external dependency"

[[entity_types]]
prefix = "ticket"
desc = "An issue or pull request"

[[categories]]
name = "fix_pattern"
desc = "A symptom, its cause and the fix"
base_importance = 0.7

[[categories]]
name = "gotcha"
desc = "A trap that is easy to hit again"
base_importance = 0.6

[[edge_types]]
name = "depends_on"
desc = "The source needs the target to work"
from = ["module", "service"]
to = ["module", "service", "library"]
weight = 0.6

[[edge_types]]
name = "affects"
desc = "The ticket concerns the target"
from = ["ticket"]
to = ["module", "service", "file"]
weight = 0.6

[[edge_types]]
name = "owned_by"
desc = "The person who maintains the source"
from = ["module", "service"]
to = ["person"]
weight = 0.5
```

The memory types a coding profile needs mostly exist already: `decision`, `procedure`, `preference`, `principle`, `skill`. Only `fix_pattern` and `gotcha` are added.

### `product`

```toml
id = "product"

[instructions]
extract = "Record goals, targets and deadlines with their owner. When a fact says which signal or source it came from, keep the id (for example sig-225) as a reference and do not copy the content. Use structured attributes such as owner, status and target so a later fact can replace this one."
judge = "Keep decisions with the evidence behind them, and keep any stated goal, metric target or deadline."
rerank = "A goal, metric, decision, customer finding or competitor move about the product area in the request is relevant."

[[entity_types]]
prefix = "goal"
desc = "An outcome the team is aiming for"

[[entity_types]]
prefix = "metric"
desc = "A number the team tracks, such as weekly active teams"

[[entity_types]]
prefix = "feature"
desc = "A product capability, shipped or planned"

[[entity_types]]
prefix = "customer"
desc = "A customer, account or segment"

[[entity_types]]
prefix = "competitor"
desc = "A competing product or company"

[[categories]]
name = "assumption"
desc = "A belief the plan depends on that is not yet confirmed"
base_importance = 0.55

[[categories]]
name = "finding"
desc = "Something learned from a customer, a signal or a test"
base_importance = 0.6

[[edge_types]]
name = "measured_by"
desc = "The metric that tells whether the goal is met"
from = ["goal"]
to = ["metric"]
weight = 0.6

[[edge_types]]
name = "serves"
desc = "The goal a feature exists for"
from = ["feature"]
to = ["goal"]
weight = 0.6

[[edge_types]]
name = "requested_by"
desc = "The customer who asked for the feature"
from = ["feature"]
to = ["customer"]
weight = 0.5
```

Superaligned stores signals word for word in its own database, so the text keeps references such as `sig-225` and does not copy the content. How an agent sees those ids has not been checked. In the Superaligned model a decision, an assumption and a goal are separate kinds of memory. Here the decision uses the built-in `decision` category, the assumption is a category and the goal is an entity.

### `org`

```toml
id = "org"

[instructions]
extract = "Record who owns what, who decided, and when ownership or a policy changes. Put owner, role and status in structured attributes so a later fact replaces the earlier one."
rerank = "Ownership, role, policy and decision facts about the people or teams named in the request are relevant."

[[entity_types]]
prefix = "team"
desc = "A team or department"

[[entity_types]]
prefix = "role"
desc = "A job or responsibility, such as on-call lead"

[[entity_types]]
prefix = "vendor"
desc = "A supplier or tool the organisation pays for"

[[categories]]
name = "policy"
desc = "A rule or agreement the organisation follows"
base_importance = 0.65

[[edge_types]]
name = "member_of"
desc = "The team a person belongs to"
from = ["person"]
to = ["team"]
weight = 0.6

[[edge_types]]
name = "holds"
desc = "The role a person currently has"
from = ["person"]
to = ["role"]
weight = 0.5

[[edge_types]]
name = "owns"
desc = "The project a team is responsible for"
from = ["team"]
to = ["project"]
weight = 0.6
```

`person`, `company` and `project` already exist in `default`.

### Size

`coding`, `product` and `org` together add 13 entity types, 5 categories and 9 edge types. One namespace normally binds one or two profiles, so it sees about 8 to 11 entity types. `memory doctor` warns above 10 per kind. `feature` and `vendor` are the first to cut.

## Code that changes

This is the original plan. The section "What was built" lists where the result differs.

- `memory-core/src/entity_type.rs`: subtype becomes a string id with a vocabulary lookup. `actor` and explicit-prefix classification read it.
- `memory-core/src/types.rs`, `importance.rs`, `write_envelope.rs`, `correction_apply.rs` and `persist.rs`: open categories, absolute `base_importance`, validation against the vocabulary, and the successor category rule.
- `memory-core/src/graph/types.rs`, `build.rs`, `traverse.rs` and `live.rs`: the `Relation` variant with a label, stamped `weight` and `timeless`, and `relations` in `GraphFacts`.
- `memory-store`: the `entity_relations` table, the read and write paths on both SQLite and Postgres, and the schema-version step.
- `memory-service/src/agent` (new): the loop core, the `ToolSet`, the draft, the session trait, and the chat and codex adapters under `backend/`. `extraction.rs` shrinks to the guidance text and the four tools, and today's JSON shape, `ExtractionSchema` and the JSON retry path for extraction are deleted.
- `memory-service/src/llm/openai.rs`: `tools` and `tool_calls` in the request and response, used by the chat adapter.
- `memory-service/src/service/observe.rs` and `import.rs`: run the loop, commit the draft once, journal each step.
- `memory-store`: an `entity_aliases` table with its history, on both SQLite and Postgres, in the same schema-version step as `entity_relations`. `memory-cli`: `memory alias list` and `memory alias remove`.
- `memory-service/src/service/recall.rs` and `graph/traverse.rs`: a recall entry point for the loop that returns structure, with optional snippets, and skips the access write.
- `memory-cli`: `memory doctor` probes tool support on the chat endpoint and `dynamicTools` on `codex app-server`, and flags a stored `extraction_instruction` that still describes the JSON shape.
- The golden extraction fixtures, regenerated.
- `memory-service/src/judge.rs`, `decide/rerank.rs` and `import.rs`: fragments and the namespace's profile.
- `memory-service/src/config`: `profiles` on `NamespacePolicy`, the profile loader and resolver, and the length caps.
- `memory-server/src/mcp/tools.json` and the REST write schema: category is no longer a closed enum.
- `apps/ui`: `payload.ts` subtype decoding, `cluster-layout.ts` and `scene.ts` category handling.
- `memory-cli`: the `memory doctor` checks for vocabulary size and unbound prefixes.
- New: the preset files and the coding extraction fixture, now to be ported to `membench`.

## What was built

The design above is what shipped, with these differences and results.

### Differences from the design

- **Aliases extend the existing log.** `entity_alias.rs` is already an append-only per-namespace `aliases.jsonl` log with atomic append, chains, later-wins re-pointing and history. `AliasBook` is built on it, so there is no `entity_aliases` table and no schema step. Provenance goes in the existing `reason` field, and the previous target is replayed from the log. `memory alias list` and `memory alias remove <name>` exist.
- **Relations.** `entity_relations(memory_id, ord, type, target)` is on SQLite (schema version 2 to 3) and Postgres (4 to 5). Relation edges are bidirectional. Supersession closes the edge's interval and does not delete it. A relation on a record with no `entityRef` is ignored. A relation type with no definition keeps weight 0.5 and is not timeless.
- **Presets.** `crates/memory-service/profiles/{coding,product,org}.toml` ship embedded. Their counts match this document: 13 entity types, 5 categories and 9 edge types in the union. The loader has no label field, so "experimental" is a statement here and not data in the files.
- **Profiles directory.** User profiles are read from `$HOME/.memory/profiles`, as `memory doctor` reads them, and not from `data_dir`.
- **Backends.** The chat adapter and the Codex adapter are built. The Codex adapter was checked against Codex 0.165.0 and its schema from `codex app-server generate-json-schema --experimental`, and that version is pinned. Codex's built-in tools (`functions.exec`, `apply_patch`, `collaboration.*`, `request_user_input`) cannot be removed. They are contained by an isolated `CODEX_HOME` that only links the login, disabled features and web search, `environments: []`, a read-only sandbox and `approvalPolicy: never`. In one run `apply_patch` failed and nothing was written.
- **Providers without tools.** An install whose `llm_provider` is `claude` or `opencode` fails extraction with a clear error, and `memory doctor` reports a failure. No JSON extraction path remains in the service. The bench keeps its own copy of the old prompt as the `baseline` arm.
- **Import** extracts through the same tool loop, with the written namespace's profile.
- **Corrections** apply to the exact note id. A correction needs a live note in the write namespace, and a note created in the same batch or corrected twice is refused. A retract leaves no successor, so the existing `undo_correction`, which needs one, cannot undo it. The older regex-detected correction path still exists for callers that do not use the tools.
- **Judge and rerank fragments** are appended from the write namespace's profile. The judge fragment reaches the extraction pipeline's persistence step and the import path. The rerank fragment is looked up per recall when rerank is enabled, and a profile that fails to load there is ignored so recall still answers.
- **Loop limits.** At most 60 steps, 4 consecutive tool errors, and a deadline of the configured LLM timeout times a fixed factor. `recall` returns at most 20 nodes, at most 160 characters per snippet and at most 3000 characters of text per loop.
- **`memory doctor`.** It runs a tool-calling probe on an OpenAI-compatible endpoint, reported as a failure when the endpoint rejects tools. For Codex it reports a warning from `codex tools`. It also warns when a namespace's resolved vocabulary has more than 10 types of one kind.

### Benchmark results

All 17 conversations of the coding fixture, 3 runs per arm, on two model configurations: the OpenAI-compatible gateway with `gpt-6-luna` (chat adapter) and Codex 0.165.0 with `gpt-6.1-terra`. Recall and precision are the fixture's totals against its hand-written gold facts, averaged over the runs. Calls and tokens are per run over the 17 batches.

| Model | Arm | Recall | Precision | Model calls per batch | Input tokens per run | Time per run | Failed batches (3 runs) |
|---|---|---|---|---|---|---|---|
| chat | `baseline` (JSON) | 0.81 | 0.66 | 1.0 | 37,700 | 124 s | 2 |
| chat | `tool-loop-chat` | 0.89 | 0.82 | 3.4 | 175,700 | 150 s | 1 |
| chat | `coding-profile` | 0.98 | 0.93 | 3.3 | 182,400 | 137 s | 0 |
| Codex | `baseline` (JSON) | 0.58 | 0.35 | 1.0 | 328,200 | 141 s | 0 |
| Codex | `tool-loop-codex` | 0.74 | 0.59 | 2.65 | 887,300 | 154 s | 0 |
| Codex | `coding-profile` | 0.95 | 0.92 | 2.65 | 897,400 | 141 s | 0 |

Token and time figures are the bench's totals over the 17 batches of one run, averaged over the runs. Codex input tokens include Codex's own prompt overhead. The tool loop used about 4.7 times the input tokens on the gateway and 2.7 times on Codex, with similar time per run.

Against the baseline, the tool loop alone raised recall by 8 and 16 points and precision by 16 and 24 points. The `coding` profile on top of the tool loop raised recall by a further 9 and 21 points and precision by a further 11 and 33 points, with fewer notes returned (62 and 65 against 68 and 91).

**The rule compares each arm with its reference.** A tool loop is compared with the JSON baseline, and a profile arm with the tool loop, since the tool loop is `default` now. The tool loop passes no baseline check, because its calls per batch (2.65 to 3.4) are higher than 1 by design. The coding profile beats the tool loop on both models: recall +9 points on chat and +21 on Codex, precision +11 and +33, calls per batch 3.3 against 3.4 and 2.65 against 2.65.

Why to be careful with these numbers:

- The corpus (17 short conversations, 19 gold facts) and the `coding` preset were written in the same session, so the preset's instruction to record reasons and patterns may match what the gold facts reward. There is no held-out corpus.
- The matcher's gold terms are guesses at how a model words a fact, and have not been tuned or checked against the model outputs.
- Two model configurations, one fixture, and Codex's call counts were identical across runs.
- It measures extraction against gold facts. It does not measure whether recall with these memories helps an agent.

### Not verified

- The Postgres code paths: the databases the Postgres tests need are not available here.
- Any model beyond these two, any other fixture, and whether better extraction helps recall for an agent.
- The `check:all` script, which needs disposable Postgres and Redis databases. Its other steps were run by hand and pass.
- `cargo deny check` fails on a known advisory in `libsqlite3-sys` that predates this work (END-2390).

### Security review

An adversarial review of the new trust boundaries found one high and four medium issues, and all nine findings were fixed and tested:

- Alias poisoning. `alias` refuses a name that is already a stored entity or a batch note's entity, caps aliases at 8 per batch, and rejects control characters, names over 200 characters and names that are already another alias's target.
- `correct` needs an id that `recall` returned in the same run, and is capped at 5 per batch on top of the existing burst limit.
- `recall` output escapes `&`, `<`, `>` and `"` in the query, node lines and edges, so stored text cannot close the data frame.
- Codex containment. `apply_patch_freeform` is disabled, and `HOME` and the `XDG_*` variables point inside the isolated root. A real Codex round trip still passes. Codex 0.165 lists that feature as removed, so the flag may do nothing there.
- Reads are bounded: a Codex JSON-RPC line is capped at 4 MiB and an HTTP body at 8 MiB. URLs in errors drop credentials and query strings.
- The profile loader refuses symlinks and reads at most 64 KiB. Tool arguments over 16 KiB are refused before schema validation. `memory alias list` escapes control characters.

Accepted risks that remain:

- Codex's built-in tools cannot be removed. The fixes narrow what they can reach and do not close the gap.
- `recall` and `link` span all read namespaces, so text from a read namespace can be copied into the write namespace through `add_note`.
- Profile instruction text goes straight into the system prompt. A profile is trusted configuration.
- The review did not check the frontmatter writer's quoting of newlines in `entityRef`, what the cost meter persists, or real Codex behaviour beyond the round trip.

### Values chosen as placeholders

The fragment caps (extract 2000, judge 600, rerank 400 characters), the description limit (300), the profile file limit (64 KiB), the `#rrggbb` colour format, the doctor threshold of 10 types and the numbers in the benchmark rule are placeholders for the owner to confirm.

## Decisions taken

Defaults were taken so the work is complete. Each is cheap to reverse.

- The tool loop's cost stays: 2.65 to 3.4 calls per batch, for higher recall and precision in every run measured.
- The benchmark rule now compares a profile arm with the tool loop and a tool loop with the JSON baseline.
- A provider that is the Claude CLI or OpenCode fails extraction with a clear error, and `memory doctor` fails for it. No adapter is built for them.
- The doctor's tool-calling probe fails when an endpoint rejects tools, since extraction cannot work then.
- The Codex containment stays as built: isolated home, read-only sandbox, approvals off, no environments.
- The placeholder values stay as set: fragment caps 2000, 600 and 400 characters, description 300, profile file 64 KiB, `#rrggbb` colour, doctor threshold 10, and the rule numbers.

## Open questions

- How a source profile is chosen. Binding is per namespace, but the source varies per call, and nothing carries a source tag today.
- How a many-namespace read picks colours in the UI when two namespaces define the same prefix differently. Nothing renders a custom subtype colour yet.
- Whether the backup allow-list covers the `profiles/` directory. This has not been checked.
- A held-out corpus and tuned gold terms, so the preset is not measured on conversations written alongside it.
