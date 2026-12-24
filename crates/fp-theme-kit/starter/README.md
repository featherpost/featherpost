# Starter theme for Featherpost

A small, complete theme to start your own from. It follows theme contract 1
and passes the same checks as an upload in the admin. It runs no script and
loads nothing from another site. It ships no fonts: it reads the blog's
font settings and falls back to the reader's own system fonts.

## Make it yours

1. Change `name` in `theme.toml` (`fpost-theme new` already did). The
   starter is licensed AGPL-3.0-only, like Featherpost: a theme made from it
   is a changed version, so keep `license = "AGPL-3.0-only"` and `LICENSE`,
   and offer its source to those you give it to. A theme written from
   scratch may use any licence.
2. Edit the templates and `assets/style.css`. Every template starts with a
   comment that lists the variables it reads.
3. Before each upload, raise `version` in `theme.toml`: the admin never
   replaces a version it already has.

## Files

| File | What it is for |
|------|----------------|
| `theme.toml` | Name, version, contract, licence and the four options (one of each type). |
| `locales/en.toml`, `locales/vi.toml` | Every string the theme shows, in English and Vietnamese, with the same keys. |
| `templates/base.html` | The frame every page shares: head, masthead, menu, footer. Uses the `accent`, `width` and `footer_note` options. |
| `templates/index.html` | The home page and the next pages of posts. |
| `templates/post.html` | One post, its preview, and uploaded HTML pages. |
| `templates/about.html` | The About page, with its download or print button. Optional: without it the page uses `post.html`. |
| `templates/tag.html`, `templates/tags.html` | The posts with one tag, and every tag. |
| `templates/search.html` | The search form and its results. |
| `templates/404.html` | Page not found. |
| `templates/_post_item.html` | One row in a list of posts. Uses the `show_reading_time` option. |
| `templates/_paging.html` | Links to newer and older pages. |
| `assets/style.css` | All the styles: light and dark, the post body, the font variables with system fallbacks. |
| `assets/icon.svg` | The page icon, used when the blog has none of its own. |
| `assets/screenshot.png` | The picture on the theme's card in the admin, 1280 × 800. |
| `README.md`, `LICENSE` | This file and the licence. They go into the zip but are never served. |

Replace `assets/screenshot.png` with a picture of your own theme, 1280 × 800
(take it from `fpost-theme dev`). Without it the admin card shows no picture and
`fpost-theme check` warns.

## Workflow

```sh
fpost-theme new my-theme        # this starter, renamed, in a new folder
cd my-theme
fpost-theme dev .               # preview at http://127.0.0.1:4000/ with sample posts
fpost-theme check .             # the admin's own checks; exit 0 means it would install
fpost-theme pack .              # writes my-theme-0.1.0.zip
```

Then upload the zip in the admin under Blog › Theme, preview it and activate it.

## Read more

- [Theme authoring guide](https://github.com/featherpost/featherpost/blob/main/docs/theme-authoring.md):
  the kit's commands and common errors.
- [Theme contract](https://github.com/featherpost/featherpost/blob/main/docs/themes.md):
  every template, variable, helper and rule.
