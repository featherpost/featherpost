// The formatting toolbar: built into #toolbar, one control per command.
// Controls marked `more` sit behind the "More" button on phones.
import { parseVideoUrl } from "./nodes/embed.js";
import { CALLOUT_KINDS } from "./nodes/callout.js";

/** The font menu: the default first, then each family the page lists. */
export function fontOptions(names, defaultLabel) {
  const list = Array.isArray(names) ? names.filter((n) => typeof n === "string") : [];
  return [["", defaultLabel], ...list.map((n) => [n, n])];
}
/** The families the page offers (`data-fonts` on the toolbar element). */
function fontsOf(root) {
  try {
    return JSON.parse(root.dataset?.fonts ?? "[]");
  } catch {
    return [];
  }
}
export const TEXT_COLORS = ["#15171c", "#5d6270", "#b4231a", "#b85c00", "#1d6b4a", "#2448a8", "#6b3fa0", "#a1306b"];
export const HIGHLIGHTS = ["#fdf0c4", "#d9f2e4", "#dde7fb", "#fbe0e0"];
/** The spoken name of each palette colour: catalog key `editor.color_<name>`. */
export const COLOR_NAMES = {
  "#15171c": "black",
  "#5d6270": "grey",
  "#b4231a": "red",
  "#b85c00": "orange",
  "#1d6b4a": "green",
  "#2448a8": "blue",
  "#6b3fa0": "purple",
  "#a1306b": "pink",
  "#fdf0c4": "yellow",
  "#d9f2e4": "green",
  "#dde7fb": "blue",
  "#fbe0e0": "pink",
};

/** An `aria-describedby` value with `id` first, added only once. */
export function withId(current, id) {
  const ids = String(current ?? "").split(/\s+/).filter((x) => x && x !== id);
  return [id, ...ids].join(" ");
}

/**
 * How `render::doc::link_kind` classifies an address: "external" for
 * http(s)://…, "other" for mailto:, `/path` (not `//` or `/\`) and
 * `#fragment`, null for anything it drops.
 */
export function linkKind(href) {
  const url = String(href).trim();
  // Browsers drop tabs and newlines inside URLs, so none is allowed.
  if (/[\u0000-\u001f\u007f-\u009f]/.test(url)) return null;
  if (url.startsWith("#")) return "other";
  if (url.startsWith("/")) return url.startsWith("//") || url.startsWith("/\\") ? null : "other";
  const colon = url.indexOf(":");
  if (colon < 0) return null;
  const scheme = url.slice(0, colon).toLowerCase();
  if (scheme === "http" || scheme === "https") {
    return url.slice(colon).startsWith("://") && url.length > colon + 3 ? "external" : null;
  }
  return scheme === "mailto" ? "other" : null;
}

/** Link addresses `render::doc` keeps. */
export function linkAllowed(href) {
  return linkKind(href) !== null;
}

/** A stored original, as `render::media_url::parse_media_url` reads it
 * (variants such as `-640.webp` are never content). */
const MEDIA_SRC = /^\/media\/([0-9a-f]{2})\/([0-9a-f]{64})\.(png|jpg|gif|webp)$/;

/**
 * Image addresses `render::doc` keeps (after trimming): http:// or
 * https://, or exactly `/media/<aa>/<sha256>.<ext>` with `<aa>` the first
 * two characters of the hash.
 */
export function imageAllowed(src) {
  const url = String(src).trim();
  if (linkKind(url) === "external") return true;
  const m = MEDIA_SRC.exec(url);
  return !!m && m[2].startsWith(m[1]);
}

