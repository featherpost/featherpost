# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Server skeleton: axum on tokio, graceful shutdown, structured logging.
- Host-aware routing for the `split`, `single` and `local` deployment modes; unknown hosts get `421`.
- SQLite with WAL, separate read/write pools, migrations, automatic backup before migrating an existing database.
- `/healthz` endpoint and `featherpost healthcheck` command.
- Multi-stage Dockerfile (distroless, non-root), Docker Compose files and Caddyfiles for `split` and `single`.
- CI (fmt, clippy, tests, cargo-deny, Docker smoke test) and multi-arch image release workflow.

### Fixed
- Caddyfiles: raise the admin request body limit from 60 MB to 110 MB so zip uploads up to the default 100 MB limit are not rejected by the proxy.
