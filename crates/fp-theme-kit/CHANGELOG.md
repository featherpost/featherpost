# Changelog

All notable changes to `fp-theme-kit` (the `fpost-theme` binary) are listed
here. Releases are tagged `fp-theme-kit-vX.Y.Z`.

## [Unreleased]

## [0.1.0]

The first version.

### Added

- `fpost-theme new <DIR> [--name <NAME>]`: a new theme folder from the embedded
  starter theme (MIT-0), renamed, at version `0.1.0`.
- `fpost-theme check <PATH> [--json] [--strict]`: the admin's upload check on a
  theme folder or zip, with the same output as `fpost theme check`.
- `fpost-theme pack <DIR> [--out <PATH>] [--force]`: a deterministic
  `<name>-<version>.zip` of a theme folder that passed the check, written
  atomically; an existing file is kept unless `--force`.
- `fpost-theme dev <DIR> [--bind <ADDR>] [--lang en|vi]`: a local preview of
  every sample page, reloaded when a file changes, with an error page,
  the `/_kit` settings page, the public site's headers and a host check;
  it listens on `127.0.0.1:4000` by default.
- Exit codes `0` pass, `1` refused, `2` usage or I/O, for every command.
- The starter theme passes `fpost-theme check --strict` (it has a 1280 × 800
  screenshot); CI checks it with both binaries.