const ICONS = {
  color: "M4 20h16M7 16l5-12 5 12M9 12h6",
  highlight: "M9 11l-5 5v3h3l5-5M9 11l6-6 4 4-6 6M9 11l4 4",
  alignLeft: "M4 6h16M4 10h10M4 14h16M4 18h10",
  alignCenter: "M4 6h16M7 10h10M4 14h16M7 18h10",
  alignRight: "M4 6h16M10 10h10M4 14h16M10 18h10",
  alignJustify: "M4 6h16M4 10h16M4 14h16M4 18h16",
  bulletList: "M9 6h11M9 12h11M9 18h11M4.5 6h.01M4.5 12h.01M4.5 18h.01",
  orderedList: "M10 6h10M10 12h10M10 18h10M4 4h1v4M4 8h2M4 14h2l-2 3h2",
  quote: "M6 17h3l2-4V7H5v6h3M14 17h3l2-4V7h-6v6h3",
  code: "M8 8l-4 4 4 4M16 8l4 4-4 4M14 5l-4 14",
  table: "M4 4h16v16H4zM4 10h16M4 15h16M10 4v16",
  link: "M10 14a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-1 1M14 10a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l1-1",
  image: "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM21 15l-5-5L5 21M8.5 10a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z",
  video: "M3 6h12v12H3zM15 10l6-3v10l-6-3",
  callout: "M4 5h16v11H9l-5 4zM12 8v3M12 13.5h.01",
  hr: "M3 12h18",
  undo: "M9 14L4 9l5-5M4 9h11a5 5 0 0 1 0 10h-3",
  redo: "M15 14l5-5-5-5M20 9H9a5 5 0 0 0 0 10h3",
  more: "M4.5 12a1.5 1.5 0 1 0 3 0 1.5 1.5 0 1 0-3 0zM10.5 12a1.5 1.5 0 1 0 3 0 1.5 1.5 0 1 0-3 0zM16.5 12a1.5 1.5 0 1 0 3 0 1.5 1.5 0 1 0-3 0z",
};

const SVG = "http://www.w3.org/2000/svg";

function icon(name) {
  const svg = document.createElementNS(SVG, "svg");
  for (const [k, v] of Object.entries({
    class: "icon",
    width: "18",
    height: "18",
    viewBox: "0 0 24 24",
    fill: "none",
    stroke: "currentColor",
    "stroke-width": "2",
    "stroke-linecap": "round",
    "stroke-linejoin": "round",
    "aria-hidden": "true",
  })) {
    svg.setAttribute(k, v);
  }
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", ICONS[name]);
  svg.append(path);
  return svg;
}

/** A small element builder: el("button", {type: "button"}, child, …). */
export function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === false || v == null) continue;
    if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v === true ? "" : v);
  }
  for (const child of children) {
    if (child != null) node.append(child);
  }
  return node;
}

let uid = 0;

/**
 * A modal form in a <dialog>. Resolves with the field values, or null when
 * cancelled. `validate(values)` returns an error message or null.
 */
export function ask(t, { title, fields, submit, validate }) {
  return new Promise((resolve) => {
    const id = `tb-dialog-${++uid}`;
    let result = null;
    const error = el("p", { class: "field-error", id: `${id}-error`, role: "alert", hidden: true });
    const inputs = fields.map((f, i) => {
      const input = el("input", {
        id: `${id}-${i}`,
        type: f.type ?? "text",
        value: f.value ?? "",
        autocomplete: "off",
        spellcheck: "false",
        "aria-describedby": f.hint ? `${id}-${i}-hint` : null,
      });
      return { f, input };
    });
    const form = el(
      "form",
      { method: "dialog", class: "tb-dialog-form", novalidate: true },
      el("h2", { id: `${id}-title` }, title),
      ...inputs.map(({ f, input }, i) =>
        el(
          "div",
          { class: "field" },
          el("label", { for: input.id }, f.label),
          input,
          f.hint ? el("span", { class: "hint", id: `${id}-${i}-hint` }, f.hint) : null,
        ),
      ),
      error,
      el(
        "div",
        { class: "tb-dialog-actions" },
        el("button", { class: "button", type: "button", value: "cancel", onclick: () => dialog.close() }, t("tb_cancel")),
        el("button", { class: "button button-primary", type: "submit", value: "ok" }, submit),
      ),
    );
    const dialog = el("dialog", { class: "tb-dialog", "aria-labelledby": `${id}-title` }, form);
    form.addEventListener("submit", (event) => {
      const values = Object.fromEntries(inputs.map(({ f, input }) => [f.name, input.value.trim()]));
      const message = validate ? validate(values) : null;
      if (message) {
        event.preventDefault();
        error.textContent = message;
        error.hidden = false;
        inputs[0].input.setAttribute("aria-invalid", "true");
        inputs[0].input.setAttribute("aria-describedby", withId(inputs[0].input.getAttribute("aria-describedby"), error.id));
        inputs[0].input.focus();
        return;
      }
      result = values;
    });
    dialog.addEventListener("close", () => {
      dialog.remove();
      resolve(result);
    });
    document.body.append(dialog);
    dialog.showModal();
  });
}

