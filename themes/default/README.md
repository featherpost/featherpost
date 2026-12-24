# Featherpost default theme

The theme every Featherpost blog starts with. It follows theme contract 1,
runs no script and loads nothing from another site. It reads the blog's font
settings, logo, page icon and cover, and has a light and a dark look.

## Make your own from it

The admin's Theme page downloads this theme as `default-copy-<version>.zip`.
The name `default` is kept for the built-in theme, so the copy is already
renamed and can be uploaded as it is.

1. Change `name` in `theme.toml` if you keep more than one copy. The theme is
   licensed AGPL-3.0-only and a copy you change stays under it, so keep
   `license` and `LICENSE`.
2. Edit the templates and `assets/style.css`. `fpost-theme dev <folder>`
   previews every sample page and reloads on change; `fpost-theme check`
   runs the admin's upload checks.
3. Before each upload, raise `version` in `theme.toml`: the admin never
   replaces a version it already has.

## Options

| Key | Type | What it does |
|-----|------|--------------|
| `accent` | colour | Links, buttons and the active menu item. Default ink `#15171c`. |
| `show_toc` | yes/no | The table of contents beside long posts. On by default. |

## Files

| File | What it is for |
|------|----------------|
| `theme.toml` | Name, version, contract, licence and the options. |
| `locales/en.toml`, `locales/vi.toml` | Every string the theme shows, in English and Vietnamese. |
| `templates/base.html` | The frame every page shares: head, masthead, menu, footer. |
| `templates/index.html` | The home page and the next pages of posts. |
| `templates/post.html` | One post, its preview, and uploaded HTML pages. |
| `templates/about.html` | The About page, with its download and print buttons. |
| `templates/tag.html`, `templates/tags.html` | The posts with one tag, and every tag. |
| `templates/search.html` | The search form and its results. |
| `templates/404.html` | Page not found. |
| `templates/_post_item.html`, `templates/_paging.html` | One row of a list of posts; links to newer and older pages. |
| `assets/style.css` | All the styles. |
| `assets/logo.svg` | The page icon when the blog has none of its own, and the mark beside "Featherpost" in the footer. |
| `assets/screenshot.png` | The picture on the theme's card in the admin, 1280 × 800. |
| `README.md`, `LICENSE` | This file and the licence. They go into the zip but are never served. |
