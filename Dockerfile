# syntax=docker/dockerfile:1.24

FROM rust:1.98.0-alpine@sha256:a10e64dd139b7387337c7fbe8aca31b959b57b2fd4c8ae20a02cf1d6ea424dce AS server
ARG CARGO_BUILD_JOBS
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
COPY docs/openapi.json docs/openapi.json
RUN --mount=type=cache,id=superaligned-server-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=superaligned-server-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=superaligned-server-target,target=/src/target,sharing=locked \
    cargo build --release --locked -p superaligned-cli --bin superaligned-server \
    && install -D target/release/superaligned-server /out/superaligned-server

FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab
ARG SUPERALIGNED_VERSION=local
LABEL org.opencontainers.image.title="superaligned" \
      org.opencontainers.image.description="Superaligned: open-source memory layer for AI agents. HTTP API and MCP server." \
      org.opencontainers.image.version=$SUPERALIGNED_VERSION \
      org.opencontainers.image.source=https://github.com/superaligned-to/superaligned \
      io.modelcontextprotocol.server.name="io.github.superaligned-to/superaligned"
COPY --from=server /out/superaligned-server /usr/local/bin/superaligned-server
ENV SUPERALIGNED_LISTEN_ADDRESS=0.0.0.0 \
    SUPERALIGNED_LISTEN_PORT=8787 \
    SUPERALIGNED_AUTH_MODE=tokens
USER 65532:65532
EXPOSE 8787
HEALTHCHECK --interval=10s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/superaligned-server", "probe"]
ENTRYPOINT ["/usr/local/bin/superaligned-server"]
