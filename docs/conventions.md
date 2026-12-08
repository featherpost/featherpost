# Conventions

## 1. Rust

**Tooling.** Toolchain pinned in `rust-toolchain.toml`. `cargo fmt` (default style) and `cargo clippy --all-targets -- -D warnings` must pass.

**Style**
- Edition 2024. Modules are files (`foo.rs`), not `foo/mod.rs`, except for directories that group several modules (`web/mod.rs`).
- Names: types `UpperCamelCase`, functions and modules `snake_case`, constants `SCREAMING_SNAKE_CASE`. Prefer full words (`revision`, not `rev`).
- Keep functions small and side effects obvious; pass `&AppState` parts explicitly rather than reaching for globals.
- Public items get a one-line `///` doc comment saying what they are for. Comments explain *why*, not *what*.

**Errors**
- `anyhow::Result` in `main`, startup and CLI code; add context with `.context("…")`.
- Typed errors (`thiserror`) in services; handlers convert them to responses. Users never see internal error text.
- No `unwrap()`/`expect()` outside tests and provably infallible cases (state the reason in a comment).
- Never ignore a `Result` silently; if dropping it is intended, write `let _ = …;` with a comment.

**Async**
- No blocking I/O or CPU-heavy work on async threads: use `spawn_blocking`.
- Do not hold a database transaction across unrelated `.await`s.

**Security**
- Escape all text placed in HTML (templates auto-escape; manual HTML uses `web::escape`).
- Never log secrets, tokens, passwords, cookies or full request bodies.
- Validate input at the edge; enforce permissions in services.

**Dependencies**
- Licences must be compatible with `MIT OR Apache-2.0` (`deny.toml` is enforced in CI).
- Prefer well-maintained crates; justify each new dependency in the PR description.

## 2. SQL

- One migration per logical change, `NNNN_description.sql`; never edit a released migration.
- Follow the naming rules in [database.md §3](database.md#3-naming-and-style-rules).
- Always use bind parameters; never format values into SQL strings.
- Queries for public content filter `deleted_at IS NULL` and `status = 'published'`.

## 3. Frontend (admin JavaScript, templates)

- Admin pages are server-rendered; htmx for small interactions; TipTap for the editor. No SPA framework.
- Sources in `web/`, bundled with esbuild in CI/Docker; the runtime image has no Node.
- Only MIT/permissively licensed packages; no TipTap Pro packages.
- Templates (minijinja): auto-escaping on, no inline `<script>` on public pages (CSP `script-src 'self'`).
- Text in the admin UI goes through the i18n layer (English and Vietnamese).

## 4. Testing

- Unit tests next to the code (`#[cfg(test)] mod tests`); HTTP integration tests in `tests/` using `tower::ServiceExt::oneshot` with a temporary data directory.
- Every bug fix comes with a test that fails without the fix.
- Tests must not depend on network access, wall-clock timing or test order.

## 5. Git workflow

**Branches**
- `main` is always releasable and protected (CI green, review required once there are several maintainers).
- Work in short-lived branches: `feat/<topic>`, `fix/<topic>`, `docs/<topic>`, `chore/<topic>`, `refactor/<topic>`.
- Rebase on `main` before merging; prefer squash-merge for small PRs, rebase-merge for well-structured series.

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

Breaking changes: `feat!:` or a `BREAKING CHANGE:` footer. Scopes: `admin`, `public`, `db`, `theme`, `import`, `auth`, `storage`, `deploy`, `cli`.

Every commit is signed off (`git commit -s`) under the [DCO](https://developercertificate.org/).

**Never commit**: secrets, `.env` files, databases (`*.db`), the `data/` directory, build output, personal notes, local-only files listed in `.gitignore`.

## 6. Versioning and releases

- [Semantic Versioning](https://semver.org/). Before 1.0, minor versions may contain breaking changes, which are always listed in the changelog with upgrade notes.
- Tags `vX.Y.Z` trigger the multi-arch image release (`:X.Y.Z`, `:X.Y`, `:latest`; `:X` from 1.0).
- `CHANGELOG.md` follows Keep a Changelog; every user-visible PR adds a line under `Unreleased`.
- The theme template contract has its own version (`min_engine`); it only gains fields within a major version.

## 7. Documentation

- Code changes that alter documented behaviour update `docs/` in the same PR.
- Repository docs are in English; `README.vi.md` mirrors the README for Vietnamese readers.
