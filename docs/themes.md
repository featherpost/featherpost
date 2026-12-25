# Themes: contract v1

A theme decides how the public blog looks. Featherpost hands it data; the
theme turns that data into HTML with [minijinja](https://docs.rs/minijinja)
templates (Jinja2 syntax). This page is the contract between the two: what a
theme must contain, what each template receives and which helpers it may use.

The built-in `default` theme (`themes/default/`) is embedded in the binary and
always available. Other themes are uploaded as a `.zip` from the admin
(§10) and follow the same contract.

To make a theme, start with the [theme authoring guide](theme-authoring.md):
the theme kit (`fpost-theme`) creates a theme from a starter, previews it with
sample posts, checks it and packs the zip (§11).

## 1. Layout

```
themes/{name}/
├── theme.toml          manifest
├── locales/
│   ├── en.toml         every public string, English
│   └── vi.toml         the same keys, Vietnamese
├── templates/
│   ├── base.html       shared page frame (other templates extend it)
│   ├── index.html      home and /page/{n}
│   ├── post.html       one post (also used by previews)
│   ├── about.html      the About page (optional, see §5)
│   ├── tag.html        posts with one tag
│   ├── tags.html       all tags
│   ├── search.html     search form and results
│   ├── 404.html        page not found
│   └── _*.html         optional partials, included by the templates above
└── assets/             CSS, fonts, images (served with hashed URLs)
```

The starter theme of the theme kit (`crates/fp-theme-kit/starter/`, AGPL-3.0-only)
has exactly this layout, with every template commented and one option of
each type; `fpost-theme new` copies it (§11).

## 2. Manifest

```toml
name = "default"          # 1-40 lowercase letters, digits, '-'; used in asset URLs
version = "1.0.0"         # MAJOR.MINOR.PATCH, digits only, no leading zeros
featherpost = "1"         # theme contract version
license = "AGPL-3.0-only"
```

All four fields are required; other top-level keys are ignored, except
`[[options]]` (below). The name `default` is reserved for the built-in theme.
A theme whose `featherpost` is not `"1"` is refused. Loading also checks that
both catalogs parse and have the same keys, that every template in §1 exists
(`about.html` and the partials are optional) and that every template compiles.
For the built-in theme any failure stops the server at startup.

### Options

A theme may declare up to 30 options that the site owner changes from the
admin. Each is an `[[options]]` table:

```toml
[[options]]
key = "accent"            # a-z first, then a-z, 0-9, '_'; at most 40; unique
type = "color"            # color | select | boolean | text
default = "#15171c"
label = { en = "Accent colour", vi = "Màu nhấn" }

[[options]]
key = "layout"
type = "select"
default = "list"
label = { en = "Layout", vi = "Bố cục" }
choices = [
  { value = "list", label = { en = "List", vi = "Danh sách" } },
  { value = "grid", label = { en = "Grid", vi = "Lưới" } },
]
```

| Type | Value |
|------|-------|
| `color` | `#rrggbb` (stored lowercase) |
| `select` | one of the `value`s of `choices` (2 to 20 choices, values unique, one line of at most 200 characters) |
| `boolean` | `true` or `false` |
| `text` | one line (no control characters) of at most 200 characters; may be empty |

`key`, `type`, `default` and `label` are required, and `label` (and every
choice's label) needs a non-empty `en` and `vi`. `choices` is for `select`
only. Any other field, or a bad declaration, refuses the theme.

Templates read the values as `options.<key>` (§5). A saved value that is no
longer valid, or that a newer version of the theme no longer declares, is
replaced by the default. When a theme is checked with sample data, every
template renders with the defaults and again with every boolean flipped,
every text empty and every select's other choices, so a branch only a
non-default value reaches is checked too.

Values are escaped like any other text, which is not enough inside `<style>`
or a `style` attribute: only put a `color` option there (its value is always
a checked `#rrggbb`), never a `text` option. The built-in theme sets
`<style>:root{--accent:{{ options.accent }}}</style>` and uses
`var(--accent)` for links and accents; its `show_toc` option hides the table
of contents on posts.

## 3. Strings

Every piece of text a theme shows comes from `locales/{en,vi}.toml`: flat
keys, quoted when they contain dots.

```toml
"home.latest" = "Latest posts"
"post.minutes" = "{n} min read"
```

The site language (Blog › Blog info, `en` or `vi`) picks the catalog. There is
no per-reader negotiation: a blog has one language.

## 4. Functions and filters

| Helper | Result |
|--------|--------|
| `t(key, name=value, ...)` | The string for `key` in the site language, with every `{name}` replaced by the value in one pass (a value is never searched for placeholders). A placeholder without a value, or a value no placeholder uses, is a render error. A missing key renders the key itself and is logged once. The result is escaped like any other text. |
| `asset_url(path)` | `/assets/{theme}/{hash8}/{path}` for a file under `assets/`; an unknown path is a render error. |
| `ts\|date` | A stored UTC timestamp as a date in the site time zone and language: `December 2, 2026`, `2 tháng 12, 2026`. |
| `ts\|iso` | The timestamp as RFC 3339 in UTC, for `<time datetime="...">`. Text that is not a timestamp is returned unchanged (as `date` does) and logged once per render; it is never a render error. |

Plus minijinja's built-in filters and tests (`length`, `upper`, `default`,
`escape`, ...).

## 5. Context variables

Every template receives:

| Variable | Content |
|----------|---------|
| `site` | `{ title, description, language, timezone_name, base_url, fonts, logo, icon, cover }`. `language` is `en` or `vi` (use it for `<html lang>`); `base_url` is absolute, without a trailing slash. `description` may be empty. `logo` is `{ url, width, height }` or none: the blog's own logo from Blog › Logo, icon and cover, any aspect ratio (show it next to the title; the default theme draws it 32 px high). `icon` is `{ url, type }` or none: the blog's own page icon, square, at least 180 px (use it for `<link rel="icon">` and `apple-touch-icon`; with none, use the theme's own icon). The logo is never the icon. `cover` is `{ url, width, height, position, share_url }` or none: the blog's wide cover image, landscape, at least 1200 px wide; show it at the top of the front page (`section == "home"`), cropped to a frame lower than the image with `object-fit: cover`, and keep `position` (`top`, `center` or `bottom`) in view; `share_url` is absolute, for the front page's `og:image`. The default theme draws it full width under the header, 300 px high (180 px on phones). All three URLs are same-origin paths that change when the image changes. `fonts` is `{ heading, body, scale }`: the family names the blog owner chose (none for the theme's own font) and the text size (`small`, `normal` or `large`). The server adds the font stylesheet (and a preload of the body font) before the first `</head>` of every page, after your stylesheet, so keep a real `</head>` in `base.html`; a theme can read `--font-heading`, `--font-body` and `--font-scale` when they are set. |
| `nav` | `{ home, posts, tags, search, feed, about }`: the paths `/`, `/posts`, `/tags`, `/search`, `/feed.xml`, and `/about` while the About page is published, else none: show the menu item only when it is set (`{% if nav.about %}`). |
| `section` | The menu section of the current page, for marking the current menu item: `home` (the front page), `posts` (`/posts`, `/page/{n}` and single posts), `tags` (`/tags` and tag pages), `search` or `about` (`/about`); any other page is `home`. The built-in theme sets `aria-current="page"` on the matching link. |
| `canonical` | Absolute URL of the current page. The built-in theme leaves out `<link rel="canonical">` and `og:url` on the 404 page and on previews (`preview` is true); other themes should do the same. |
| `theme_name` | The theme's `name`. |
| `year` | The current year in the site time zone (for the footer). |
| `options` | The theme's options (§2): `{ key: value }` for every option the theme declares, with the saved value or the default. |
| `color_scheme` | The reader's choice between a light and a dark page: `{ current, action, back }` (see "Light and dark" below). `current` is `light`, `dark` or none (no choice yet). `action` is the address the button's form posts to, none on previews (their policy sends no form): show the button only when it is set. `back` is the path of the current page (`/` on the 404 page). |

Optional values (marked `?`) are always present and are `none` when absent,
so test them with `{% if x %}`.

Shared shapes:

- `PostItem { title, summary, url, published_at, reading_minutes, tags: [TagRef], kind, html?, cover? }`
- `kind` is `text` (a post written in the editor) or `html` (an uploaded HTML page). `html` is
  `{ url, mode }` for an HTML post and none otherwise: `url` is the address of the page
  itself (the one its frame loads: the public address, or on a preview the signed preview
  address), `mode` is `embedded` or `fullscreen`. An HTML post without a summary has the start of
  its page's text (at most 300 characters) as `summary` in lists; its `reading_minutes` counts
  the page's words. Both come from the first 100 000 characters of the entry page's text
  (script, style and the like left out), read once at upload, so a very long page counts short.
- `cover` is the post's cover image, `Cover { url, width, height, alt, srcset, share_url }`, or
  none. `url` is the original image (`/media/…`, same-origin), `width` and `height` its displayed
  size in pixels (print them, so the page does not jump while it loads), `alt` the image's
  description from the library (may be empty). `srcset` lists the smaller WebP copies (640, 1280,
  1920 px wide, those narrower than the original) then the original, as `<url> <width>w`; it is
  empty while they are being made and for an image 640 px wide or less, so test it before printing
  `srcset` and `sizes`. `share_url` is absolute: the 1280 px copy when there is one, else the
  original; use it for `<meta property="og:image">`. The built-in theme shows the cover above the
  post's title (`loading="eager" fetchpriority="high"`, `sizes="(max-width: 760px) 100vw, 760px"`)
  and as a small picture in lists (`loading="lazy"`, `sizes="160px"`), and sets `og:image` on the
  post page. The writer chooses the cover in the editor's post settings.
- `TagRef { name, slug, url }`
- `TagCount { name, slug, url, count }`
- `PostLink { title, slug, url }`
- `Heading { level, id, text }` (`level` is 2 or 3; `id` matches the heading's `id` in `body_html`)
- `Page { number, total_pages, newer_url?, older_url? }`

**Light and dark.** A theme with both pages lets the reader pick one with a
button, without a script: a form that posts `scheme` (`light` or `dark`) and
`back` to `color_scheme.action`. The server keeps the choice in a cookie of
that browser for a year and returns to `back`, where `color_scheme.current` now holds it.
The theme applies it; the server adds nothing to the page, so a theme that
does not read the variable looks the same whatever the cookie says.

```html
<html lang="{{ site.language }}"{% if color_scheme.current %} class="{{ color_scheme.current }}"{% endif %}>
…
{% if color_scheme.action %}<form action="{{ color_scheme.action }}" method="post">
<input type="hidden" name="back" value="{{ color_scheme.back }}">
{% if color_scheme.current != "dark" %}<button class="to-dark" name="scheme" value="dark">{{ t('scheme.dark') }}</button>{% endif %}
{% if color_scheme.current != "light" %}<button class="to-light" name="scheme" value="light">{{ t('scheme.light') }}</button>{% endif %}
</form>{% endif %}
```

Without a choice the server does not know what the device prefers, so a theme
that follows the device prints both buttons and hides one in CSS:

```css
:root { color-scheme: light dark; }          /* colours use light-dark() */
:root.light { color-scheme: light; }
:root.dark { color-scheme: dark; }
:root:not(.dark) .to-light { display: none; }
@media (prefers-color-scheme: dark) {
  :root:not(.light, .dark) .to-light { display: inline-flex; }
  :root:not(.light, .dark) .to-dark { display: none; }
}
```

The built-in theme is light until the reader presses the button, so it prints
one. Servers before this variable (v0.4.0-rc.10 and older) stop at an undefined name: a
theme that must also run there tests `color_scheme is defined` first.

Per template:

| Template | Variables |
|----------|-----------|
| `index.html` | `posts: [PostItem]`, `lead: PostItem?` (page 1 only: the newest post, not repeated in `posts`), `page: Page`, `tags: [TagCount]` |
| `post.html` | `post { title, summary, slug, url, published_at, body_html, tags: [TagRef], outline: [Heading], reading_minutes, kind, html?, cover? }` (`cover` as in `PostItem`), `older: PostLink?`, `newer: PostLink?`, `preview: bool` (true on a preview link: show a banner) |
| `about.html` (optional) | `post` as in `post.html` (`slug` is empty, `url` is `/about`, `tags` is empty, no `cover`), `preview: bool`, `about: { button: { kind, url?, label?, size_bytes?, updated_at? }, print: { url? }? }` |
| `tag.html` | `tag { name, slug }`, `posts: [PostItem]`, `page: Page` |
| `tags.html` | `tags: [TagCount]` |
| `search.html` | `query` (may be empty: show the form only), `posts: [PostItem]` where each item also has `title_marks` and `summary_marks: [{ text, marked }]` (the text in pieces, the words matching the query marked, ignoring case and accents), `page: Page`, `total` |
| `404.html` | nothing extra |

`/search` pages are never cached. Print `title_marks`/`summary_marks` piece by piece (`<mark>` around marked ones) so every piece is escaped; never join them with `safe`. `query` is defined on the search page only: test it with `is defined` in `base.html`. Headings: the page title is the only `h1`,
so a list of posts under it uses `h2` for each row title (the built-in
`_post_item.html` partial reads `row_level`, default 3 for rows under an `h2`
section such as the home page's "Latest posts").

HTML posts: `post.html` renders only embedded ones (a full-screen one gets a bare page built by
the server, outside the theme). Their `body_html` is the frame the server built (the page in a
sandboxed `<iframe>` inside `<div class="fp-html-frame">`, then a small inline script that sets the
frame's height); print it with `|safe` as for any post, and give `.fp-html-frame iframe` a width
and a default height (the built-in theme: `width: 100%; height: 80vh`; without such a rule the
browser's default frame is 300 × 150 px until the script sets the height, and the width stays
narrow). The script then sets the frame's height (inline `style`) to the page's own height,
300–20 000 px, so the frame grows and shrinks with its content and needs no scroll bar. Limits:
content positioned against the viewport is not measured; a page styled `html, body { height: 100% }`
never shrinks the frame below its current height (at first the default height you give it, as
above); content sized in viewport units taller than `100vh` grows with the frame, so the frame
grows to the 20 000 px clamp and the page scrolls inside it. `outline`
is empty. A theme may link to `post.html.url` to open the page on its own: the built-in theme
prints `<p class="html-fullscreen-link"><a class="html-fullscreen" href="{{ post.html.url }}">`
with the `post.fullscreen` string ("Open full screen") under the frame. Only pages showing an
HTML post allow that one script, by its hash; a theme cannot add scripts of its own there either.
The class name `fp-html-frame` (on the frame's `<div>`) is part of contract v1.

The About page (`/about`) shows its buttons for readers. `about.button.kind` is `pdf` (the owner
uploaded a PDF: `url` is `/about/cv.pdf`, which downloads it, `size_bytes` is its size and
`updated_at` when it was uploaded) or `print` (`url` is `/about/print`, the page's print version:
open it in a new tab, with `rel="noopener"`). `size_bytes` and `updated_at` are none for `print`;
`url` is none in a preview: show the button without an `href`. `label` is the download button's
text the owner chose (at most 40 characters, the PDF may be a CV, a portfolio or anything else),
none for `print` or when the owner left it empty: then use your own string. With a PDF,
`about.print` is the second button, to the print version (`url` as for a `print` button, none in a
preview); without a PDF it is none. Label the rest with your own strings (the built-in theme:
`about.download` "Download PDF", `about.print`, `about.print_page` "Print page", `about.updated`,
and `nav.about` for the menu).
When the page is an uploaded HTML page (`post.html` is set) its own heading is inside the frame, so
the built-in theme uses the `nav.about` string as the `h1` instead of `post.title`; the page is
always embedded, whatever its display mode. `published_at` and `reading_minutes` are there but an
About page has no use for them.

A theme without `about.html` still works: the page is rendered with `post.html` (no tags and no
neighbours) and the server puts the button at the start of `post.body_html`, as
`<p class="fp-about-action"><a href="…">…</a></p>`, labelled in the site language; with a PDF the
`<p>` holds two links, the download (with the owner's text, if any) and the print version. The class name
`fp-about-action` is part of contract v1, so such a theme can style it. The menu item is the
theme's own: it is missing until `base.html` uses `nav.about`.

Timestamps (`published_at`) are UTC strings: pass them through `date` or
`iso`, never print them raw.

## 6. Escaping

Auto-escaping is on for every `.html` template. `post.body_html` is the only
value already sanitised (by the renderer and ammonia; for an HTML post, built by the server)
and the only one a theme
may print with `|safe`. Never mark site titles, post titles, summaries, tag
names or the search query safe.

Using a variable the context does not have is an error (strict undefined
mode), not an empty string. This catches typos in the built-in theme.

## 7. Assets

Files under `assets/` are served at `/assets/{theme}/{hash8}/{path}`, where
`hash8` is the first 8 hex characters of the SHA-256 of the file. Responses
carry `Cache-Control: public, max-age=31536000, immutable`; a wrong hash or an
unknown path is a 404. Always build asset links with `asset_url()`.

Allowed file types: `.css`, `.woff2`, `.svg`, `.png`, `.jpg`, `.webp`, `.txt`. In a stylesheet
a reference such as `url("fonts/x.woff2")`, `url('fonts/x.woff2')` or
`url(fonts/x.woff2)` (path relative to `assets/`) is rewritten to the hashed
URL when the theme loads, so fonts and images are cached forever too.
`data:`, `http(s):`, `//` and `#` references are left alone.

Fonts are self-hosted; a theme must not load anything from another origin.

### Fonts

The server provides the fonts, not the theme. The blog owner picks a heading
font, a body font and a text size in Blog › Fonts, from ten families built
into the server: Literata, Be Vietnam Pro, Lora, Noto Serif, Inter, Source
Serif 4, Merriweather, Playfair Display, Montserrat and Nunito (each in the
`latin`, `latin-ext` and `vietnamese` subsets, with its SIL Open Font License
file at `/fonts/OFL-<family>.txt`).

Before the first `</head>` of every page it renders (after the theme's
stylesheet) the server inserts a preload of the body font's regular face (only
when a body font is chosen) and `<link rel="stylesheet"
href="/fonts/fonts.css?v=...">`. That stylesheet declares an `@font-face` for
every face, a class per family (`.font-literata`, `.font-be-vietnam-pro`, ...)
for the fonts an author picks inside a post, and a `:root` block with three
variables. A variable exists only when the owner chose something:

| Variable | Value | Use it for |
|---|---|---|
| `--font-heading` | a family and its fallback stack | post titles (article and lists) and headings inside a post |
| `--font-body` | a family and its fallback stack | article text, excerpts, the lead paragraph, quotes |
| `--font-scale` | `0.9375` (small) or `1.125` (large) | multiply the size of everything inside the post text; absent means normal |

Always give a fallback: `font-family: var(--font-heading, Georgia, serif)`
and `font-size: calc(19px * var(--font-scale, 1))`. When the owner picks
"Theme default", the variable is absent and the fallback, your own font choice,
applies. The same values are in `site.fonts` for templates.

Leave the interface alone: the site name, the menu, dates, buttons and the
footer keep the theme's own UI font, and page chrome does not scale with
`--font-scale`.

Do not ship `@font-face` rules or woff2 files for the catalog families, and do
not define the `.font-*` classes: the server's stylesheet loads after yours and
already does both. A theme can still ship its own font files for a font outside
the catalog. If `base.html` has no `</head>`, the server cannot add the
stylesheet, the owner's choices do nothing, and `fpost-theme check` (also
`fpost theme check`) warns with `no_head_end`, and the admin shows the same warning after the
upload. Post bodies mark an author's font choice
with one of these classes (`font-inter`, `font-source-serif-4`, ...).

## 8. Previews

`/preview/{token}` renders the post's newest text (autosave included) through
`post.html` with `preview: true`, in the site language, so a theme shows its
banner (`preview.banner`) and the author sees the real page. There are no
neighbours (`older` and `newer` are `none`) and `published_at` is the
publication time, or the current time for a post not published yet. Previews
are never cached, carry no `ETag`, and send `no-store`,
`X-Robots-Tag: noindex, nofollow` and `Referrer-Policy: no-referrer`. Their
Content Security Policy is stricter than the public one: it allows the theme's
own styles, fonts and images but no scripts ([security](security.md#46-response-headers)).
A preview of an HTML post frames a signed, short-lived address of its current version (whatever
its status) and its policy also allows that frame and, when embedded, the height script.
A preview of the About page uses `about.html` (§5), with a button that leads nowhere.

## 9. Limits (rendering)

- **Fuel:** a render may run at most 2 000 000 template instructions (enough for a
  tag list of 10 000 tags or a table of contents of 2 000 headings). A theme
  that loops past that fails the request instead of holding a worker.
- **No scripts (contract v1):** themes ship no JavaScript. Templates contain no
  `<script>` element and no `on*` attribute; the public Content Security
  Policy (`script-src 'none'`) blocks all script on public pages anyway. Interactive bits (the mobile menu) use HTML
  such as `<details>`/`<summary>`. Uploads enforce this (§10).

## 10. Uploading, installing and switching

Themes are managed in the admin under Blog › Theme (`/admin/blog/theme`; the old `/admin/themes` redirects there).

### Zip rules

A theme is a `.zip` of the layout in §1.

- **Size:** at most 20 MiB uploaded, 500 entries, 50 MiB unpacked in total; an
  entry that unpacks to more than 100 times its compressed size is refused.
- **Paths:** no absolute path, no `..`, no `\`, no NUL byte, no symbolic link
  or device; names are normalised to NFC. If every entry sits under one
  top-level folder, that folder is stripped, so zipping the theme folder
  itself works. `__MACOSX/` and `.DS_Store` are ignored.
- **Allowed files:** `theme.toml`; `locales/en.toml` and `locales/vi.toml`;
  `templates/**/*.html`; `assets/**` with the extensions of §7; top-level
  `README*` and `LICENSE*` (accepted, never loaded or served). Any other file
  is refused and the message names its path.
- **Asset paths:** only letters, digits, `.`, `_`, `-` and `/`; a path may not
  be both a file and a folder (`assets/x.css` and `assets/x.css/y.png`).
- **No scripts:** a `.js` file anywhere is refused. So is a template with
  `<script` (any case) or an event-handler attribute: `on`, ASCII letters,
  optional spaces and `=`, right after whitespace, a quote or `/` inside a tag
  (`onclick=`, `ONLOAD =`). This is a source check to keep themes honest; the
  public `script-src 'none'` policy is what actually stops scripts.
- **Name and version:** the name is 1-40 lowercase letters, digits or `-`;
  `default` is reserved for the built-in theme. The version is
  `MAJOR.MINOR.PATCH`, digits only, no leading zeros.
- **Versions are immutable:** uploading a `(name, version)` that is installed
  is refused (`error.theme_exists`); raise the version in `theme.toml`.
- **Downloading:** "Download .zip" on each theme in Blog › Theme gives the
  installed files back as a zip, to change them or install them on another
  blog. The built-in theme comes renamed `default-copy` (the name `default`
  is reserved), so it is a starting point you can upload as it is; it ships
  its screenshot, `README.md` and `LICENSE`, so the upload warns about none.
- **Checks:** the manifest, catalogs, templates and options (§2) are checked,
  then every template is rendered with sample data in both English and
  Vietnamese (options at their defaults and varied, §2); the samples include
  a text post, an embedded HTML post (`kind` `html`, `post.html` set) and an
  HTML item in the lists, and, when the theme has `about.html`, the About
  page as text with a PDF, as HTML without one and as a preview. A theme
  that fails is not installed; nothing is left on disk.
- **The same checks outside the admin:** the upload, `fpost theme
  check` and `fpost-theme check` all run one function, `check_zip` of the
  `fp-theme` library (`crates/fp-theme`). The two commands check a folder by
  packing it in memory and checking that zip, so a theme they pass is a
  theme the upload accepts, and they print the same report (§11).

### The theme store

Blog › Theme › Theme store (`/admin/themes/store`) lists the themes published
by [featherpost/themes](https://github.com/featherpost/themes). "Install"
downloads the newest version whose `contract` this server supports, compares
it with the signed index and installs it through the checks above, inactive.
`THEME_STORE=off` removes the page.

### Installed themes

An accepted theme is unpacked to `DATA_DIR/themes/<name>/<version>/` and
listed in the `themes` table (name, version, size, file count, SHA-256 of the
zip, who and when). Several versions of one name live side by side. The
built-in theme has no row.

- **Activate** makes one version live at once, without a restart: it stores
  `active_theme` (`default` or `name@version`), swaps the theme, clears the
  page cache and audits it.
- **Roll back** by activating an older version.
- **Delete** removes an installed version that is not active (the built-in
  theme and the active version are refused). Deleting the last version of a
  name also removes its saved options.
- **Options** are saved for the active theme under `theme_options.<name>`,
  shared by every version of that name (§2).
- **Screenshot:** an optional `assets/screenshot.png` shows on the theme's
  card; the admin serves it at `GET /admin/themes/{key}/screenshot.png`.

### Fallback

If the active theme cannot be loaded at startup (files missing or no longer
passing the checks), the error is logged (theme, file, reason) and the
built-in theme is served. The `active_theme` setting is kept, so fixing the
files and restarting brings the theme back, and Blog › Theme shows a
warning meanwhile. If a page fails to render with an uploaded theme at run
time (it passed the sample render but a real page breaks), that request is
rendered with the built-in theme and its default options instead, and the
failure is logged once per theme and template; there is never a 500 loop.

### Preview

The Preview button on an installed theme (or the built-in one) sends the
admin to the public host with a signed link valid for 30 minutes
(`/preview/theme/{token}`). The link sets the cookie `fp_theme_preview` and
opens `/`. For that browser only, the whole public site (home, posts, tags,
search, 404) then renders in the previewed theme with its saved options and a
banner with an exit link (`/preview/theme/exit`, which clears the cookie).
Activating a theme ends every preview started before it, so the admin sees
the theme just activated.
Preview pages are never cached and carry `no-store` and `noindex`. Other
visitors keep seeing the active theme. Details: [security](security.md#42-sessions-and-cookies).

Only one preview theme is kept in memory. If two browsers preview different
themes at the same time, they can evict each other's assets until the page is
reloaded.

### Theme assets

Every theme asset response, the built-in theme's included, carries
`X-Content-Type-Options: nosniff` and
`Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; font-src 'self'`,
so an SVG with a script cannot run.

## 11. Tools

The theme kit, `fpost-theme` (crate `crates/fp-theme-kit`), is a separate binary
for theme authors; the server keeps only `fpost theme check`. Install
it with `cargo install --locked --path crates/fp-theme-kit` from a checkout
(prebuilt binaries are planned). The workflow, examples and common errors
are in the [theme authoring guide](theme-authoring.md). Every command exits
`0` when the theme passes, `1` when it is refused (or `--strict` and there
is a warning) and `2` on a usage or I/O problem.

**`fpost-theme new <dir> [--name N]`** writes the starter theme into a new or empty
folder, with `name` set to the folder's name (or `N`) and `version` to
`0.1.0`.

**`fpost-theme dev <dir> [--bind A] [--lang en|vi]`** serves every sample page at
the path it stands for on a blog (`/`, `/posts/kitchen-sink`, `/tags`, …),
by default at `http://127.0.0.1:4000/`, with the public site's security
headers. It checks the folder again after a change and shows an error page
that reloads itself until the theme passes. `/_kit` sets the language,
the logo, icon and cover placeholders and the option values, in memory only. It
uses sample data only and writes nothing.

**`fpost-theme check <dir|zip> [--json] [--strict]`** and **`fpost theme
check <dir|zip> [--json] [--strict]`** run the upload's checks (§10) and
print the same report, as text (`path:line: message`) or JSON. The check
stops at the first error, as the upload does; warnings (no screenshot, no
licence, no readme, a missing string, a template without `</head>`, a zip
near the size limit) are
listed in full. `--strict` turns warnings into a refusal. The server's
command also runs from the Docker image (from v0.2)
(`docker run --rm -v "$PWD/my-theme:/theme:ro" ghcr.io/featherpost/featherpost:0.4.0-rc.10 theme check /theme`).

**`fpost-theme pack <dir> [--out P] [--force]`** checks the folder and writes the
zip it checked as `<name>-<version>.zip`: deterministic (same files, same
bytes), files only with no top folder, written atomically. An existing file
is kept unless `--force`.
