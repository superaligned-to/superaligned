# Quickstart

Two install paths arrive with the first release: the **desktop app** (a DMG that installs the app and the `bfm` command) and **CLI only** (an install script; add the app later from the DMG). Until a release exists, build from source with [rustup](https://rustup.rs/).

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
cargo build --release --locked -p bfm-cli
export PATH="$PWD/target/release:$PATH"

bfm init
bfm install claude-code
bfm doctor
bfm serve
```

The service answers at <http://127.0.0.1:8787> with no login, so keep it on loopback. To run BFM as a Docker image instead, see [self-hosting](self-hosting.md).

`bfm init` checks which agent CLIs are signed in, whether Ollama answers and which models it lists, then asks for one provider and model for every text job. A model it cannot list is typed by hand and marked `manual, not verified`. It can route extraction and the judge to different providers, and offers embeddings from Ollama, the catalogue, a custom endpoint, or keyword search only. Before saving it shows each job's provider and model, whether text leaves this machine, the billing mode (`unknown` when it cannot tell) and every key that changes, then asks `Save these changes?` with the default `no`. Nothing is verified, downloaded or restarted without its own prompt: before it saves, setup offers a small check of each route with synthetic input (default `no`), and `bfm doctor --verify` runs the same check later. A plain `bfm doctor` makes no model calls and lists each route as `configured, not verified`. If a config already exists, choose `Change inference and embeddings (keep everything else)` to leave storage, namespaces, secrets and every other key as they are; if a server is running, setup prints the restart command.

## Dashboard

A read-only dashboard over the HTTP API:

```bash
pnpm install --frozen-lockfile
pnpm --filter bfm-ui build
pnpm --filter bfm-ui start
```

Open <http://127.0.0.1:8790>. The desktop app in `apps/desktop` bundles the same UI.

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.
