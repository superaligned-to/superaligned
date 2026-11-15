# syntax=docker/dockerfile:1.24

FROM node:26.11.1-alpine@sha256:143494b1da2945f061539253adc65e4f1569ddf07da2d384c022c791a9d90a4a AS ui
WORKDIR /src
RUN npm install --global pnpm@10.30.3
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY apps/ui/package.json apps/ui/package.json
COPY apps/openclaw/package.json apps/openclaw/package.json
RUN --mount=type=cache,target=/root/.local/share/pnpm/store \
    pnpm install --frozen-lockfile --filter bfm-ui...
COPY apps/ui apps/ui
RUN pnpm --filter bfm-ui build && mkdir /empty

FROM rust:1.98.0-alpine@sha256:a10e64dd139b7387337c7fbe8aca31b959b57b2fd4c8ae20a02cf1d6ea424dce AS server
ARG CARGO_BUILD_JOBS
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
COPY libs libs
COPY docs/openapi.json docs/openapi.json
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p bfm-server \
    && install -D target/release/bfm-server /out/bfm-server

FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab
ARG BFM_VERSION=local
LABEL org.opencontainers.image.version=$BFM_VERSION \
      org.opencontainers.image.source=https://github.com/superaligned-to/bfm
COPY --from=server /out/bfm-server /usr/local/bin/bfm-server
COPY --from=ui /src/apps/ui/dist /usr/share/bfm/ui
COPY --from=ui --chown=65532:65532 /empty /data
ENV BFM_UI_DIR=/usr/share/bfm/ui \
    BFM_DATA_DIR=/data \
    BFM_LISTEN_ADDRESS=0.0.0.0 \
    BFM_LISTEN_PORT=8787
VOLUME /data
USER 65532:65532
EXPOSE 8787
HEALTHCHECK --interval=10s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/bfm-server", "probe"]
ENTRYPOINT ["/usr/local/bin/bfm-server"]
