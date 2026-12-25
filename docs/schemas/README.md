# Starter Schema Profiles

A schema says which node and edge types a graph accepts. Superaligned graphs pin to versioned schema profiles stored as metamodel graphs. Every graph starts on the built-in `default` schema (stored as `ontology_default`), or you can bind a graph to a custom profile or schemaless mode (`none`).

## Included Profiles

- [coding.yaml](coding.yaml): Codebase and engineering memory (repositories, services, modules, tools, architecture decisions, issues with ticket keys, incidents, bugs, principles, commitments, and patterns).
- [personal.yaml](personal.yaml): Personal assistant memory (people, projects, places, topics, habits, objectives, preferences, routines, and goals).
- [team.yaml](team.yaml): Team and CRM memory (accounts, contacts, projects, milestones, risks, and decision records).
- [founder.yaml](founder.yaml): Founder and product-builder memory (products, repositories, tools, issues, milestones, decisions, principles, commitments, risks, and hypotheses).

Each starter profile includes the core memory categories (`fact` as fallback) and memory link edges (`about`, `supports`, `contradicts`, `elaborates`, `corrects`, `co_occurs`, `relation`, `source`), alongside typed domain nodes and domain/range-checked edges.

## End-to-End CLI Workflow

### 1. List existing schema profiles

```sh
superaligned graph schema list
superaligned graph schema list --json
```

### 2. Inspect or export the default schema

```sh
superaligned graph schema get --graph default > custom.yaml
```

Edit `custom.yaml` to add or adjust `node_types`, `edge_types`, properties, `domain`, `range`, or `extends`. Pass `--json` to print JSON instead of YAML.

### 3. Create a reusable schema profile

From a starter or edited YAML file (JSON files are also accepted):

```sh
superaligned graph schema create coding_profile --file docs/schemas/coding.yaml
```

Or by cloning an existing graph's effective schema:

```sh
superaligned graph schema create team_custom --from default
```

### 4. Create a graph bound to a profile

Bind to the latest revision of a profile:

```sh
superaligned graph create eng --schema coding_profile --use
```

Pin to a specific revision:

```sh
superaligned graph create eng_v1 --schema coding_profile@1
```

Or create a paired schema profile (`<name>_schema`) and graph in one command from a local schema file:

```sh
superaligned graph create crm --schema docs/schemas/team.yaml --use
```

You can also create a schemaless graph with `--schema none`.

### 5. Safely upgrade or rebind an existing graph

Import an updated schema into your profile (creating a new revision):

```sh
superaligned graph schema import --graph coding_profile --file updated_coding.yaml
```

Then advance or switch an existing graph's binding:

```sh
superaligned graph schema bind eng coding_profile@2
superaligned graph schema bind --schema coding_profile
superaligned graph schema bind eng --schema none
```

`bind` also takes a schema file. It imports the file into the paired profile (`<graph>_schema`) and binds the graph to the new revision:

```sh
superaligned graph schema bind crm docs/schemas/team.yaml
```

Before updating the binding, the engine validates all current live nodes and edges in the graph against the target schema revision and rejects the change if any live record violates it.
