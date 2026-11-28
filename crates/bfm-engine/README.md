# bfm-engine

Embeddable Rust runtime for [BFM](https://github.com/superaligned-to/bfm): knowledge-graph core, PostgreSQL storage and vector search, memory recall, optional LLM transport client, loopback HTTP/MCP server, and managed embedded PostgreSQL.

For talking to an already-running BFM server over HTTP without pulling in the engine runtime, use the [`bfm`](https://crates.io/crates/bfm) client crate instead.

## Features

All features are enabled by default. Disable defaults to embed only the core graph, PostgreSQL store, service layer, and memory recall without the HTTP/MCP server, LLM client, or embedded Postgres manager:

```toml
# Full embeddable engine (default)
bfm-engine = "0.2"

# Core + store + service + memory recall only
bfm-engine = { version = "0.2", default-features = false }

# Custom subset
bfm-engine = { version = "0.2", default-features = false, features = ["llm", "postgres-embedded", "server"] }
```

- `llm` — minimal LLM completion transport client (OpenAI-compatible HTTP and coding harness CLIs).
- `server` — HTTP and MCP server surface (`boot`, routes, ACLP callback server).
- `postgres-embedded` — managed embedded PostgreSQL cluster lifecycle (`pg`).
