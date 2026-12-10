# Changelog

All notable changes to `fp-theme` are listed here. The crate is not
published; versions follow semver for the code that depends on it.

## [Unreleased]

## [0.1.0]

### Added

- The theme core, moved out of the Featherpost server: `Theme` and its
  loading, options, catalogs and sample pages; `dates`; the safe zip reader
  (`archive`); the upload check (`check::check_zip` and its limits); the
  Content Security Policies (`csp`).
- The `builtin` feature for the embedded default theme.

### Changed (compared with the code in the server)

- `ArchiveError::code()` replaces `key()` and returns codes without the
  `error.` prefix.
- `ZipCheckError` implements `Display` and `std::error::Error`.
- A TOML error whose span covers the whole document (a missing field)
  carries no line.
- The "every block type" sample page reads a pre-rendered body and outline.
