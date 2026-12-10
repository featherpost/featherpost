# Benchmarks

Low resource use is Featherpost's main promise, so it is measured, not assumed. **Only the image variants memory check (§4.1) has been run so far**; other numbers in other documents are estimates until this page has data.

## 1. Targets

| Metric | Target | Measured |
|--------|--------|----------|
| App RSS, idle, after startup | < 50 MB | 14 MiB (`dev`, Docker, empty blog; §4.1) |
| App RSS under load (cached pages) | < 100 MB | not yet |
| Full stack RSS (Docker, Caddy, app, Litestream) | < 550 MB | not yet |
| Cached public page, 1 vCPU, through Caddy with TLS | ≥ 2,000 req/s, p99 < 50 ms | not yet |
| Uncached post page render | < 5 ms p50 | not yet |
| Startup to healthy (no pending migrations) | < 1 s | not yet |
| Peak RSS while making the variants of a 40 MP JPEG | < 256 MiB (container limit) | 204 to 243 MiB, median 219 MiB (`dev`, §4.1) |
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
| 2026-12-11 | 0.2.0-rc.1 + M11 (`feat/m11-media-library` at 80e75fb plus the docs commit) | `dev` | Variants of a 40 MP JPEG (§4.1) | | | | 243 MiB (max of 9; median 219) | Docker `--memory 256m`, VmHWM of `fpost`; variants in about 2 to 3 s |

### 4.1 Image variants memory check

The media job decodes one image at a time under a 40 MP and 192 MiB budget ([decision 65](decisions.md)); this check shows that making the variants of the largest image it accepts keeps the app under the 256 MiB memory limit the Docker deployment uses.

**Method.** `sh scripts/bench-variants.sh --image featherpost:bench` after `docker build -t featherpost:bench .`. The script writes a 7744 x 5164 JPEG (39.99 MP, 10.7 MiB, a gradient with a fine texture; `cargo run --example bench_jpeg`), starts the image with `--memory 256m --memory-swap 256m` on an empty named volume, creates the administrator with `fpost create-admin`, signs in, uploads the JPEG with `POST /api/v1/media`, and polls `GET /api/v1/media` until the item's `thumb_url` is the 640 px variant (all three variants written). It then reads `VmHWM` (peak resident set) of the `fpost` process from `/proc` through a sidecar container in its PID namespace, the container cgroup's `memory.peak`, and the highest `docker stats` sample, and fails if the container was killed for memory or the peak reaches 256 MiB.

**Run (2026-12-11).** `dev`: Apple M1, Docker 29.5.2 in a Colima VM (aarch64, 2 CPUs, 2 GiB), so a `linux/arm64` image built from this repository at commit 80e75fb with the M11 docs changes (the image's code is the same as the commit that adds this page). Nine runs:

| Run | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |
|-----|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| Peak RSS (VmHWM), MiB | 222 | 243 | 222 | 205 | 223 | 218 | 204 | 205 | 219 |

Idle RSS before the upload: 14 MiB. The cgroup's `memory.peak` was within 1 MiB of VmHWM in every run where it was read; `docker stats` samples (about one a second) peaked at 64 to 89 MiB, so they miss the short decode peak and are not used for the result. The container was never killed for memory. Variants took about 2 to 3 seconds.

**Limits.** One machine, `arm64` only (an `amd64` VPS may differ by the allocator's behaviour); the picture is synthetic, not a camera file (no Exif, a smooth gradient: the decoded size, which drives the peak, is the same for any 40 MP RGB JPEG); one upload at a time with no page traffic, so the margin under 256 MiB (13 to 52 MiB) is what is left for requests and the page cache while a large image is processed. The same image gives 204 to 243 MiB from run to run; the spread is not explained yet (allocator reuse across blocking threads is the likely cause), so the highest run is the figure to plan with.

## 5. Comparison (planned)

Same hardware and dataset size for Ghost (official Docker image + MySQL 8) and WordPress (official image + MariaDB + a page-cache plugin), using their default production setup. Methodology and configuration files are published so others can reproduce the numbers.
