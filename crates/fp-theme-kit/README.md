# fp-theme-kit

The Featherpost theme kit: a command-line tool, `fpost-theme`, for theme authors.
It starts a new theme from a small starter theme, checks a theme with the
same code the admin runs on an upload (the `fp-theme` library), so a theme
that passes `fpost-theme check` is a theme the admin accepts, and it packs a theme
folder into the zip you upload. `fpost-theme dev` previews a theme folder in the
browser while you edit it.

It needs no database, no server and no configuration. The full workflow,
with examples and common errors, is in the
[theme authoring guide](../../docs/theme-authoring.md).

## Install

From a checkout of the Featherpost repository:

```bash
cargo install --locked --path crates/fp-theme-kit
```

This installs the `fpost-theme` binary. Prebuilt binaries are planned; until
then, this is the way to install it. `fpost-theme --version` prints the kit's version
and the theme contract it checks against:

```
fpost-theme 0.1.0 (theme contract 1)
```

## Commands

### `fpost-theme new <DIR> [--name <NAME>]`

Writes the starter theme into `<DIR>`, which is created (or may exist if
it is empty), then prints the next steps (`cd <DIR>`, `fpost-theme dev .`).

- The theme's name is `--name`, or else the folder's own name. Either way
  it must be a valid theme name (1-40 lowercase letters, digits or `-`),
  and `default` is taken by the built-in theme.
- In `theme.toml` only `name` and `version` (`0.1.0`) change.
- The starter (`crates/fp-theme-kit/starter/`, embedded in the binary) is
  a complete theme with one option of each type, both languages, light and
  dark styles, no web fonts and no script. It is licensed AGPL-3.0-only,
  like the rest of Featherpost: a theme made from it stays under the AGPL.

### `fpost-theme check <PATH> [--json] [--strict]`

Checks a theme folder or a `.zip` file as the admin upload would. A folder
is packed in memory first, exactly as `fpost-theme pack` would pack it, and that
zip is checked. The check stops at the first error, like the upload, and
lists every warning.

- `--json` prints one JSON object (`"format": 1`) instead of the text
  report.
- `--strict` treats warnings (no screenshot, no licence, no readme, a
  missing string, a template without `</head>`, a zip near the size limit)
  as errors.

The output is byte for byte the output of `fpost theme check`.

### `fpost-theme pack <DIR> [--out <PATH>] [--force]`

Checks the folder, then writes the zip that was checked as
`<name>-<version>.zip` (from `theme.toml`) and prints
`Wrote <path> (<size>, sha256 <hex>)`. The hash is the one the admin lists
for the installed version.

- `--out` is a folder to write into (default: the current directory), or a
  path ending in `.zip` for the file itself. The folder must exist: `--out`
  into a missing folder exits 2 and writes nothing.
- An existing file is not replaced unless `--force` is given: theme
  versions cannot change once installed, so bump the version instead.
- If the theme would be refused, the check report is printed and nothing
  is written.
- The zip is deterministic: the same files give the same bytes. It is
  written to a temporary file next to the target and then moved into
  place.

Files the folder walk skips: any name starting with `.` (`.git/`,
`.DS_Store`), `__MACOSX`, `Thumbs.db`, `desktop.ini`, `node_modules`,
names ending in `~`, and `.zip` files at the top level (earlier packs).

### `fpost-theme dev <DIR> [--bind <ADDR>] [--lang en|vi]`

A local preview: every sample page the check renders, at the path it
stands for on a blog, with the public site's security headers. It prints
`Serving <name> <version> at http://127.0.0.1:4000/` and runs until
Ctrl+C.

| Path | Shows |
|------|-------|
| `/`, `/posts`, `/page/2` | the front page; page 2 |
| `/posts/mot-ngay`, `/posts/kitchen-sink`, `/posts/trang-html` | a post; every block type; an HTML post |
| `/preview/42` | a post preview |
| `/about`, `/about-html`, `/about-preview` | the About page as text, as HTML and as a preview, when the theme has `about.html` |
| `/tags`, `/tags/ha-noi` | all tags; a tag |
| `/search?q=ha+noi`, `/search` | search with and without a query |
| anything else | the 404 page |
| `/_kit` | links to every sample page, and a form for the language, the site logo, icon and cover, and the theme's options |

- The pages show sample data only: no database, nothing is written.
- Save a file and reload the page: the folder is checked again, with the
  same rules as `fpost-theme check`. When the theme does not pass, every page
  shows the error with the lines around it, and refreshes itself every 2
  seconds until it is fixed. The terminal prints
  `reloaded <name> <version> (<n> ms)` or the error.
- Settings from `/_kit` live in memory and survive reloads.
- `--bind` defaults to `127.0.0.1:4000`; port `0` picks a free one. Any
  other address than loopback prints a warning: everyone on the network
  can then see the preview. Requests must name `localhost`, `127.0.0.1`,
  `[::1]` or the bound address as their host; others get `421`. So
  `--bind 0.0.0.0:4000` still answers only `localhost` and loopback: to
  preview from a phone, bind the machine's LAN address
  (`--bind 192.168.1.20:4000`) and open that address on the phone.
- The `/_kit` form is a `GET` to `/_kit/set`. It changes only the in-memory
  preview settings (language, logo, icon and cover, option values), never a file.

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | the theme passes (warnings allowed, unless `--strict`) |
| 1 | the theme is refused, or `--strict` and there is a warning |
| 2 | usage or I/O problem: bad arguments, a path that is missing or unreadable, an output file that exists (`pack` without `--force`), a folder that is not empty or an invalid name (`new`), a missing folder or an address that cannot be bound (`dev`) |

Reports go to stdout; I/O problems print `error: …` on stderr.

## Compatibility

| fp-theme-kit | Theme contract | Featherpost |
|--------------|----------------|-------------|
| 0.1.x | 1 | 0.2.x – 0.4.x |

## Releases

The kit has its own version, in `crates/fp-theme-kit/Cargo.toml`, and its
own [changelog](CHANGELOG.md). A release is tagged `fp-theme-kit-vX.Y.Z`;
the server's tags (`vX.Y.Z`) are separate. There are no prebuilt binaries
yet (they are planned): install from a checkout as above.

## License

AGPL-3.0-only, like the rest of Featherpost (see the repository's
`LICENSE`). The starter theme in `starter/` carries its own copy.
