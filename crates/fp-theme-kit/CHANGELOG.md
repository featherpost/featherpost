# Changelog

All notable changes to `fp-theme-kit` (the `fptk` binary) are listed
here. Releases are tagged `fp-theme-kit-vX.Y.Z`.

## [Unreleased]

### Added

- `fptk check <PATH> [--json] [--strict]`: the admin's upload check on a
  theme folder or zip, with the same output as `featherpost theme check`.
- `fptk pack <DIR> [--out <PATH>] [--force]`: a deterministic
  `<name>-<version>.zip` of a theme folder that passed the check, written
  atomically; an existing file is kept unless `--force`.
- Exit codes `0` pass, `1` refused, `2` usage or I/O, for every command.
