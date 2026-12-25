# Changelog

All notable changes to `fp-theme-kit` (the `fpost-theme` binary) are listed
here. Releases are tagged `fp-theme-kit-vX.Y.Z`.

## [Unreleased]

### Changed

- Licence: `fp-theme-kit` and its starter theme are now `AGPL-3.0-only` (were
  MIT OR Apache-2.0 and MIT-0), like the rest of Featherpost. A theme made with
  `fpost-theme new` starts from the starter and stays under the AGPL.

### Added

- `fpost-theme dev` answers a theme's light/dark button (`POST
  /color-scheme`), and the kit page has the choice as a setting.
- The starter theme has `about.html` (the About page with its download or
  print button) and the About menu item.
- `fpost-theme dev` shows the About page at `/about` (text),
  `/about-html` (HTML) and `/about-preview` (a preview, whose button has no
  address) when the theme has `about.html`.
- `fpost-theme dev` serves the sample site cover at `/site/cover-….jpg`;
  the "Site logo and icon" setting is now "Site logo, icon and cover".
- The starter theme shows `site.cover` on the front page (and in
  `og:image`), keeping its `position` in view.
- `fpost-theme dev` serves the sample cover image (a 12 KiB JPEG and its
  640 px WebP) at the `/media/…` paths the samples name.
- The starter theme shows a post's cover above its title (and in
  `og:image`) and in lists.

## [0.1.0]

The first version.

### Added

- `fpost-theme new <DIR> [--name <NAME>]`: a new theme folder from the embedded
  starter theme, renamed, at version `0.1.0`.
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
