# Decision log

Short records of significant decisions. Add new entries at the bottom; do not rewrite old ones. If a decision is reversed, add a new entry that supersedes it.

| # | Date | Decision | Why | Alternatives considered |
|---|------|----------|-----|-------------------------|
| 1 | 2026-12-08 | Build from scratch in **Rust** (axum on tokio) | Smallest footprint on 1 vCPU / 4 GB; single static binary; full control | Ghost/WordPress (heavier, workarounds for HTML posts), Next.js + Payload (build and runtime too heavy), PocketBase (good, but less control) |
| 2 | 2026-12-08 | **SQLite** (WAL) as the only database | No extra service, near-zero RAM, plenty for a blog | PostgreSQL, MySQL |
| 3 | 2026-12-08 | **Caddy** as reverse proxy | Automatic HTTPS, simple config, efficient static files | Nginx, Traefik |
| 4 | 2026-12-08 | Ship as a **Docker image built in CI**; servers only pull | Compiling Rust needs 1–2 GB RAM and minutes of CPU | Building on the server |
| 5 | 2026-12-08 | **Three origins** (`blog.`, `admin.`, `pages.`) in `split` mode | Untrusted HTML posts and theme JS cannot reach admin sessions | Single origin with path prefixes |
| 6 | 2026-12-08 | Support **`split`, `single` and `local`** modes from v0.1 | Self-hosters may have only one hostname or test locally | `split` only |
| 7 | 2026-12-08 | Rich text with **TipTap** (MIT parts only), stored as JSON and rendered server-side | Structured content, allow-list rendering, extensible nodes | Lexical, Editor.js, Quill, Milkdown; CKEditor/TinyMCE rejected (GPL) |
| 8 | 2026-12-08 | Phase 1 accepts only editor content, `.md` and `.html` (single files or folders/zip) | Keep scope small; heavy conversions do not fit the hardware | PDF/DOCX support now |
| 9 | 2026-12-08 | Themes as zip packages with `theme.toml` and **minijinja** templates; options, skins, full themes | Runtime switching without rebuild; sandboxed templates | Askama (compile-time, cannot hot-swap), Handlebars |
| 10 | 2026-12-08 | Optional **Google sign-in** (OIDC + PKCE), restricted to pre-approved users; password login kept as a fallback | Convenience and MFA via Google without open registration | Password only |
| 11 | 2026-12-08 | Content is **never auto-deleted**; storage alerts at 80/90/95 % | Posts must be kept permanently | Automatic retention policies |
| 12 | 2026-12-08 | Open source under **MIT OR Apache-2.0**; contributors use **DCO** | Maximum adoption; Rust ecosystem convention | AGPL-3.0 core |
| 13 | 2026-12-08 | Project name **Featherpost**; GitHub organization `featherpost` from the start | Name available on GitHub and crates.io; org keeps `ghcr.io` image paths stable | Nine other candidates |
| 14 | 2026-12-08 | Community **theme store** as a Git registry publishing a signed index to GitHub Pages | No server cost; review through pull requests; hash-pinned releases | Hosted marketplace |
| 15 | 2026-12-08 | English-first documentation with `README.vi.md` | Global audience while keeping Vietnamese readers | Vietnamese-first |
| 16 | 2026-12-08 | Pin **Rust 1.100** (`rust-toolchain.toml`, `rust-version`, Dockerfile tag) | Same compiler locally, in CI and in Docker | Floating `stable` |
| 17 | 2026-12-08 | In `split` mode, HTML posts are served from the **`pages.` subdomain** of the blog's domain | Separate origin without buying a second domain; one extra DNS record | A separate registrable domain; `single` mode only |
| 18 | 2026-12-08 | v0.1 has **one administrator**; multiple authors and roles in v0.4 | Ship v0.1 sooner | Roles from v0.1 |
| 19 | 2026-12-08 | Default upload limits: **image 20 MB, zip 100 MB, 2,000 files per zip**; editable in Settings | Fits a small VPS while allowing real-world bundles | Looser (50 MB / 500 MB) or stricter (10 MB / 50 MB) |
| 20 | 2026-12-08 | Video is **embed-only** (YouTube, Vimeo); no self-hosted video | Video would fill the disk and saturate VPS bandwidth | Short MP4 uploads |
| 21 | 2026-12-08 | Alert channels: **in-admin, email (SMTP) and Telegram**; generic webhooks later | The two channels the maintainer uses | Discord/Slack webhooks in v0.3 |
| 22 | 2026-12-08 | Off-site backup through a **storage adapter** (any S3-compatible endpoint, or local only); the default provider in the install guide is decided later | Keep self-hosters free to choose; avoid lock-in | Hard-code Cloudflare R2 |
| 23 | 2026-12-08 | **No comments** in phase 1 | Avoid spam handling and moderation work | giscus embed; built-in comments |
| 24 | 2026-12-08 | Search with **SQLite FTS5** (`remove_diacritics 2`) | Enough for thousands of posts at no extra RAM | Tantivy |
| 25 | 2026-12-08 | Admin UI in **English and Vietnamese from v0.1** (i18n layer from the start) | Retrofitting i18n is more expensive; the maintainer works in Vietnamese | English first, Vietnamese in v0.4 |
| 26 | 2026-12-09 | Alert senders are **configured at install time** through environment variables (`SMTP_URL`, `SMTP_FROM`, `TELEGRAM_BOT_TOKEN`). In Settings the admin only enters recipients: email addresses, and a Telegram chat ID plus an optional thread ID for forum topics | Keeps secrets out of the database and the admin UI; no dependency on a service run by the project | A shared relay and bot run by the project (operating cost, every instance's alerts pass through it); full SMTP and bot settings in the admin |
| 27 | 2026-12-09 | Admin **colour mode** (light, dark, follow the system; default: follow the system) is **stored per account** on the server | The same choice on every device the admin signs in from; the page renders in the right mode from the first byte, with no flash | Per browser in `localStorage` |
| 28 | 2026-12-09 | **JSON endpoints are versioned by path** (`/api/v{N}/…`, major version only; code in `src/web/api/v{N}/`); HTML pages, feeds and form posts are not versioned | Admin JavaScript, future integrations and third-party tools need stable contracts that can change without breaking older clients; one folder per version makes removal mechanical | Header or media-type versioning (`Accept: …;version=2`, harder to test and cache); no versioning before 1.0 |
| 29 | 2026-12-09 | **UML diagrams in Mermaid** under `docs/uml/` (use case, class/ER, state, component, sequence, activity, deployment), updated in the same PR as the code | Rendered by GitHub, reviewable in diffs, no extra tool or binary files; one standard set of diagrams for every phase from requirements to deployment | PlantUML (not rendered by GitHub), draw.io/PNG exports (cannot be diffed or reviewed) |
| 30 | 2026-12-09 | Every change goes through a PR; **squash merge only**; merge when **CI is green**, no required review while there is one maintainer | Linear history with one Conventional Commit per change; review rules are added when there are more maintainers | Rebase or merge commits; required reviews from the start |
