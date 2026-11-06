# agent-context-lifecycle-protocol

Rust types, validation, framing, stdio transport, server, client and host for [Agent Context Lifecycle Protocol 0.1](https://github.com/superaligned-to/agent-context-lifecycle-protocol/blob/main/docs/spec/0.1.md). The crate mirrors the TypeScript packages `@superaligned/aclp-protocol`, `@superaligned/aclp-transport-stdio`, `@superaligned/aclp-server`, `@superaligned/aclp-client` and `@superaligned/aclp-host`; the specification owns normative semantics.

## Install

```sh
cargo add agent-context-lifecycle-protocol
```

Add the role you build. A context provider needs `server`; an agent host needs `host`, which includes `client`:

```sh
cargo add agent-context-lifecycle-protocol --features server
cargo add agent-context-lifecycle-protocol --features host
```

The server and host examples below start a tokio runtime with `#[tokio::main]`, which needs `cargo add tokio --features macros,rt`. The host example also needs the `io-util` feature for its in-memory pipe.

## Features

Every feature is additive. The default build has no async runtime.

| Feature | Adds | Depends on |
| --- | --- | --- |
| (none) | `protocol`: wire types, schema validation, `decode_frame`, `encode_frame`, `validate_message`, connection policy and error codes | `serde`, `serde_json`, `thiserror`, `url` |
| `stdio` | `stdio`: newline-delimited frame reader, bounded writer, `serve_streams`, `serve_stdio` and `connect_process` | `tokio` |
| `server` | `server`: `Server`, the `Handler` trait, session change notifications and bounded resolve, event and receipt workers | `stdio` |
| `client` | `client`: `connect_client`, negotiation against a manifest, `ContextClient` resolve, events, receipts and change listeners | `stdio` |
| `host` | `host`: `ContextHost`, sessions, item selection under budget, token counting through a `ModelAdapter`, and receipts | `client` |

## Protocol

Decode an inbound frame, check it against the 0.1 schemas, and answer with a typed error.

```rust
use agent_context_lifecycle_protocol::protocol::{
    DecodeOptions, ErrorCode, KnownMessage, MessageValidation, RpcEnvelope, decode_frame,
    encode_frame, error_response, validate_message,
};

let line = br#"{"jsonrpc":"2.0","id":"h1","method":"context/resolve","params":{}}"#;
let frame = decode_frame(line, DecodeOptions::default())?;
let raw = serde_json::to_value(&frame.message)?;

let reply = match validate_message(&raw) {
    MessageValidation::Valid { message, .. } if matches!(*message, KnownMessage::Resolve(_)) => None,
    MessageValidation::Reject { id, code } => Some(error_response(Some(id), code, "rejected")),
    _ => None,
};

let reply = reply.expect("empty params are rejected");
assert_eq!(reply.error.code, ErrorCode::InvalidParams.code());

let bytes = encode_frame(&RpcEnvelope::Error(reply), DecodeOptions::default())?;
assert_eq!(bytes.last(), Some(&b'\n'));
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Server

A context provider implements `Handler` and serves it over stdin and stdout. This is the Rust form of `examples/server.mjs`; `cargo run --example server --features server` runs it.

```rust,no_run
use agent_context_lifecycle_protocol::protocol::{Id, Item, Limits, PositiveCounter, ServerIdentity};
use agent_context_lifecycle_protocol::server::{
    Handler, HandlerError, ResolveContext, Server, ServerOptions,
};

struct Notes;

impl Handler for Notes {
    async fn resolve(&self, ctx: ResolveContext) -> Result<Vec<Item>, HandlerError> {
        Ok(vec![Item {
            id: Id::new("note-1").map_err(|_| HandlerError::Failed)?,
            content: "Run the parser tests.".to_owned(),
            scope: ctx.request().scope.clone(),
            relevance: None,
            source_refs: None,
        }])
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let identity = ServerIdentity {
        id: Id::new("notes")?,
        name: "Local notes".to_owned(),
    };
    let limits = Limits {
        max_frame_bytes: PositiveCounter::new(65_536)?,
        max_inflight_resolves: PositiveCounter::new(2)?,
    };
    Server::new(ServerOptions::new(identity, limits), Notes)?
        .serve_stdio()
        .await?;
    Ok(())
}
```

## Host and client

A host connects one client per provider, binds the clients to a `ContextHost`, and dispatches each model attempt through a session. The host resolves every provider, selects items within the budget, measures the rendered input with the `ModelAdapter`, hands it off, and returns one receipt per provider.

To run as a test, this example serves the provider over an in-memory pipe. For a provider process, replace the pipe with `connect_process(ProcessOptions::new(command, cwd))` from `stdio`.

```rust
use std::sync::Arc;
use std::time::Duration;

use agent_context_lifecycle_protocol::client::{ClientOptions, InitializeOffer, connect_client};
use agent_context_lifecycle_protocol::host::{
    AttemptOptions, ContextHost, ControlledAdapter, DispatchDisposition, HostOptions,
    ModelAttemptInput, ModelTarget, ProviderBinding,
};
use agent_context_lifecycle_protocol::protocol::{
    Boundary, Capabilities, Counter, Grants, HostIdentity, Id, Input, Item, ItemStatus, Limits,
    Manifest, NonEmptyString, PositiveCounter, Residency, Scope, ScopeKind, ServerIdentity,
    TokenizerIdentity,
};
use agent_context_lifecycle_protocol::server::{
    Handler, HandlerError, ResolveContext, Server, ServerOptions,
};
use agent_context_lifecycle_protocol::stdio::{StreamOptions, serve_streams};
use serde_json::json;

struct Notes;

impl Handler for Notes {
    async fn resolve(&self, ctx: ResolveContext) -> Result<Vec<Item>, HandlerError> {
        Ok(vec![Item {
            id: Id::new("note-1").map_err(|_| HandlerError::Failed)?,
            content: "Run the parser tests.".to_owned(),
            scope: ctx.request().scope.clone(),
            relevance: None,
            source_refs: None,
        }])
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let limits = Limits {
        max_frame_bytes: PositiveCounter::new(65_536)?,
        max_inflight_resolves: PositiveCounter::new(2)?,
    };
    let identity = ServerIdentity {
        id: Id::new("notes")?,
        name: "Local notes".to_owned(),
    };
    let (host_end, server_end) = tokio::io::duplex(65_536);
    let (rx, tx) = tokio::io::split(server_end);
    let server = Server::new(ServerOptions::new(identity, limits), Notes)?;
    tokio::spawn(server.serve(serve_streams(rx, tx, StreamOptions::default())?));

    let manifest: Manifest = serde_json::from_value(json!({
        "manifest_version": "0.1",
        "server": { "id": "notes", "name": "Local notes" },
        "transport": { "type": "stdio", "command": "notes-server", "args": [] },
        "requires": { "boundaries": ["model.before_request"], "profiles": [] },
        "requests": {
            "profiles": [],
            "events": [],
            "input_fields": ["current_task"],
            "scopes": [{ "kind": "project", "id": "demo" }],
        },
    }))?;
    let offer = InitializeOffer {
        versions: vec![NonEmptyString::new("0.1")?].try_into()?,
        installation_id: Id::new("notes-installation")?,
        host: HostIdentity {
            name: "demo".to_owned(),
            version: "0.1".to_owned(),
        },
        capabilities: Capabilities {
            boundaries: vec![Boundary::ModelBeforeRequest],
            profiles: Vec::new(),
            residency: Residency::Removable,
        },
        grants: Grants {
            events: Vec::new(),
            input_fields: manifest.requests.input_fields.clone(),
            scopes: manifest.requests.scopes.clone(),
        },
        limits,
        auth: None,
    };
    let (rx, tx) = tokio::io::split(host_end);
    let transport = serve_streams(rx, tx, StreamOptions::default())?;
    let client = Arc::new(connect_client(&manifest, transport, offer, ClientOptions::default()).await?);

    let binding = ProviderBinding {
        installation_id: Id::new("notes-installation")?,
        client: Arc::clone(&client),
        order: Counter::ZERO,
        max_tokens: Counter::new(2000)?,
        max_items: Counter::new(8)?,
        max_bytes: Counter::new(10_000)?,
        timeout: Duration::from_millis(500),
        required: true,
    };
    let host = ContextHost::new(HostOptions::new(vec![binding], ControlledAdapter::default()))?;
    let scope = Scope {
        kind: ScopeKind::Project,
        id: Id::new("demo")?,
    };
    let session = host.open_session(Id::new("demo-session")?, scope)?;

    let attempt = ModelAttemptInput {
        target: ModelTarget {
            id: Id::new("local-model")?,
            tokenizer: TokenizerIdentity {
                id: NonEmptyString::new("controlled-pairs")?,
                revision: NonEmptyString::new("1")?,
            },
        },
        baseline: vec!["User: Review the parser.".to_owned()],
        current_input: Input {
            current_task: Some("Review the parser".to_owned()),
            ..Input::default()
        },
        current_input_truncations: Vec::new(),
        cause_event_ids: Vec::new(),
        input_limit: Counter::new(10_000)?,
        context_limit: Counter::new(5000)?,
        reserved_output_tokens: Counter::new(1000)?,
    };
    let res = session
        .dispatch(attempt, AttemptOptions::new(Duration::from_secs(1)))
        .await?;

    assert!(matches!(res.disposition, DispatchDisposition::Submitted { .. }));
    assert_eq!(res.receipts.len(), 1);
    assert_eq!(res.receipts[0].items[0].status, ItemStatus::Included);

    host.close().await;
    client.close().await;
    Ok(())
}
```

## Interoperability with the TypeScript SDK

The repository tests both directions over stdio:

- `packages/conformance/test/rust.interop.test.ts` drives the Rust `server` and `provider_fixture` examples with the TypeScript client and host, and compares the results with the TypeScript servers.
- `tests/interop_ts_server.rs` drives `examples/server.mjs` and the TypeScript provider fixture with the Rust client and host. It skips with a message when Node.js or the pnpm workspace is not installed.
- `tests/interop_run_example.rs` runs the two-provider flow of `@superaligned/aclp-conformance` with the Rust host and Rust servers: two providers, two parallel tool results and a continuation attempt.

## Limits

`decode_frame` rejects frames over 65,536 bytes and nesting deeper than 64 by default. Callers can raise these to the negotiated `max_frame_bytes` and to at most 256 levels. The stdio reader accepts a frame limit up to 16,777,216 bytes. IDs are nonempty and at most 128 UTF-8 bytes. Counters stay within 0 to 9,007,199,254,740,991 and never wrap.

## Status

Version 0.1.0 implements Agent Context Lifecycle Protocol 0.1. While the version is 0.x, a minor release can break the API.

## License

MIT.
