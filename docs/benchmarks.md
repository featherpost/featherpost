# Benchmarks

Low resource use is Featherpost's main promise, so it is measured, not assumed. **Measured so far: the image variants memory check (§4.1) and the app alone on a developer laptop (§4.2).** The `vps-1c4g` numbers through Caddy and the Docker figures are still to be measured; other numbers in other documents are estimates until this page has them.

## 1. Targets

| Metric | Target | Measured |
|--------|--------|----------|
| App RSS, idle, after startup | < 50 MB | 14 MiB (`dev`, Docker, empty blog; §4.1); 35 MiB with 1,000 posts (`dev`, native; §4.2) |
| App RSS under load (cached pages) | < 100 MB | 48 MiB peak; 62 MiB right after rendering all 1,000 posts once (`dev`, native, §4.2) |
| Full stack RSS (Docker, Caddy, app) | < 550 MB | not yet |
| Cached public page, 1 vCPU, through Caddy with TLS | ≥ 2,000 req/s, p99 < 50 ms | not yet on `vps-1c4g`; `dev` without Caddy: 67,800 req/s, p99 1.7 ms (§4.2) |
| Uncached post page render | < 5 ms p50 | 0.53 ms p50, 0.70 ms p99, request included (`dev`, §4.2) |
| Startup to healthy (no pending migrations) | < 1 s | 30 ms (median of 3; 0.66 s on a cold file cache), 1,000 posts (`dev`, §4.2) |
| Peak RSS while making the variants of a 40 MP JPEG | < 256 MiB (container limit); ≤ 200 MiB to leave room for requests | 198 to 199 MiB (`dev`, §4.1) |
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
| 2026-12-11 | 0.2.0-rc.1 + M11 (`feat/m11-media-library` at 80e75fb plus the docs commit) | `dev` | Variants of a 40 MP JPEG (§4.1) | | | | 243 MiB (max of 9; median 219) | Before the allocator settings below; Docker `--memory 256m`, VmHWM of `fpost`; variants in about 2 to 3 s |
| 2026-12-11 | same, plus `MALLOC_ARENA_MAX=2` and `malloc_trim` around the decode | `dev` | Variants of a 40 MP JPEG (§4.1) | | | | 199 MiB (max of 9; median 199) | Docker `--memory 256m`, VmHWM of `fpost` |
| 2026-12-11 | same, plus the work budget and resize-then-encode (§4.1, build E) | `dev` | Variants: 40 MP JPEG, 40 MP WebP, largest admitted RGBA PNG, JPEG with a 19 MiB upload at once (§4.1) | | | | 223 MiB (max of 15) | 40 MP RGBA PNG refused (no variants, 40 MiB); per case in §4.1 |
| 2026-12-11 | same, budget 176 MiB so portrait photos fit (§4.1, build F) | `dev` | Variants: 40 MP JPEG portrait (Exif 6 and stored), largest admitted RGBA PNG, portrait JPEG with a 19 MiB upload at once (§4.1) | | | | 217 MiB (max of 13) | 40 MP RGBA PNG still refused |
| 2026-12-11 | same, budget 180 MiB (`MEDIA_DECODE_BUDGET_MIB`) so 9:16 fits, and the image work slot (§4.1, builds G and G1) | `dev` | Variants: 40 MP 9:16 JPEG alone and with a 19 MiB upload at once, portrait JPEG with a 19 MiB upload at once, largest admitted RGBA PNG (§4.1) | | | | 220 MiB (max of 9) | Without the slot, 9:16 with an upload at once reached 240 MiB |
| 2026-12-14 | 0.3.0-rc.1 (`fix/review-rest` at 682e191) | `dev` | 1: `GET /` cached (§4.2) | 67,821 | 0.94 ms | 1.65 ms | 48 MiB | native release build, no Caddy or TLS, `oha` on the same machine |
| 2026-12-14 | same | `dev` | 2: `GET /posts/{slug}` cached, 1,000 slugs (§4.2) | 57,540 | 1.05 ms | 2.76 ms | 33 MiB | same |
| 2026-12-14 | same | `dev` | 3: each post's first, uncached request, one at a time (§4.2) | | 0.53 ms | 0.70 ms | 62 MiB | 999 requests on one connection |
| 2026-12-14 | same | `dev` | 4: `GET /search?q=hiệu năng`, matching all 1,000 posts (§4.2) | 1,482 | 41 ms | 73 ms | | the worst case: every post matches |

