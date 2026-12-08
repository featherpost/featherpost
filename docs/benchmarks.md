# Benchmarks

Low resource use is Featherpost's main promise, so it is measured, not assumed. **No results have been published yet**; numbers in other documents are estimates until this page has data.

## 1. Targets

| Metric | Target | Measured |
|--------|--------|----------|
| App RSS, idle, after startup | < 50 MB | not yet |
| App RSS under load (cached pages) | < 100 MB | not yet |
| Full stack RSS (Docker, Caddy, app, Litestream) | < 550 MB | not yet |
| Cached public page, 1 vCPU, through Caddy with TLS | ≥ 2,000 req/s, p99 < 50 ms | not yet |
| Uncached post page render | < 5 ms p50 | not yet |
| Startup to healthy (no pending migrations) | < 1 s | not yet |
| Image size (amd64) | < 50 MB | not yet |

## 2. Reference hardware

| Name | Spec |
|------|------|
| `vps-1c4g` | 1 vCPU, 4 GB RAM, SSD, Ubuntu 24.04, Docker (the design target) |
| `rpi5` | Raspberry Pi 5, 4 GB, Raspberry Pi OS 64-bit |
| `dev` | Developer laptop, for relative comparisons only |

## 3. Method

- Build the release image from a tagged commit; record version and commit hash.
- Seed a dataset: 1,000 posts (mixed lengths), 50 tags, 500 images, 20 HTML posts.
- Load generator on a **separate** machine in the same region: [`oha`](https://github.com/hatoo/oha), 30 s warm-up, 60 s measurement, 64 connections.
- Scenarios:
  1. `GET /` (cached)
  2. `GET /posts/{slug}` (cached, random slugs)
  3. `GET /posts/{slug}` with the cache disabled
  4. `GET /search?q=…` (FTS)
  5. Admin save of a 5,000-word post (latency only)
  6. Import of a 30-image Markdown folder (duration, peak RSS)
- Memory: `docker stats --no-stream` and `/proc/<pid>/status` (`VmRSS`, `VmHWM`) sampled every second.
- Report median of three runs.

## 4. Results

| Date | Version | Hardware | Scenario | req/s | p50 | p99 | Peak RSS | Notes |
|------|---------|----------|----------|------:|----:|----:|---------:|-------|
| none yet | | | | | | | | |

## 5. Comparison (planned)

Same hardware and dataset size for Ghost (official Docker image + MySQL 8) and WordPress (official image + MariaDB + a page-cache plugin), using their default production setup. Methodology and configuration files are published so others can reproduce the numbers.
