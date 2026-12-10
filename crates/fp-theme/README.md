# fp-theme

The Featherpost theme core, as a library (`fp_theme`). It holds what a
theme is and what makes the admin accept one:

- the manifest (`theme.toml`), options, string catalogs and hashed assets;
- loading a theme from a zip's entries (`Theme::from_entries`) or a folder
  (`Theme::load_dir`);
- the checks of an admin upload, in one function: `check::check_zip` (the
  size cap, safe zip reading with the limits in `check::THEME_ZIP_LIMITS`,
  the no-JavaScript rule, the asset charset, template compile and a render
  of every sample page);
- checking a theme folder as the zip it would pack to: `folder::walk`,
  `pack::pack_bytes` (deterministic) and `report::check_path`, which
  formats the verdict as text or JSON for `fpost theme check` and
  `fpost-theme check` (golden files in `tests/golden/`, `UPDATE_GOLDEN=1`
  rewrites them);
- the sample pages (`Theme::sample_pages`, `Theme::render_sample`);
- the Content Security Policies theme pages and assets are served under
  (`csp`).

## Who uses it

- The Featherpost server: upload, preview, activation, options and the
  public site.
- The theme kit (`crates/fp-theme-kit`, binary `fpost-theme`), so an author's
  check gives the admin's verdict and `fpost-theme dev` previews with the same
  rendering and policies.

Both `fpost theme check` and `fpost-theme check` are a few lines around
`report::check_path`; the upload calls `check::check_zip` directly. There is
no second validator.

## Rules

- No HTTP, database or async runtime. `tests/deps.rs` fails if the manifest
  names a dependency outside its allowlist: `bytes`, `jiff`, `minijinja`,
  `serde`, `serde_json`, `sha2`, `thiserror`, `toml`, `tracing`,
  `unicode-normalization` and `zip` (dev: `tempfile`). `tracing` is allowed
  because it is a logging facade with no runtime; the library logs two
  warnings through it.
- No admin strings. Errors carry stable codes without the `error.` prefix
  (`ArchiveError::code()`, `ZipCheckError::code()`, the code returned by
  `Theme::validate_options`); the server maps them to its catalog keys.

## Features

- `builtin`: embeds the built-in default theme (`themes/default/` at the
  repository root) and enables `Theme::load_builtin`. The server turns it
  on; the theme kit does not, so it does not carry the default theme's
  fonts. `BUILTIN_NAME` (the reserved name) exists either way.

## The pre-rendered sample document

The "every block type" sample page uses `src/theme/sample_doc.html` and
`src/theme/sample_doc_outline.json`, rendered from `sample_doc.json` by the
server's document renderer. The server's `tests/theme_sample_doc.rs` keeps
them up to date; run it with `UPDATE_GOLDEN=1` after changing the JSON or
the renderer.

The crate is not published; it is versioned in `Cargo.toml` for readers.
