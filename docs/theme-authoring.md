# Theme authoring guide

How to make a Featherpost theme with the theme kit, `fpost-theme`: start from the
starter theme, preview it with sample posts while you edit, check it with
the admin's own checks, pack it and upload it.

```
fpost-theme new my-theme  →  fpost-theme dev my-theme  →  fpost-theme check my-theme  →  fpost-theme pack my-theme  →  upload in the admin
```

The rules a theme must follow (templates, variables, helpers, options,
limits) are in the theme contract, [themes.md](themes.md). This guide is the
workflow around it.

## 1. Install

`fpost-theme` is built from a checkout of the Featherpost repository (Rust 1.100 or
later):

```bash
cargo install --locked --path crates/fp-theme-kit
fpost-theme --version
# fpost-theme 0.1.0 (theme contract 1)
```

Prebuilt `fpost-theme` binaries are planned; until then, install it this way.
The Docker image contains only the server, which can check a theme but not
create, preview or pack one (§6).

| fp-theme-kit | Theme contract | Featherpost |
|--------------|----------------|-------------|
| 0.1.x | 1 | 0.2.x – 0.4.x |

`fpost-theme` needs no database, no running blog and no configuration. It writes
only where you tell it to: `new` writes into the new folder and `pack`
writes the zip. `dev` and `check` write nothing.

## 2. Start a theme: `fpost-theme new`

```bash
fpost-theme new my-theme              # the name comes from the folder
fpost-theme new themes/x --name paper # or is given
```

`fpost-theme new` copies the starter theme into the folder. The folder must be new
or empty. In `theme.toml` it sets `name` to the theme's name and `version`
to `0.1.0`, and changes nothing else. A theme name is 1-40 lowercase
letters, digits or `-`. `default` is taken by the built-in theme. When the
folder's name is not a valid theme name, pass `--name`.

```
my-theme/
├── theme.toml          name, version, featherpost = "1", license, four options
├── README.md           for you: what each file is for
├── LICENSE             AGPL-3.0-only, kept by a theme made from the starter
├── locales/
│   ├── en.toml         every string the theme shows, English
│   └── vi.toml         the same keys, Vietnamese
├── templates/
│   ├── base.html       the frame every page shares (head, masthead, menu, footer)
│   ├── index.html      the home page and the next pages of posts
│   ├── post.html       one post, its preview, and HTML posts
│   ├── about.html      the About page and its button (optional)
│   ├── tag.html        the posts with one tag
│   ├── tags.html       every tag
│   ├── search.html     the search form and its results
│   ├── 404.html        page not found
│   ├── _post_item.html one row in a list of posts
│   └── _paging.html    newer and older links
└── assets/
    ├── style.css       all the styles: light and dark, the post body, the font variables
    ├── icon.svg        the page icon when the blog has none
    └── screenshot.png  the picture on the theme's card in the admin, 1280 × 800
```

