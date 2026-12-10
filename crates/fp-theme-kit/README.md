# fp-theme-kit

The Featherpost theme kit: a command-line tool, `fptk`, for theme authors.
It starts a new theme from a small starter theme, checks a theme with the
same code the admin runs on an upload (the `fp-theme` library), so a theme
that passes `fptk check` is a theme the admin accepts, and it packs a theme
folder into the zip you upload.

It needs no database, no server and no configuration.

## Install

From a checkout of the Featherpost repository:

```bash
cargo install --locked --path crates/fp-theme-kit
```

This installs the `fptk` binary. `fptk --version` prints the kit's version
and the theme contract it checks against:

```
fp-theme-kit 0.1.0 (theme contract 1)
```

## Commands

### `fptk new <DIR> [--name <NAME>]`

Writes the starter theme into `<DIR>`, which is created (or may exist if
it is empty), then prints the next steps (`cd <DIR>`, `fptk dev .`).

- The theme's name is `--name`, or else the folder's own name. Either way
  it must be a valid theme name (1-40 lowercase letters, digits or `-`),
  and `default` is taken by the built-in theme.
- In `theme.toml` only `name` and `version` (`0.1.0`) change.
- The starter (`crates/fp-theme-kit/starter/`, embedded in the binary) is
  a complete theme with one option of each type, both languages, light and
  dark styles, no web fonts and no script. It is licensed MIT-0: copy and
  relicense it freely.

### `fptk check <PATH> [--json] [--strict]`

Checks a theme folder or a `.zip` file as the admin upload would. A folder
is packed in memory first, exactly as `fptk pack` would pack it, and that
zip is checked. The check stops at the first error, like the upload, and
lists every warning.

- `--json` prints one JSON object (`"format": 1`) instead of the text
  report.
- `--strict` treats warnings (no screenshot, no licence, no readme, a
  missing string, a zip near the size limit) as errors.

The output is byte for byte the output of `featherpost theme check`.

### `fptk pack <DIR> [--out <PATH>] [--force]`

Checks the folder, then writes the zip that was checked as
`<name>-<version>.zip` (from `theme.toml`) and prints
`Wrote <path> (<size>, sha256 <hex>)`. The hash is the one the admin lists
for the installed version.

- `--out` is a folder to write into (default: the current directory), or a
  path ending in `.zip` for the file itself.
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

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | the theme passes (warnings allowed, unless `--strict`) |
| 1 | the theme is refused, or `--strict` and there is a warning |
| 2 | usage or I/O problem: bad arguments, a path that is missing or unreadable, an output file that exists (`pack` without `--force`), a folder that is not empty or an invalid name (`new`) |

Reports go to stdout; I/O problems print `error: …` on stderr.

## Compatibility

| fp-theme-kit | Theme contract | Featherpost |
|--------------|----------------|-------------|
| 0.1.x | 1 | 0.2.x |

## Releases

The kit has its own version, in `crates/fp-theme-kit/Cargo.toml`, and its
own [changelog](CHANGELOG.md). A release is tagged `fp-theme-kit-vX.Y.Z`;
the server's tags (`vX.Y.Z`) are separate. There are no prebuilt binaries
yet: install from a checkout as above.

## License

MIT OR Apache-2.0. The starter theme in `starter/` is a separate work under
MIT-0 (its own `LICENSE`).
