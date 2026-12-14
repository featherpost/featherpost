# syntax=docker/dockerfile:1

# ---- 0. Editor bundle (JavaScript and CSS embedded into the binary) ----
FROM node:26-bookworm-slim@sha256:4a5807762790d6e489c993634938788d597859e636be4c5219f4f3690119ba2f AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run licenses && npm run build

# ---- 1. Dependency recipe (cargo-chef caches compiled dependencies) ----
FROM rust:1.100-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS chef
RUN cargo install cargo-chef --version 0.1.78 --locked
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
# The real editor bundle or no image: never the stub of a build without Node.
RUN FPOST_REQUIRE_WEB_BUNDLE=1 cargo build --release --locked -p featherpost --bin fpost \
    && mkdir -p /out/data/tmp \
    && cp target/release/fpost /out/fpost

# ---- 3. Runtime: distroless, no shell, runs as non-root (uid 65532) ----
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
# Set by the release workflow (the tag and the commit); empty in a local build.
ARG VERSION=""
ARG REVISION=""
LABEL org.opencontainers.image.title="Featherpost" \
      org.opencontainers.image.description="A lightweight, self-hosted blog engine" \
      org.opencontainers.image.source="https://github.com/featherpost/featherpost" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"

COPY --from=builder /out/fpost /usr/local/bin/fpost
COPY --from=builder --chown=65532:65532 /out/data /data

# Two glibc malloc arenas: each blocking thread would otherwise keep its own
# arena, and the image decode peaks then vary by tens of MiB between runs.
# SQLite's temporary files (a VACUUM of a backup copy needs about the size of
# the database) go to the data disk: the compose files mount /tmp as tmpfs,
# which would count them against the container's memory limit.
ENV DATA_DIR=/data \
    BIND_ADDR=0.0.0.0:3000 \
    LOG_FORMAT=json \
    DEPLOY_MODE=local \
    MALLOC_ARENA_MAX=2 \
    SQLITE_TMPDIR=/data/tmp

EXPOSE 3000
VOLUME ["/data"]
USER nonroot
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/fpost", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/fpost"]
CMD ["serve"]