Every template starts with a comment listing the variables it reads. The
starter has one option of each type: `accent` (colour), `width` (select),
`show_reading_time` (boolean) and `footer_note` (text). It ships no web
fonts (it reads the blog's font settings, with system fallbacks), loads
nothing from another site and runs no script. It is licensed
AGPL-3.0-only, like Featherpost: a theme made from it is a changed version and
stays under the AGPL, so keep `license` in `theme.toml` and `LICENSE`. A theme
written from scratch, without copying the starter or the default theme, may
use any licence.

## 3. Preview while you edit: `fpost-theme dev`

```bash
fpost-theme dev my-theme
# Serving my-theme 0.1.0 at http://127.0.0.1:4000/
```

Open the address in a browser. Every page shows the same sample posts the
check renders. Nothing comes from a database, and nothing is written.

| Path | Shows |
|------|-------|
| `/` | the front page with a lead post |
| `/posts`, `/page/{n}` | the next page of posts, without a lead post |
| `/posts/mot-ngay`, `/posts/{slug}` | a post with a cover image, an outline, tags and neighbours |
| `/posts/kitchen-sink` | a post with every block the editor makes: style each one |
| `/posts/trang-html` | an HTML post: the theme's frame around a tall placeholder page |
| `/preview/42` | a post preview, with the preview banner |
| `/about`, `/about-html`, `/about-preview` | the About page as text with a PDF, as HTML without one, and as a preview whose button has no address (the 404 page when the theme has no `about.html`) |
| `/tags`, `/tags/ha-noi` | every tag; the posts with one tag |
| `/search?q=ha+noi`, `/search` | search with results; the empty search form |
| `/media/fe/fe3c….jpg` and `…-640.webp` | the sample cover image and its 640 px variant (any other `/media/` path is a 404) |
| anything else | the 404 page, with status 404 |
| `/_kit` | the kit page: a link to every sample page and the settings form |

Fonts: `fpost-theme dev` renders with your CSS fallbacks only. The server adds
the blog's fonts stylesheet (`/fonts/fonts.css`) to real pages, so the catalog
fonts (including the default theme's Literata and Be Vietnam Pro) appear only
when Featherpost serves the theme.

Covers: the sample post and the front page's lead post have a cover with a
`srcset`; the post on page 2 has one with an empty `srcset` (an image too
small for variants); the other posts have none. A theme that never reads
`cover` passes too.

The pages carry the public site's security headers, including its Content
Security Policy, so a style or font that the blog would block is blocked
here too. Theme assets are served from memory at their hashed addresses, as
the blog serves them.

**Settings.** The `/_kit` form sets the site language (`en` or `vi`),
whether the site has a logo, an icon and a cover (placeholders), and a value for each
of the theme's options. A bad value gets an error naming the option, using
the admin's own validation. Settings live in memory only. They survive
reloads and are lost when `fpost-theme dev` stops. `--lang vi` starts in
Vietnamese. The form sends a `GET` to `/_kit/set`. It can change only these
in-memory preview settings, never a file.

**Reload.** Save a file, then reload the page in the browser. Before
answering a request, `fpost-theme dev` looks at the folder (at most every 250 ms).
When a file changed, it checks the theme again with the same rules as
`fpost-theme check`. The terminal prints `reloaded my-theme 0.1.0 (14 ms)`, or
the error. Theme pages run no script, so the browser does not reload on its
own.

**Errors.** While the theme does not pass, every page shows an error page
instead. It gives the error as `path:line: message`, the sample page and
options that hit it, five lines of the file around the line (the line
marked) and the skipped files. The error page reloads itself every 2
seconds, so it turns into your page as soon as the file is fixed. An error
on one page only (with settings the check did not try) shows the same error
page for that request.

**Address.** `--bind` sets the address, `127.0.0.1:4000` by default
(`127.0.0.1:0` picks a free port). Any address other than loopback prints a
warning, because anyone on the network can then see the preview. To guard
against DNS rebinding, a request must name `localhost`, `127.0.0.1`,
`[::1]` or the bound address as its host; any other host gets `421`.
`--bind 0.0.0.0:4000` therefore still answers only `localhost` and
loopback. To preview from a phone, bind the computer's LAN address instead
(`--bind 192.168.1.20:4000`) and open that address on the phone.

## 4. Edit against contract v1

Everything a template may use is in [themes.md](themes.md):

- the files a theme has: [§1 Layout](themes.md#1-layout), and
  `theme.toml` with its options: [§2 Manifest](themes.md#2-manifest);
- strings: [§3](themes.md#3-strings). Both catalogs must have the same
  keys;
- `t()`, `asset_url()` and the filters: [§4](themes.md#4-functions-and-filters);
- the variables of each template: [§5](themes.md#5-context-variables).
  An undefined variable is an error, not an empty string;
- the About page: a theme made before it shows the page and its button
  through `post.html`. Add the menu item with `{% if nav.about %}`, and an
  `about.html` to place the button yourself (the starter theme has both);
- escaping: [§6](themes.md#6-escaping). Only `post.body_html` may be marked
  `|safe`;
- assets and the allowed file types: [§7](themes.md#7-assets);
- previews: [§8](themes.md#8-previews). Rendering limits and the no-script
  rule: [§9](themes.md#9-limits-rendering);
- the upload's zip rules: [§10](themes.md#zip-rules);
- fonts: [§7 Fonts](themes.md#fonts). Do not ship the catalog fonts. Read
  `--font-heading`, `--font-body` and `--font-scale` with a fallback of your
  own (`var(--font-body, Georgia, serif)`, `calc(1.125rem * var(--font-scale, 1))`):
  a variable is absent when the owner chose "Theme default" or the normal
  size, and then your fallback applies. Keep a real `</head>` in `base.html`.

## 5. Check: `fpost-theme check`

```bash
fpost-theme check my-theme            # a folder
fpost-theme check my-theme-0.1.0.zip  # or a zip
```

`fpost-theme check` runs the admin upload's checks. A folder is packed in memory,
exactly as `fpost-theme pack` would pack it, and that zip is checked. A theme that
passes is a theme the admin accepts. Like the upload, the check stops at the
first error. It lists every warning. For example, for a theme made with
`fpost-theme new` (sizes depend on your files):

```
Checking my-theme (folder)
  theme     my-theme 0.1.0, contract 1, 4 options
  files     18, 90.8 KiB unpacked (limits: 500 files, 50 MiB)
  zip       70.3 KiB (limit 20 MiB)
  samples   14 pages x 2 option sets x 2 languages x 2 brandings = 112 renders
OK: the admin will accept this theme
```

```
Checking my-theme (folder)
  theme     my-theme 0.1.0, contract 1, 4 options
  files     18, 90.8 KiB unpacked (limits: 500 files, 50 MiB)
  zip       70.3 KiB (limit 20 MiB)
error: templates/post.html:16: undefined value: `post.titel` is undefined
   16 | {% block title %}{{ post.titel }} · {{ site.title }}{% endblock %}
  in sample "post with outline, tags and neighbours" (en)
FAILED: the admin would refuse this theme
```

Errors read `path:line: message`, so editors and terminals can jump to the
line. **Warnings** do not stop an upload:

| Code | When |
|------|------|
| `no_screenshot` | `assets/screenshot.png` is missing: the admin card shows no picture |
| `no_license` | there is no top-level `LICENSE*` file |
| `no_readme` | there is no top-level `README*` file |
| `missing_string` | a `t()` key used on a sample page is missing from a catalog (one warning per key and language) |
| `no_head_end` | a template has no `</head>`: the server adds the blog's font stylesheet before it, so the owner's font choices would do nothing on that page |
| `zip_near_limit` | the zip is over 16 MiB (80 % of the limit) |

`--strict` treats warnings as errors. Use it in CI.

**Skipped files.** The folder walk leaves out names starting with `.`
(`.git/`, `.DS_Store`, `.gitignore`), `__MACOSX`, `Thumbs.db`,
`desktop.ini`, `node_modules`, names ending in `~` and `.zip` files at the
top level (earlier packs). They are listed on a `skipped:` line. Every
other file is packed, and a file the upload does not allow is an error.

**JSON.** `--json` prints one object instead of the text. `format` is the
version of its shape. Fields may be added, but none is removed or renamed
without raising it. Absent values are `null`. `errors` holds at most one
entry, whose `code` is one of `theme_too_large`, `zip_not_zip`,
`zip_too_many`, `zip_too_large`, `zip_ratio`, `zip_unsafe_path`,
`zip_link`, `zip_duplicate`, `zip_file_folder` and `theme_invalid`.

```json
{
  "errors": [],
  "format": 1,
  "input": "my-theme",
  "kind": "folder",
  "ok": true,
  "skipped": [],
  "stats": {
    "files": 17,
    "limits": { "files": 500, "ratio": 100, "unpacked_bytes": 52428800, "zip_bytes": 20971520 },
    "sample_renders": 112,
    "unpacked_bytes": 39055,
    "zip_bytes": 17879
  },
  "theme": { "contract": "1", "name": "my-theme", "options": 4, "version": "0.1.0" },
  "warnings": [
    {
      "code": "no_screenshot",
      "message": "no screenshot; the theme's card in the admin shows no picture",
      "path": "assets/screenshot.png"
    },
    {
      "code": "missing_string",
      "message": "no string \"nav.articles\"; the page shows the key instead",
      "path": "locales/en.toml"
    },
    {
      "code": "missing_string",
      "message": "no string \"nav.articles\"; the page shows the key instead",
      "path": "locales/vi.toml"
    }
  ]
}
```

**Exit codes**, the same for every `fpost-theme` command and for
`fpost theme check`:

| Code | Meaning |
|------|---------|
| 0 | the theme passes (warnings allowed, unless `--strict`) |
| 1 | the theme is refused, or `--strict` and there is a warning |
| 2 | usage or I/O problem: bad arguments, a missing or unreadable path, an output file that exists (`pack`), a folder that is not empty (`new`), an address that cannot be bound (`dev`) |

Reports go to stdout. I/O problems print `error: …` on stderr.

**In CI.** A GitHub Actions workflow for a theme repository. It installs
`fpost-theme` from a second checkout of the Featherpost repository:

```yaml
name: Theme
on: [push, pull_request]

jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
        with:
          path: theme
      - uses: actions/checkout@v7
        with:
          repository: featherpost/featherpost
          ref: main          # or a commit SHA
          path: featherpost
          # While the repository is private: a token with read access to it.
          token: ${{ secrets.FEATHERPOST_READ_TOKEN }}
      - uses: dtolnay/rust-toolchain@master
        with:
          toolchain: "1.100"
      - name: Install fpost-theme
        working-directory: featherpost
        run: cargo install --locked --path crates/fp-theme-kit
      - name: Check the theme
        run: fpost-theme check --strict theme
```

- `ref: main` follows the newest kit. Once `fp-theme-kit-vX.Y.Z` tags are
  published, pin one instead (`ref: fp-theme-kit-v0.1.0`), so a new kit
  never changes your CI without you choosing it.
- The default `GITHUB_TOKEN` can read only the theme's own repository. While
  the Featherpost repository is private, store a token that can read it (a
  fine-grained personal access token with read access to its contents) as a
  secret of the theme repository, here `FEATHERPOST_READ_TOKEN`, and pass it
  as `token`. For a public repository, leave the `token` line out.

## 6. The same check in Featherpost

The server runs the same check, with the same code and output:

```bash
fpost theme check my-theme [--json] [--strict]
docker run --rm -v "$PWD/my-theme:/theme:ro" ghcr.io/featherpost/featherpost:0.2 theme check /theme   # image 0.2 or later
```

`theme check` is in the image from v0.2; images built before this change do not have it.

It reads no configuration and opens no database, so it works on any
machine with the binary or the image. A blog owner can use it to check a
theme zip before uploading it.

## 7. Pack: `fpost-theme pack`

```bash
fpost-theme pack my-theme
# Wrote my-theme-0.1.0.zip (70.3 KiB, sha256 3574fd98…)
```

`fpost-theme pack` checks the folder, then writes the zip it checked as
`<name>-<version>.zip`, with the name and version from `theme.toml`. The
hash is the one the admin lists for the installed version. If the theme
would be refused, the check report is printed, nothing is written, and the
exit code is 1.

- `--out` names a folder to write into (default: the current folder), or a
  file when it ends in `.zip`. The folder must exist: `--out` into a
  missing folder exits 2 and writes nothing.
- An existing file is kept, with exit code 2, unless you pass `--force`.
  The admin never replaces an installed version, so an old zip with the
  same name usually means a forgotten version bump.
- The zip is deterministic: the same files give the same bytes, whatever
  the file times. It has no top folder, and the files are sorted. The zip
  is written to a temporary file next to the target and then renamed, so a
  half-written zip never exists.
- Packing inside the theme folder (`fpost-theme pack .`) is fine. Top-level
  `.zip` files are skipped, so an earlier pack never ends up inside the
  next one.

## 8. Upload, preview, activate, roll back

In the admin, open **Themes** and choose **Upload theme .zip**. The upload
runs the same checks as `fpost-theme check`. If the theme is refused, the page says
why, naming the file and line. Installing changes nothing on the blog yet.

- **Preview** opens the public site in the new theme for your browser only,
  with your real posts and the theme's saved options, for 30 minutes. A bar
  at the bottom has an exit link. Visitors keep seeing the active theme.
  Compare it with what `fpost-theme dev` showed: real posts may be longer, have no
  tags, or have no summary.
- **Activate** makes it live at once, without a restart. The theme's
  options then appear in the Options panel. Values are kept per theme name,
  across versions.
- **Roll back** by activating an older version: every uploaded version is
  kept until you delete it. The built-in theme can always be activated.
- **Delete** removes a version that is not active.

Details: [themes §10](themes.md#10-uploading-installing-and-switching).

## 9. Version bumps

An installed `(name, version)` never changes. Uploading the same version
again is refused with "my-theme 0.1.0 is already installed. Raise the
version in theme.toml to upload a new one." (`error.theme_exists`). For
each change you want to upload:

1. raise `version` in `theme.toml` (`MAJOR.MINOR.PATCH`, digits only);
2. `fpost-theme pack my-theme` writes the new `my-theme-0.1.1.zip`;
3. upload it, preview it and activate it. The old version stays installed
   for a roll back.

## 10. Common errors and fixes

| Message | Cause | Fix |
|---------|-------|-----|
| ``error: templates/post.html:16: undefined value: `post.titel` is undefined`` | A variable that does not exist on this page (a typo, or a variable of another template), or an optional value read without a test | Check the name in [themes §5](themes.md#5-context-variables). Guard optional values: `{% if post.summary %}`, `{% if site.logo %}`. The `in sample …` line says which page and options failed. |
| `warning: locales/en.toml: no string "nav.articles"; the page shows the key instead` | `t('nav.articles')` names a key that is not in the catalog | Add the key to both `locales/en.toml` and `locales/vi.toml` (they must have the same keys). |
| `error: templates/base.html:78: <script> is not allowed; themes may not run scripts` | A `<script>` element, an `on…=` attribute or a `.js` file | Themes run no JavaScript (the public pages block it anyway). Use HTML for interactive parts: `<details>` and `<summary>` for a menu. |
| `error: notes.md: file not allowed in a theme` | A file outside the allowed list: notes, sources, a `.psd`, an unlisted font type | Move it out of the folder, or start its name with `.` so the walk skips it. The allowed files are in [themes §10](themes.md#zip-rules). |
| `error: theme zip larger than 20 MiB` (also: more than 500 files, more than 50 MiB unpacked) | Too many or too large assets | Compress images (WebP), keep only the font weights you use, and remove unused files. `zip_near_limit` warns above 16 MiB. |
