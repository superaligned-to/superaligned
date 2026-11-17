# Quickstart

`install.sh` downloads a release binary, verifies its checksum and runs `bfm init`. It cannot download while the repository is private, so build from source with [rustup](https://rustup.rs/).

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

`bfm init` asks for the model endpoint (any OpenAI-compatible base URL, OpenAI by default), its API key, the fast and deep model names, where embeddings come from (the same endpoint, another endpoint, or none for keyword search only) and where memories are stored (a PostgreSQL that BFM downloads and runs, or a database URL). It then writes `bfm.toml` and offers to wire up agents and to run BFM as a background service. Nothing is sent to the model during setup; `bfm doctor --verify` checks the models afterwards. Every other setting is a key in `bfm.toml`; see [configuration.md](configuration.md).

> **Are you an AI agent?** Run `bfm install <your host>`, then `bfm doctor`. The MCP tool schemas are in `crates/bfm-server/src/mcp/tools.json`.
