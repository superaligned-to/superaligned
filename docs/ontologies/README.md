# Starter Ontology Profiles

Superaligned graphs pin to versioned ontology profiles stored as metamodel graphs. Every graph starts on the built-in `default` ontology (`ontology_default`), or you can bind a graph to a custom profile or schemaless mode (`none`).

## Included Profiles

- [coding.yaml](coding.yaml): Codebase and engineering memory (repositories, services, modules, tools, architecture decisions, issues with ticket keys, incidents, bugs, principles, commitments, and patterns).
- [personal.yaml](personal.yaml): Personal assistant memory (people, projects, places, topics, habits, objectives, preferences, routines, and goals).
- [team.yaml](team.yaml): Team and CRM memory (accounts, contacts, projects, milestones, risks, and decision records).
- [founder.yaml](founder.yaml): Founder and product-builder memory (products, repositories, tools, issues, milestones, decisions, principles, commitments, risks, and hypotheses).

Each starter profile includes the core memory categories (`fact` as fallback) and memory link edges (`about`, `supports`, `contradicts`, `elaborates`, `corrects`, `co_occurs`, `relation`, `source`), alongside typed domain nodes and domain/range-checked edges.

## End-to-End CLI Workflow

### 1. List existing ontology profiles

```sh
superaligned graph ontology list
superaligned graph ontology list --json
```

### 2. Inspect or export the default ontology

```sh
superaligned graph ontology get --graph default > custom.yaml
```

Edit `custom.yaml` to add or adjust `node_types`, `edge_types`, properties, `domain`, `range`, or `extends`. Pass `--json` to print JSON instead of YAML.

### 3. Create a reusable ontology profile

From a starter or edited YAML file (JSON files are also accepted):

```sh
superaligned graph ontology create coding_profile --file docs/ontologies/coding.yaml
```

Or by cloning an existing graph's effective ontology:

```sh
superaligned graph ontology create team_custom --from default
```

### 4. Create a graph bound to a profile

Bind to the latest revision of a profile:

```sh
superaligned graph create eng --ontology coding_profile --use
```

Pin to a specific revision:

```sh
superaligned graph create eng_v1 --ontology coding_profile@1
```

Or create a paired ontology profile (`<name>_ontology`) and graph in one command from a local schema file:

```sh
superaligned graph create crm --schema docs/ontologies/team.yaml --use
```

You can also create a schemaless graph with `--ontology none`.

### 5. Safely upgrade or rebind an existing graph

Import an updated schema into your profile (creating a new revision):

```sh
superaligned graph ontology import --graph coding_profile --file updated_coding.yaml
```

Then advance or switch an existing graph's binding:

```sh
superaligned graph ontology bind eng coding_profile@2
superaligned graph ontology bind --ontology coding_profile
superaligned graph ontology bind eng --ontology none
```

Before updating the binding, the engine validates all current live nodes and edges in the graph against the target ontology revision and rejects the change if any live record violates the target schema.