### 4.1 Image variants memory check

The media job decodes one image at a time under a 40 MP cap and a budget of pixels, 180 MiB by default (`MEDIA_DECODE_BUDGET_MIB`; [decision 65](decisions.md)); this check shows that making the variants of the largest images it accepts keeps the app under the 256 MiB memory limit the Docker deployment uses.

**Method.** `sh scripts/bench-variants.sh --image featherpost:bench [--case CASE]` after `docker build -t featherpost:bench .`. The script writes the test picture with `cargo run --release --example bench_image` (the 40 MP ones are 7744 x 5164, 39.99 MP: a JPEG of 10.7 MiB and a lossy WebP of 8.3 MiB, both a gradient with a fine texture; RGBA PNGs are smooth gradients), starts the image with `--memory 256m --memory-swap 256m` on an empty named volume, creates the administrator with `fpost create-admin`, signs in, uploads the JPEG with `POST /api/v1/media`, and polls `GET /api/v1/media` until the item's `thumb_url` is the 640 px variant (all three variants written). It then reads `VmHWM` (peak resident set) of the `fpost` process from `/proc` through a sidecar container in its PID namespace, the container cgroup's `memory.peak`, and the highest `docker stats` sample, and fails if the container was killed for memory or the peak reaches 256 MiB. Cases: `jpeg` (the default); `webp`; `png-rgba`, a 40 MP 8-bit RGBA PNG, which must get no variants; `jpeg-portrait`, the 40 MP JPEG with Exif orientation 6 (shown portrait, as phones store a portrait photo); `jpeg-portrait-stored`, a 40 MP JPEG stored 5164 x 7744; `jpeg-916`, a 40 MP 9:16 JPEG stored 4743 x 8433 (10.8 MiB); `png-rgba-max`, the largest 3:2 RGBA PNG the default 180 MiB budget admits (7287 x 4858, 35.4 MP; 7188 x 4792 under the 176 MiB of build F, 6792 x 4528 under the 160 MiB of build E); `concurrent`, the 40 MP JPEG (or `--file`) and a 2800 x 2400 PNG of random pixels (19.2 MiB, near the 20 MiB upload limit) sent at once, so the second upload is read, checked and cleaned while the worker decodes the first (the script checks that the first was still being processed when the second was stored).

**Runs (2026-12-11).** `dev`: Apple M1, Docker 29.5.2 in a Colima VM (aarch64, 2 CPUs, 2 GiB), so a `linux/arm64` image built from this repository. Nine runs each, peak RSS (VmHWM) in MiB:

| Build | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | Worst |
|-------|--:|--:|--:|--:|--:|--:|--:|--:|--:|------:|
| A: M11 as first built (commit 80e75fb plus the docs) | 222 | 243 | 222 | 205 | 223 | 218 | 204 | 205 | 219 | 243 |
| B: A plus `MALLOC_ARENA_MAX=2` in the image | 203 | 201 | 199 | 207 | 200 | 200 | 199 | 201 | 200 | 207 |
| C: B plus `malloc_trim(0)` before and after the decode (shipped) | 198 | 199 | 199 | 199 | 199 | 199 | 199 | 199 | 199 | 199 |

Build A left only 13 MiB under the limit in its worst run, and the same image gave peaks 39 MiB apart. The spread came from glibc's per-thread malloc arenas: the upload and the media job run on different blocking threads, and each arena keeps freed memory for itself. Two changes fixed it. The Dockerfile now sets `MALLOC_ARENA_MAX=2` (build B). The media job also calls `malloc_trim(0)` right before and right after `variants::make`, on Linux with glibc only (build C), so memory freed by earlier work goes back to the system before the decode peak. With both, the peak is steady at 198 to 199 MiB, which leaves 57 MiB for requests and the page cache. The cgroup's `memory.peak` was within 1 to 2 MiB of VmHWM in every run. `docker stats` samples (about one a second) peaked at 64 to 89 MiB in build A: they miss the short decode peak and are not used. Idle RSS before the upload was 14 MiB. The container was never killed for memory, and the variants took about 2 to 3 seconds.

