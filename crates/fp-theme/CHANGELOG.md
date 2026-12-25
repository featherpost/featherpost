# Changelog

All notable changes to `fp-theme` are listed here. The crate is not
published; versions follow semver for the code that depends on it.

## [Unreleased]

### Added

- Contract v1 gains `color_scheme { current, action, back }`: the reader's
  choice of a light or dark page, and the address and return path of the form
  that makes it (no `action` on previews). `ColorScheme` and the
  `color_scheme` module hold what the server and the kit share.
  `Theme::render_sample` takes the choice; the branded renders of
  `Theme::check_samples` use dark (English) and light (Vietnamese).
- The built-in theme has the button, a dark page and the strings
  `scheme.dark` and `scheme.light`.

- `about.button.label` (the owner's text for the download button, or none)
  and `about.print { url }` (with a PDF, the second button, to the print
  version; none without one). The sample `about` sets both, its label with
  `<` and `>` to show it is escaped. The built-in theme shows the label or
  `about.download`, now "Download PDF" / "Tải PDF", and the new string
  `about.print_page`; a theme without `about.html` gets both links in
  `fp-about-action`.

- Contract v1 gains the About page: the optional template `about.html`
  (`post`, `preview`, `about.button { kind, url, size_bytes, updated_at }`),
  optional `nav.about`, `section` `about`, and the class `fp-about-action`
  on the button the server adds for a theme without the template.
  `Theme::has_template` tells whether a theme has it. Three samples, `about`
  (text, with a PDF), `about-html` (HTML, print button) and `about-preview`
  (a preview, whose button has no `url`), are rendered only for themes with
  the template; a theme without it still passes. The name
  `templates/about.html` now has this meaning, so a theme that already used
  it for a partial must rename that file.
- The built-in theme has `about.html`, the menu item and the strings
  `nav.about`, `about.download`, `about.print` and `about.updated`.
- Contract v1 gains optional `site.cover`
  (`{ url, width, height, position, share_url }`): the blog's cover image,
  for the front page. The samples give it to the site together with the
  logo and icon (the sample cover, 1200 × 675, at `/site/cover-….jpg`).
- Contract v1 gains optional `post.cover` and `PostItem.cover`
  (`{ url, width, height, alt, srcset, share_url }`). The samples give the
  sample post and the lead post a cover with a `srcset`, the post on page 2
  one without, the others none; `SAMPLE_COVER_URL` and
  `SAMPLE_COVER_640_URL` name the sample image. A theme that never reads
  `cover` still passes.
- `MAX_OUTPUT` (4 MiB): `Theme::render` returns an error for a larger page
  instead of building it.
- `archive::visit_zip_kept`: `visit_zip` for the files a `keep` filter
  accepts; the others are neither inflated nor counted against the size
  and ratio limits.
- `MAX_MISSING` (1 000): a theme keeps at most that many missing
  translation keys (each at most 200 bytes) for its once-per-key warning;
  later ones are not logged.

## [0.1.0]

The first version.

### Added

- `folder::walk` (and `folder::fingerprint`): a theme folder's files, with
  the skip list, NFC names and the archive limits checked before zipping.
  `fingerprint` never opens a skipped folder and stops at file 501
  (`zip_too_many`), so a watcher stays cheap.
- `pack::pack_bytes`: a deterministic zip of a theme's files.
- `report::check_path`: the check of a folder (packed in memory) or a zip
  through `check::check_zip`, as text or JSON (`"format": 1`), with
  warnings and exit codes.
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
