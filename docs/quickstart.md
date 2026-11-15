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

The service answers at <http://127.0.0.1:8787> with no login, so keep it on loopback. Coming from an install called `memory`? Run `bfm upgrade --dry-run` first. To run BFM as a Docker image instead, see [self-hosting](self-hosting.md).

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.