**Limits.** One machine, `arm64` only (an `amd64` VPS may differ by the allocator's behaviour); the picture is synthetic, not a camera file (no Exif, a smooth gradient: the decoded size, which drives the peak, is the same for any 40 MP RGB JPEG); one upload at a time with no page traffic, so the margin under 256 MiB (57 MiB) is what is left for requests and the page cache while a large image is processed. A binary run outside the image does not get `MALLOC_ARENA_MAX=2` unless it is set by hand, and musl or other allocators skip `malloc_trim`.

**Other inputs and a concurrent upload (2026-12-11, `dev`, same setup).** The 40 MP JPEG was the only input measured above. Measuring the other inputs the budget then admitted showed two problems. Build D is C with a budget of 160 MiB of pixels counted by `variants::work_peak` (the decoded picture, its 8-bit copy, the resizer's intermediate and the largest variant, instead of the decoded picture and its copy against 192 MiB) and the alpha premultiplied in place (the resizer otherwise copies the whole picture to premultiply it). Build E also resizes every size first, each from the next larger one, and lets the full picture and the resizer's buffers go before anything is encoded: libwebp needs tens of MiB of its own to encode an alpha plane. Peak RSS (VmHWM) in MiB, cgroup `memory.peak` in brackets:

| Case | Build | 1 | 2 | 3 | Worst |
|------|-------|--:|--:|--:|------:|
| 40 MP JPEG | C | 209 (208) | | | 209 |
| 40 MP RGBA PNG | C | killed for memory | | | killed |
| 40 MP lossy WebP | C | 213 (210) | | | 213 |
| 40 MP JPEG | D | 199 (198) | 199 (198) | 199 (198) | 199 |
| 30.75 MP RGBA PNG (largest admitted) | D | 256 (246) | 256 (246) | 255 (245) | 256 |
| 40 MP lossy WebP | D | 214 (212) | 214 (211) | 215 (212) | 215 |
| 40 MP JPEG | E | 189 (189) | 182 (181) | 182 (181) | 189 |
| 40 MP RGBA PNG: refused, no variants | E | 36 (29) | 35 (28) | 40 (33) | 40 |
| 30.75 MP RGBA PNG (largest admitted) | E | 179 (170) | 179 (170) | 189 (179) | 189 |
| 40 MP lossy WebP | E | 213 (210) | 217 (214) | 214 (211) | 217 |
| 40 MP JPEG + 19.2 MiB PNG upload at once | E | 222 (240) | 223 (256) | 202 (242) | 223 |

Build C let a 40 MP RGBA PNG through (its decoded picture and copy fit 192 MiB) and the container was killed. In build D the largest RGBA PNG the new budget admits peaked at 255 to 256 MiB (two of three runs failed the check): the 160 MiB of pixels were still held while libwebp encoded the alpha plane. In build E every case stays at or under 223 MiB of RSS, at least 33 MiB under the limit; a 40 MP RGBA PNG gets `too_many_pixels` before anything is decoded, and its original is served. WebP is the highest single image (the decoder keeps its YUV planes while converting to RGB). A 19 MiB upload during a 40 MP decode adds up to 34 MiB (the upload is read once and its cleaned copy made; see `media::read_image_file`). In that case the cgroup's `memory.peak` reached 240 to 256 MiB: it counts the page cache of the files just written (the request body, the staged copy and the stored file), which the kernel reclaims under the limit; the container was never killed. Variants took 1 to 3 seconds in every case.

Build E's 160 MiB refused portrait 40 MP photos, which build C accepted: a portrait picture's 1920 px wide variant is 2879 px high, so the resizer's intermediate (the picture scaled in one direction; both orders need about the same) and the variant are larger, 173 MiB of pixels in all against 150 MiB in landscape. Build F (shipped) raises the budget to 176 MiB: every 40 MP RGB photo in the usual shapes fits (landscape, portrait or turned by Exif, up to 9:16; a taller 40 MP picture such as 1:2 gets no variants), while a 40 MP RGBA picture (200 MiB) is still refused. Build F, peak RSS (VmHWM) in MiB, cgroup `memory.peak` in brackets:

| Case | 1 | 2 | 3 | Worst |
|------|--:|--:|--:|------:|
| 40 MP JPEG, Exif orientation 6 | 202 (202) | 201 (201) | 201 (200) | 202 |
| 40 MP JPEG stored portrait (5164 x 7744) | 212 (211) | 202 (201) | 201 (200) | 212 |
| 34.4 MP RGBA PNG (largest admitted, 7188 x 4792) | 195 (186) | 195 (186) | 196 (186) | 196 |
| 40 MP RGBA PNG: refused, no variants | 35 (28) | 35 (28) | 35 (28) | 35 |
| 40 MP portrait JPEG + 19.2 MiB PNG upload at once | 217 (249) | 217 (256) | 216 (255) | 217 |
| 40 MP JPEG (landscape, one check run) | 189 (188) | | | 189 |

Every case stays at or under 217 MiB of RSS. The landscape JPEG, the WebP and the concurrent landscape case run the same code as in build E (only the limit moved), so their build E numbers stand; the WebP, at 217 MiB, remains the highest single image. As before, the cgroup's `memory.peak` in the concurrent case counts reclaimable page cache.

**9:16 photos and the image work slot (builds G0 and G, 2026-12-11, `dev`, same setup).** Build F's 176 MiB still refused a 40 MP 9:16 photo (4743 x 8433: 179.5 MiB of pixels while its variants are made, its 1920 px wide variant being 3414 px high). Build G0 raises the default budget to 180 MiB and makes it a setting, `MEDIA_DECODE_BUDGET_MIB` (64 to 4096; the `image::Limits` cap follows at the budget plus 16 MiB, 196 MiB by default; the 40 MP cap does not move). A 1:2 picture (4472 x 8944, 184.7 MiB) and a 40 MP RGBA one (199.8 MiB) are still refused at the default. The 9:16 photo alone peaked at 208 MiB, but with a 19 MiB upload stored during its decode it reached 240 MiB, and the stored-portrait concurrent case, unchanged code, once reached 236 MiB (216 and 217 in the other runs): too close to the limit. Build G adds an app-wide image work slot (`services::staging`, a semaphore of one): storing an image (read into memory, metadata removed, written) and the media job's work on one (cleaning, then decode, resize and encode) never run at the same time; the later one waits, an upload for at most 30 s. An upload's body is still read to disk while a decode runs; only its store waits, so the upload's answer comes a few seconds later. Peak RSS (VmHWM) in MiB, cgroup `memory.peak` in brackets:

| Case | Build | 1 | 2 | 3 | Worst |
|------|-------|--:|--:|--:|------:|
| 40 MP 9:16 JPEG (4743 x 8433) | G0 | 208 (208) | 208 (207) | 208 (207) | 208 |
| 40 MP JPEG stored portrait (5164 x 7744) | G0 | 201 (200) | | | 201 |
| 40 MP portrait JPEG + 19.2 MiB PNG upload at once | G0 | 236 (253) | 216 (255) | 217 (256) | 236 |
| 40 MP 9:16 JPEG + 19.2 MiB PNG upload at once | G0 | 240 (256) | 231 (256) | | 240 |
| 40 MP 9:16 JPEG (4743 x 8433) | G | 208 (207) | | | 208 |
| 40 MP portrait JPEG + 19.2 MiB PNG upload at once | G | 204 (223) | 202 (222) | 203 (222) | 204 |
| 40 MP 9:16 JPEG + 19.2 MiB PNG upload at once | G | 210 (229) | 210 (229) | 220 (238) | 220 |
| 35.4 MP RGBA PNG (largest admitted at 180 MiB, 7287 x 4858) | G1 | 199 (190) | | | 199 |
| 40 MP 9:16 JPEG + 19.2 MiB PNG upload at once (check run) | G1 | 219 (236) | | | 219 |

Build G1 (shipped) is G with the import analysis under the slot too (it reads and cleans each image to check it), waits served in order (a request's blocking wait queues on the semaphore with the job's), the job reading the file only once it holds the slot, and a busy answer after 30 s. With the slot every case stays at or under 220 MiB of RSS, 36 MiB under the limit, and the cgroup's `memory.peak` no longer reaches the limit in the concurrent cases. The variants took 2 to 3 seconds in every run. A budget above the default is for a larger container: about 300 MiB suits a 512 MiB one (a 40 MP RGBA picture then fits); it was not measured here.

### 4.2 Binary size with the app fonts

The font catalog (`render::fonts`) embeds 93 woff2 files (ten families, three subsets each; 1.80 MB with the licence texts) in the binary. `cargo build --release --locked`, `fpost`, `arm64`, same toolchain (2026-12-11):

| Build | `fpost` size |
|-------|-------------:|
| Before the catalog (`main`) | 17,535,728 bytes (16.7 MiB) |
| With the catalog, nothing serving it yet | 17,535,760 bytes (+32 bytes) |
| With the catalog, every file referenced (measured with a temporary call to `catalog_version()`), the default theme still shipping its own fonts | 19,104,400 bytes (18.2 MiB), +1.57 MB |
| End of milestone M12 (catalog served, the default theme's own 670,592 bytes of fonts removed) | 18,626,752 bytes (17.8 MiB), +1,091,024 bytes |

The linker drops font files that no code reads, so the middle row understates the cost. The +1.57 MB of the third row predates removing the default theme's own fonts; the last row is the net growth, +1.09 MB (about 6 %), measured as `cargo build --release --locked` of the merge-base with `main` (with `web/dist` built) against the branch head. Reading those bytes does not add resident memory until a file is requested.

### 4.3 Binary size with the alert senders

Email and Telegram alerts add `lettre` 0.11 (builder, SMTP, tokio, rustls with the ring provider and webpki roots; no pool, no hostname lookup) and `ureq` 3 (rustls without its default aws-lc provider, given ring instead, webpki roots; no gzip), plus `rustls` and `percent-encoding` named directly (`url` was already built for ammonia). No OpenSSL, native-tls or aws-lc is linked (`cargo tree -i openssl-sys` finds nothing). `cargo build --release --locked`, `fpost`, `arm64`, same toolchain (2026-12-11):

| Build | `fpost` size |
|-------|-------------:|
| Before the senders (storage monitor and notification centre built) | 18,827,328 bytes (18.0 MiB) |
| With email and Telegram delivery (`jobs::notify`) | 20,818,016 bytes (19.9 MiB), +1,990,688 bytes |

The growth, about +1.99 MB (+10.6 %), is mostly rustls, ring and the webpki root store, shared by both senders and by the update check that follows. It is under the 3 MB budget set for the milestone.

## 5. Comparison (planned)

Same hardware and dataset size for Ghost (official Docker image + MySQL 8) and WordPress (official image + MariaDB + a page-cache plugin), using their default production setup. Methodology and configuration files are published so others can reproduce the numbers.

### 4.2 The app alone on a laptop (2026-12-14)

A first look at the request path, not the design target: the app ran natively (no Docker, no Caddy, no TLS) and the load generator ran on the same machine, so the req/s figures are an upper bound for this laptop and say nothing about `vps-1c4g`.

- **Machine:** Apple M1, 8 cores, 16 GB, macOS; release build of 0.3.0-rc.1 at commit 682e191 (`cargo build --release`).
- **Data:** `cargo run --release --example bench_seed -- <DATA_DIR>`: 1,000 published posts of 3 to 60 paragraphs (about 200 to 3,600 words, a heading every five paragraphs), 1 to 3 of 50 tags each; no images or HTML posts. The database is 50 MB.
- **Server:** `DATA_DIR=<DATA_DIR> DEPLOY_MODE=local BIND_ADDR=127.0.0.1:3990 RUST_LOG=warn fpost serve`.
- **Startup:** from spawning `fpost serve` to the first `200` from `/healthz`, polled every 5 ms: 659, 30 and 30 ms (the first on a cold file cache).
- **Uncached render:** each post requested once, in turn, on one keep-alive connection, right after start (so none was in the page cache): p50 0.53 ms, p90 0.58 ms, p99 0.70 ms, max 3.1 ms, the HTTP round trip included.
- **Cached pages:** `oha -c 64`, 30 s warm-up then 60 s measured; `GET /` and `GET /posts/bai-mau-{1..1000}` (`--urls-from-file`, every slug in turn). All answers `200`.
- **Search:** `oha -c 64`, 10 s warm-up then 60 s, a query every post matches; one such request alone takes about 6 ms.
- **Memory:** `ps -o rss` of `fpost` every second: 35 MiB idle after start, 62 MiB right after the first render of every post (the page cache holding them), 48 MiB at most under the cached loads.

Still to do for the targets: the same scenarios on `vps-1c4g` with the load generator on another machine and Caddy with TLS in front (§3), the full Docker stack's memory, and the amd64 image size from the release build.
