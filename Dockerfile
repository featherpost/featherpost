# syntax=docker/dockerfile:1

# ---- 0. Editor bundle (JavaScript and CSS embedded into the binary) ----
FROM node:24-bookworm-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run licenses && npm run build

# ---- 1. Dependency recipe (cargo-chef caches compiled dependencies) ----
FROM rust:1.100-bookworm AS chef
RUN cargo install cargo-chef --locked
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---- 2. Build ----
FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
# Compiled dependencies are cached in this layer until Cargo.toml/Cargo.lock change.
RUN cargo chef cook --release --recipe-path recipe.json -p featherpost
COPY . .
COPY --from=web /web/dist web/dist
RUN cargo build --release --locked -p featherpost --bin featherpost \
    && mkdir -p /out/data \
    && cp target/release/featherpost /out/featherpost

# ---- 3. Runtime: distroless, no shell, runs as non-root (uid 65532) ----
FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.title="Featherpost" \
      org.opencontainers.image.description="A lightweight, self-hosted blog engine" \
      org.opencontainers.image.source="https://github.com/featherpost/featherpost" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

COPY --from=builder /out/featherpost /usr/local/bin/featherpost
COPY --from=builder --chown=65532:65532 /out/data /data

ENV DATA_DIR=/data \
    BIND_ADDR=0.0.0.0:3000 \
    LOG_FORMAT=json \
    DEPLOY_MODE=local

EXPOSE 3000
VOLUME ["/data"]
USER nonroot
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/featherpost", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/featherpost"]
CMD ["serve"]
