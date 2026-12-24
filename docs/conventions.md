# Conventions

## 1. Rust

**Tooling.** Toolchain pinned in `rust-toolchain.toml`. `cargo fmt` (default style), clippy and the tests must pass for every crate of the workspace: `cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked` (plain `cargo test` or `cargo clippy` covers only the root package).

**Style**
- Edition 2024. Where modules and files go: see [§2 Code organization](#2-code-organization).
- Names: types `UpperCamelCase`, functions and modules `snake_case`, constants `SCREAMING_SNAKE_CASE`. Prefer full words (`revision`, not `rev`).
- Keep functions small and side effects obvious; pass `&AppState` parts explicitly rather than reaching for globals.
- Public items get a one-line `///` doc comment saying what they are for. Comments explain *why*, not *what*.

**Errors**
- `anyhow::Result` in `main`, startup and CLI code; add context with `.context("…")`.
- Typed errors (`thiserror`) at the service boundary: what a handler or job calls returns `ServiceError` or the area's own error (`BackupError`, `LibraryError`, …); handlers convert them to responses. Helpers inside a service, and functions only jobs and the CLI call, may return `anyhow::Result` with context; it reaches the boundary as an internal error. Users never see internal error text.
- No `unwrap()`/`expect()` outside tests and provably infallible cases (state the reason in a comment).
- Never ignore a `Result` silently; if dropping it is intended, write `let _ = …;` with a comment.

**Async**
- No blocking I/O or CPU-heavy work on async threads: use `spawn_blocking`.
- Do not hold a database transaction across unrelated `.await`s.

**Security**
- Escape all text placed in HTML (templates auto-escape; manual HTML uses `render::xml::escape_text` and `escape_attr`).
- Never log secrets, tokens, passwords, cookies or full request bodies.
- Validate input at the edge; enforce permissions in services.
- Full rules, threat model and review checklist: [security.md](security.md).

**Dependencies**
- Dependencies must be permissively licensed (`deny.toml` is enforced in CI); Featherpost itself is `AGPL-3.0-only`.
- Prefer well-maintained crates; justify each new dependency in the PR description.

## 2. Code organization

The current and planned module tree is in [architecture.md §2](architecture.md#2-code-layout); this section gives the rules for placing new code.

### 2.1 Repository layout

Each top-level directory has one job. Do not add a new top-level directory without updating this table.

| Directory | Contents |
|-----------|----------|
| `src/` | the server crate (`featherpost`), the root package of the Cargo workspace |
| `crates/` | the other workspace crates: `fp-theme` (the theme library) and `fp-theme-kit` (the `fpost-theme` binary, with the starter theme in `starter/`); each has its own `README.md` and `CHANGELOG.md` |
| `migrations/` | numbered SQL migrations, embedded at compile time |
| `tests/` | integration tests; shared helpers in `tests/common/`; sample inputs in `tests/fixtures/<area>/` |
| `templates/admin/` | admin minijinja templates and string catalogs (`locales/en.toml`, `locales/vi.toml`, same keys), embedded in the binary |
| `assets/admin/` | static admin files (CSS, fonts with their licence), embedded in the binary and served under `/admin/assets/` |
| `themes/<name>/` | built-in themes, laid out exactly like an uploaded theme zip: `theme.toml`, `templates/`, `assets/` |
| `web/` | admin JavaScript sources in `web/src/`; esbuild writes to `web/dist/`, which is not committed; `build.rs` embeds the result, or a stub that says the bundle is missing |
| `assets/fonts/`, `assets/pages/` | the blog's font catalog (with licences and checksums) and the scripts added to served HTML posts, embedded in the binary |
| `examples/` | developer programs: the upgrade fixture, benchmark data and pictures |
| `scripts/` | shell scripts: fetch the fonts, Docker smoke test, memory check, which checks a PR needs |
| `deploy/` | Compose files, Caddyfiles, `.env.example` |
| `docs/` | engineering documentation |

### 2.2 Layers in `src/`

`src/` is organised **by layer first, then by domain**. Each layer is a directory; each domain (posts, media, tags, themes, …) is a file inside it.

| Module | Role | May use |
|--------|------|---------|
| `main.rs`, `lib.rs`, `app.rs`, `config/`, `db.rs`, `error.rs` | entry point, wiring, shared state, configuration | everything |
| `cli/` (binary only: declared by `main.rs`, not by `lib.rs`) | the larger `fpost` subcommands (`serve`, `restore`, `create-admin`) and the log setup | the whole library as `featherpost::…`, like `main.rs`; never `main.rs` itself |
| `web/` | HTTP: routes, handlers, extractors, middleware | `services`, `render`, `security`, and `app`, `config`, `error`, `page_cache` |
| `jobs/` | background tasks | `services`, and `db`, `page_cache` |
| `services/` (the importer included: `services::import`) | business rules, transactions, permission checks, audit | `repo`, `render`, `security`, and `db` (the `Db` handle), `config` |
| `repo/` | SQL, one file per aggregate | `db` |
| `render/`, `security/` | self-contained building blocks (HTML rendering, crypto and permissions); `notify/` (webhooks) is planned | external crates and, for `render`, `fp-theme` |
| `fp-theme` (crate) | the theme core: themes, rendering and samples, safe zip reading, the upload check, CSPs, folder walk, pack, check report; below `render` | nothing of the server. Its dependencies are on an allowlist (`crates/fp-theme/tests/deps.rs`): `bytes`, `jiff`, `minijinja`, `serde`, `serde_json`, `sha2`, `thiserror`, `toml`, `tracing`, `unicode-normalization`, `zip`; dev: `tempfile`. `tracing` is a logging facade with no runtime; never axum, tower, http, sqlx, tokio, ammonia, clap or anyhow |

Rules:
- These rules are checked by `tests/layers.rs` (imports per layer, HTTP types only in `web/` and the wiring around it: `app.rs`, `error.rs`, `healthcheck.rs`, `main.rs`, `cli/`; SQL only in `repo/`; `fp_theme` may be named by `render`, `services`, `web`, `app.rs`, `error.rs` and `main.rs`, not by `repo`, `security`, `db.rs`, `jobs` or `page_cache`); a new layer gets a row there too. Types a handler needs from `repo` are re-exported by the service (`services::users::User`).
- **Dependencies point down the table only.** `repo` never imports `services`; `services` never import `web` or `jobs`. Services may call each other, but modules must not form cycles.
- **Only `web/` knows about HTTP.** axum types (`StatusCode`, extractors, `Response`) stay in `web/`; services take and return plain Rust types and typed errors.
- **Only `repo/` contains SQL.**
- **Same domain, same file name in every layer**, as a plural noun matching the table name: `web/admin/posts.rs` → `services/posts/` → `repo/posts.rs` (a file or, once split, a directory of the same name; a file two levels down cannot become a directory, so `repo/posts.rs` splits into siblings named after it, `post_lists.rs` and `post_search.rs`, which it re-exports so every query stays `repo::posts::…`). A service that spans several tables under one name keeps it (`services/accounts/` covers members, invites and reset links over `users` and `account_links`); its repo files stay one per table.
- **No grab-bag modules** (`utils.rs`, `helpers.rs`, `common.rs`, `misc.rs`). Put a helper in the module that owns the concept (`render::xml::escape_text`) or give it a named module (`slug.rs`).

### 2.3 Files and directories

- Start with one file, `foo.rs`. Turn it into a directory `foo/` when it passes about **400 lines (tests excluded)** or holds two clearly separate concerns.
- A directory module uses `foo/mod.rs` (not `foo.rs` next to `foo/`). `mod.rs` contains only `mod` declarations, `pub use` re-exports, the `routes()` function for route modules, and small items shared by its submodules. No handlers or business logic.
- Nest at most two levels below `src/` (`src/web/admin/posts.rs`). Needing a third level means the module should be split differently. The only exception is `src/web/api/v{N}/`.
- Order inside a file: module docs, `use`, public items, private helpers, `#[cfg(test)] mod tests` last.

### 2.4 The `web/` module

```
web/
├── mod.rs          module list
├── health.rs       GET /healthz
├── cookies.rs      session and CSRF cookie names and attributes per deploy mode
├── extract.rs      custom extractors (CurrentUser, CsrfToken, CsrfForm, PeerAddr)
├── upload.rs       upload extractors (CsrfUpload, upload kinds); upload_file.rs streams to disk; temp_upload.rs a file kept only for its handler
├── middleware.rs   tower layers (same-origin check, session requirement, no-store)
├── public/         mod.rs (routes), posts.rs, tags.rs, search.rs, feeds.rs, cache.rs, …
├── admin/          mod.rs (routes), auth.rs (sign-in, sign-out), setup.rs (first run), settings.rs,
│                   dashboard.rs, more.rs, assets.rs, posts.rs (+ post_editor.rs, post_html.rs, …),
│                   media.rs (+ media_library.rs), themes.rs (+ themes_section.rs), storage.rs, …
└── api/            mod.rs (merges every served version, shared layers)
    ├── v1/         mod.rs (routes, error type), posts.rs, media.rs
    └── v2/         only when a breaking change is needed
```

- Split by site (`public`, `admin`) first, then by resource. Admin resources follow the admin navigation, one file per section.
- Every route module exposes `pub(crate) fn routes() -> Router<AppState>`; its parent merges them. A path is written in exactly one place.
- Handler names are `<verb>_<resource>`: `list_posts`, `show_post`, `new_post`, `create_post`, `edit_post`, `update_post`, `delete_post`. In a file that serves one resource (`themes.rs`, `members.rs`, …) the verb alone is enough (`show`, `upload`, `activate`, `lock`), since the module names the resource.

**Versioned JSON API** (contract in [api.md §6](api.md#6-json-api-versioned)):
- All JSON endpoints live in `web/api/v{N}/`, never in `web/admin/` or `web/public/`. The folder name is the path prefix: `web/api/v1/posts.rs` serves `/api/v1/posts…`.
- Request and response types (`…Request`, `…Response`, with `serde`) are defined in the version's resource file and are never shared between versions.
- Each version owns its error shape: its `mod.rs` defines the error type and the answer the shared layers in `web/api/mod.rs` give for a refused same-origin check (`v1::same_origin_rejected`). Services stay version-agnostic: a handler maps its DTOs to service types.
- A new version is a new folder. It contains only the resources that changed; unchanged resources are re-used from the previous version with `pub(crate) use super::super::v1::tags;` in its `mod.rs`.
- Removing a version deletes its folder and its line in `web/api/mod.rs`; services do not change.
- Each version has its own integration test file: `tests/api.rs` (with `tests/api_media.rs` for media) for v1; a later version gets its own file.

### 2.5 Visibility

- Private by default, `pub(crate)` for use elsewhere in the crate, `pub` only for what `main.rs` and integration tests need through `lib.rs`.
- `lib.rs` only declares modules; it holds no logic.

### 2.6 Tests and fixtures

- Unit tests stay in the file they test (`#[cfg(test)] mod tests`).
- One integration test file per area: `tests/http.rs`, `tests/import.rs`, `tests/themes.rs`, …
- Shared helpers go in `tests/common/mod.rs`, not `tests/common.rs` (Cargo would build that as a separate test binary).
- Fixtures go in `tests/fixtures/<area>/` and stay small; generate large or binary inputs inside the test.

### 2.7 Adding a feature

Example: tags.

1. `migrations/000N_add_tags.sql`
2. `src/repo/tags.rs`: queries
3. `src/services/tags.rs`: rules, permissions, transactions
4. `src/web/admin/tags.rs` and `src/web/public/tags.rs`, registered in each parent's `routes()`
5. Templates under `templates/admin/` and the default theme
6. Unit tests in each file, an HTTP test in `tests/`
7. A new top-level module or directory also updates [architecture.md §2](architecture.md#2-code-layout) and §2.1 above.

## 3. SQL

- One migration per logical change, `NNNN_description.sql`; never edit a released migration.
- Follow the naming rules in [database.md §3](database.md#3-naming-and-style-rules).
- Always use bind parameters; never format values into SQL strings.
- Queries for public content filter `deleted_at IS NULL` and `status = 'published'`.

## 4. Frontend (admin JavaScript, templates)

- Admin pages are server-rendered, with small plain JavaScript modules for interactions; TipTap for the editor. No SPA framework.
- Sources in `web/src/`, bundled with esbuild in CI/Docker; the runtime image has no Node.
- Build the bundle before `cargo build` when you work on the editor: `npm --prefix web ci && npm --prefix web run build` (Node 24). `cargo build` and `cargo test` work without Node: `build.rs` then embeds a stub and prints a `cargo:warning`. JavaScript checks: `npm --prefix web run licenses` and `npm --prefix web test`.
- Only MIT/permissively licensed packages; no TipTap Pro packages. The bundle is part of the server (`AGPL-3.0-only`).
- Templates (minijinja): auto-escaping on, no inline `<script>` on public pages (CSP `script-src 'none'`).
- Text in the admin UI goes through the i18n layer (English and Vietnamese).

## 5. Testing

- Unit tests next to the code (`#[cfg(test)] mod tests`); HTTP integration tests in `tests/` using `tower::ServiceExt::oneshot` with a temporary data directory.
- Every bug fix comes with a test that fails without the fix.
- Tests must not depend on network access, wall-clock timing or test order.

## 6. Git workflow

**Branches**
- `main` is always releasable and protected: changes arrive only through pull requests ([§6.1](#61-pull-request-flow)).
- Work in short-lived branches: `feat/<topic>`, `fix/<topic>`, `docs/<topic>`, `chore/<topic>`, `refactor/<topic>`.

**Commits** follow [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<optional scope>): <summary in imperative mood, ≤ 72 chars>

<body: what and why, wrapped at 72>

Signed-off-by: Name <email>
```

| Type | Use for |
|------|---------|
| `feat` | user-visible feature |
| `fix` | bug fix |
| `docs` | documentation only |
| `refactor` | code change without behaviour change |
| `perf` | performance |
| `test` | tests only |
| `build` / `ci` | Dockerfile, dependencies, workflows |
| `chore` | maintenance |

Breaking changes: `feat!:` or a `BREAKING CHANGE:` footer. Scopes name the area changed, usually a module or a part of the admin: `admin`, `public`, `api`, `db`, `theme`, `themes`, `pages`, `import`, `media`, `auth`, `sessions`, `invites`, `google`, `roles`, `storage`, `backup`, `restore`, `notices`, `jobs`, `maintenance`, `uploads`, `cache`, `config`, `deploy`, `cli`, `deps`.

Every commit is signed off (`git commit -s`) under the [DCO](https://developercertificate.org/).

**Never commit**: secrets, `.env` files, databases (`*.db`), the `data/` directory, build output, personal notes, local-only files listed in `.gitignore`.

### 6.1 Pull request flow

Every change reaches `main` through a pull request; nobody pushes to `main` directly. The lifecycle is drawn in [uml/states.md §6](uml/states.md#6-pull-request).

- **Keep it focused**: one PR, one purpose. Small PRs are preferred; there is no hard size limit.
- **Title** = a Conventional Commit line (`feat(admin): add tag management`). PRs are squash-merged and the title becomes the commit summary on `main`.
- **Description** follows the PR template: what and why, the linked issue, how it was tested, and the checklists.
- **Draft** while work is in progress; **ready** when it is done.
- **Merge condition**: "CI result" is green; `main` requires it. A review is not required for now; the author may merge their own PR. The CI workflow starts on every PR, looks at what changed (`scripts/ci-changes.sh`) and runs the checks only where they matter, and not again on `main` after the merge:
  - **Rust checks** (fmt, clippy, tests, cargo-deny): every PR except docs-only and editor-only changes (`web/schema.json` and `web/src/editor.css` still count: Rust code embeds or checks them); weekly on `main`.
  - **Web** (editor bundle, JS licences and tests): PRs that touch `web/`.
  - **CI result** passes when none of the above failed or was cancelled; a skipped one is fine.
  - **Docker** (image build and smoke test): only on a release tag, before anything is published, or by hand (Actions › Docker › Run workflow). Not on PRs or `main`.
  - Dependabot opens one grouped PR per ecosystem each month.
- **Enforced on GitHub** by the "Protect main" ruleset: changes only through a PR, "CI result" green, review threads resolved, squash only, no force-push or deletion. "Protect release tags" keeps a pushed `v*` tag from being moved or deleted.
- **Merge method**: **squash only**. The squashed commit keeps the `Signed-off-by` line.

## 7. Versioning and releases

- [Semantic Versioning](https://semver.org/). Before 1.0, minor versions may contain breaking changes, which are always listed in the changelog with upgrade notes.
- Three versions, one per crate:
  - the server (`featherpost`, root `Cargo.toml`): tags `vX.Y.Z` trigger the multi-arch image release (`:X.Y.Z`, `:X.Y`, `:latest`; `:X` from 1.0);
  - the theme kit (`crates/fp-theme-kit`): tagged `fp-theme-kit-vX.Y.Z` when its version changes. The tag does not start with `v`, so it starts no image release. No workflow builds kit binaries yet (planned); authors install it with `cargo install --locked --path crates/fp-theme-kit`;
  - the theme library (`crates/fp-theme`): versioned in its `Cargo.toml` only, no tags.
  No crate is published to crates.io (`publish = false`); they depend on each other by path.
- `CHANGELOG.md` follows Keep a Changelog; every user-visible PR adds a line under `Unreleased`. The root changelog is the server's; each crate in `crates/` keeps its own.
- The theme contract has its own version (`featherpost = "1"` in `theme.toml`); it only gains fields within a major version. The kit's `--version` names the contract it checks against.

## 8. Documentation

- Code changes that alter documented behaviour update `docs/` in the same PR.
- Diagrams are UML in Mermaid, kept in `docs/uml/`. [docs/uml/README.md](uml/README.md) says which diagram each kind of change must update and how to draw it.
- Repository docs are in English; `README.vi.md` mirrors the README for Vietnamese readers.