/** Build the toolbar into `root` for `editor`. `t(key, vars)` looks up
 * `editor.*` strings. `openImage()` opens the page's image dialog and
 * returns false when there is none (then a plain address form asks). */
export function mountToolbar(root, editor, t, { openImage } = {}) {
  const updaters = [];
  const panels = [];
  const chain = () => editor.chain().focus();

  function button({ label, icon: name, text, cls, more, run, active, enabled }) {
    const b = el(
      "button",
      { type: "button", class: `tb-button${cls ? ` ${cls}` : ""}`, "aria-label": label, title: label, "data-more": more },
      name ? icon(name) : el("span", { "aria-hidden": "true" }, text),
    );
    b.addEventListener("mousedown", (e) => e.preventDefault());
    b.addEventListener("click", () => run());
    if (active) b.setAttribute("aria-pressed", "false");
    updaters.push(() => {
      if (active) b.setAttribute("aria-pressed", String(!!active()));
      if (enabled) b.disabled = !enabled();
    });
    return b;
  }

  function select({ label, more, options, value, onchange }) {
    const s = el(
      "select",
      { class: "tb-select", "aria-label": label, title: label, "data-more": more },
      ...options.map(([v, text]) => el("option", { value: v }, text)),
    );
    s.addEventListener("change", () => onchange(s.value));
    updaters.push(() => {
      const v = value();
      s.value = v;
      if (s.value !== v) s.selectedIndex = -1;
    });
    return s;
  }

  /** A button that opens a small panel of buttons. */
  function menu({ label, icon: name, more, items, active }) {
    const panelId = `tb-panel-${++uid}`;
    const toggle = button({ label, icon: name, more, run: () => (panel.hidden ? open() : close()) });
    toggle.classList.add("tb-menu-button");
    if (active) updaters.push(() => toggle.classList.toggle("is-active", !!active()));
    toggle.setAttribute("aria-expanded", "false");
    toggle.setAttribute("aria-controls", panelId);
    const panel = el("div", { class: "tb-panel", id: panelId, role: "group", "aria-label": label, hidden: true });
    for (const item of items) {
      const b = item.swatch
        ? el("button", { type: "button", class: "tb-swatch", "aria-label": item.label, title: item.label })
        : el("button", { type: "button", class: "tb-panel-item" }, item.label);
      if (item.swatch) b.style.background = item.swatch;
      b.addEventListener("mousedown", (e) => e.preventDefault());
      b.addEventListener("click", () => {
        close(false);
        item.run();
      });
      if (item.active) updaters.push(() => b.setAttribute("aria-pressed", String(!!item.active())));
      if (item.enabled) updaters.push(() => (b.disabled = !item.enabled()));
      panel.append(b);
    }
    document.body.append(panel);

    function open() {
      for (const p of panels) p.close(false);
      panel.hidden = false;
      toggle.setAttribute("aria-expanded", "true");
      const r = toggle.getBoundingClientRect();
      const h = panel.offsetHeight;
      const w = panel.offsetWidth;
      const below = r.bottom + 4 + h <= window.innerHeight;
      panel.style.top = `${below ? r.bottom + 4 : Math.max(4, r.top - 4 - h)}px`;
      panel.style.left = `${Math.max(4, Math.min(r.left, window.innerWidth - w - 4))}px`;
      panel.querySelector("button:not([disabled])")?.focus();
    }
    function close(refocus = true) {
      if (panel.hidden) return;
      panel.hidden = true;
      toggle.setAttribute("aria-expanded", "false");
      if (refocus) toggle.focus();
    }
    panel.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        close();
      }
    });
    panels.push({ close, panel, toggle });
    return toggle;
  }

  const isAlign = (a) => editor.isActive({ textAlign: a });

  const controls = [
    select({
      label: t("tb_block"),
      options: [
        ["p", t("tb_paragraph")],
        ["h2", t("tb_heading2")],
        ["h3", t("tb_heading3")],
      ],
      value: () => {
        for (const level of [2, 3, 4]) if (editor.isActive("heading", { level })) return `h${level}`;
        return "p";
      },
      onchange: (v) => (v === "p" ? chain().setParagraph().run() : chain().setHeading({ level: Number(v.slice(1)) }).run()),
    }),
    select({
      label: t("tb_font"),
      more: true,
      options: fontOptions(fontsOf(root), t("tb_font_default")),
      value: () => editor.getAttributes("textStyle").fontFamily ?? "",
      onchange: (v) => (v ? chain().setFontFamily(v).run() : chain().unsetFontFamily().run()),
    }),
    button({ label: t("tb_bold"), text: "B", cls: "tb-bold", run: () => chain().toggleBold().run(), active: () => editor.isActive("bold") }),
    button({ label: t("tb_italic"), text: "I", cls: "tb-italic", run: () => chain().toggleItalic().run(), active: () => editor.isActive("italic") }),
    button({ label: t("tb_underline"), text: "U", cls: "tb-underline", run: () => chain().toggleUnderline().run(), active: () => editor.isActive("underline") }),
    button({ label: t("tb_strike"), text: "S", cls: "tb-strike", more: true, run: () => chain().toggleStrike().run(), active: () => editor.isActive("strike") }),
    menu({
      label: t("tb_color"),
      icon: "color",
      more: true,
      active: () => !!editor.getAttributes("textStyle").color,
      items: [
        ...TEXT_COLORS.map((c) => ({
          swatch: c,
          label: t(`color_${COLOR_NAMES[c]}`),
          run: () => chain().setColor(c).run(),
          active: () => editor.isActive("textStyle", { color: c }),
        })),
        { label: t("tb_color_reset"), run: () => chain().unsetColor().run() },
      ],
    }),
    menu({
      label: t("tb_highlight"),
      icon: "highlight",
      more: true,
      active: () => editor.isActive("highlight"),
      items: [
        ...HIGHLIGHTS.map((c) => ({
          swatch: c,
          label: t(`color_${COLOR_NAMES[c]}`),
          run: () => chain().setHighlight({ color: c }).run(),
          active: () => editor.isActive("highlight", { color: c }),
        })),
        { label: t("tb_highlight_none"), run: () => chain().unsetHighlight().run() },
      ],
    }),
    button({ label: t("tb_align_left"), icon: "alignLeft", more: true, run: () => chain().unsetTextAlign().run(), active: () => !["center", "right", "justify"].some(isAlign) }),
    button({ label: t("tb_align_center"), icon: "alignCenter", more: true, run: () => chain().setTextAlign("center").run(), active: () => isAlign("center") }),
    button({ label: t("tb_align_right"), icon: "alignRight", more: true, run: () => chain().setTextAlign("right").run(), active: () => isAlign("right") }),
    button({ label: t("tb_align_justify"), icon: "alignJustify", more: true, run: () => chain().setTextAlign("justify").run(), active: () => isAlign("justify") }),
    button({ label: t("tb_bullet_list"), icon: "bulletList", run: () => chain().toggleBulletList().run(), active: () => editor.isActive("bulletList") }),
    button({ label: t("tb_ordered_list"), icon: "orderedList", run: () => chain().toggleOrderedList().run(), active: () => editor.isActive("orderedList") }),
    button({ label: t("tb_quote"), icon: "quote", run: () => chain().toggleBlockquote().run(), active: () => editor.isActive("blockquote") }),
    button({ label: t("tb_code_block"), icon: "code", run: () => chain().toggleCodeBlock().run(), active: () => editor.isActive("codeBlock") }),
    menu({
      label: t("tb_table"),
      icon: "table",
      more: true,
      active: () => editor.isActive("table"),
      items: [
        { label: t("tb_table_insert"), run: () => chain().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run(), enabled: () => !editor.isActive("table") },
        { label: t("tb_table_add_row"), run: () => chain().addRowAfter().run(), enabled: () => editor.can().addRowAfter() },
        { label: t("tb_table_delete_row"), run: () => chain().deleteRow().run(), enabled: () => editor.can().deleteRow() },
        { label: t("tb_table_add_column"), run: () => chain().addColumnAfter().run(), enabled: () => editor.can().addColumnAfter() },
        { label: t("tb_table_delete_column"), run: () => chain().deleteColumn().run(), enabled: () => editor.can().deleteColumn() },
        { label: t("tb_table_delete"), run: () => chain().deleteTable().run(), enabled: () => editor.can().deleteTable() },
      ],
    }),
    button({ label: t("tb_link"), icon: "link", run: editLink, active: () => editor.isActive("link") }),
    button({ label: t("tb_image"), icon: "image", run: insertImage }),
    button({ label: t("tb_video"), icon: "video", more: true, run: insertVideo }),
    menu({
      label: t("tb_callout"),
      icon: "callout",
      more: true,
      active: () => editor.isActive("callout"),
      items: CALLOUT_KINDS.map((kind) => ({
        label: t(`tb_callout_${kind}`),
        active: () => editor.isActive("callout", { kind }),
        run: () => {
          if (editor.isActive("callout", { kind })) chain().lift("callout").run();
          else if (editor.isActive("callout")) chain().updateAttributes("callout", { kind }).run();
          else chain().wrapIn("callout", { kind }).run();
        },
      })),
    }),
    button({ label: t("tb_hr"), icon: "hr", more: true, run: () => chain().setHorizontalRule().run() }),
    button({ label: t("tb_undo"), icon: "undo", run: () => chain().undo().run(), enabled: () => editor.can().undo() }),
    button({ label: t("tb_redo"), icon: "redo", more: true, run: () => chain().redo().run(), enabled: () => editor.can().redo() }),
  ];

  const moreButton = el(
    "button",
    { type: "button", class: "tb-button tb-more", "aria-label": t("tb_more"), title: t("tb_more"), "aria-expanded": "false" },
    icon("more"),
  );
  moreButton.addEventListener("click", () => {
    const open = !root.classList.contains("is-expanded");
    root.classList.toggle("is-expanded", open);
    moreButton.setAttribute("aria-expanded", String(open));
  });

  root.append(...controls, moreButton);

  // Close open panels on a click elsewhere.
  document.addEventListener("mousedown", (e) => {
    for (const p of panels) {
      if (!p.panel.contains(e.target) && !p.toggle.contains(e.target)) p.close(false);
    }
  });
  window.addEventListener("resize", () => panels.forEach((p) => p.close(false)));

  // Arrow keys move between controls (role="toolbar").
  root.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    if (e.target.tagName === "SELECT") return;
    const items = [...root.querySelectorAll("button, select")].filter((n) => n.offsetParent !== null && !n.disabled);
    const i = items.indexOf(e.target);
    if (i < 0) return;
    e.preventDefault();
    items[(i + (e.key === "ArrowRight" ? 1 : items.length - 1)) % items.length].focus();
  });

  const update = () => updaters.forEach((u) => u());
  editor.on("transaction", update);
  editor.on("selectionUpdate", update);
  update();

  async function editLink() {
    const current = editor.getAttributes("link").href ?? "";
    const values = await ask(t, {
      title: t("tb_link"),
      submit: t("tb_apply"),
      fields: [{ name: "href", label: t("tb_link_url"), value: current, hint: t("tb_link_hint") }],
      validate: ({ href }) => (href === "" || linkAllowed(href) ? null : t("tb_link_invalid")),
    });
    if (!values) return editor.commands.focus();
    const { href } = values;
    if (href === "") return chain().extendMarkRange("link").unsetLink().run();
    if (editor.state.selection.empty && !editor.isActive("link")) {
      return chain()
        .insertContent({ type: "text", text: href, marks: [{ type: "link", attrs: { href } }] })
        .run();
    }
    chain().extendMarkRange("link").setLink({ href }).run();
  }

  async function insertImage() {
    if (openImage?.()) return;
    const values = await ask(t, {
      title: t("tb_image"),
      submit: t("tb_insert"),
      fields: [
        { name: "src", label: t("tb_image_url"), type: "url" },
        { name: "alt", label: t("tb_image_alt") },
      ],
      validate: ({ src }) => (imageAllowed(src) ? null : t("tb_image_invalid")),
    });
    if (!values) return editor.commands.focus();
    chain().setImage({ src: values.src, alt: values.alt }).run();
  }

  async function insertVideo() {
    const values = await ask(t, {
      title: t("tb_video"),
      submit: t("tb_insert"),
      fields: [{ name: "url", label: t("tb_video_url"), type: "url" }],
      validate: ({ url }) => (parseVideoUrl(url) ? null : t("tb_video_invalid")),
    });
    if (!values) return editor.commands.focus();
    chain().insertContent({ type: "embed", attrs: parseVideoUrl(values.url) }).run();
  }
}
