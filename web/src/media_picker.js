// The image dialog: pick a stored image (GET /api/v1/media), upload new
// ones, or give an address. The markup is #image-dialog in editor.html.
// With `onPick` it chooses one stored image (the post's cover) instead of
// inserting into the text: no Link tab, one upload, picked once stored.
import { imageAllowed, withId } from "./toolbar.js";
import { imageFiles, failureReason } from "./media_upload.js";

/** Wait after typing in the search before asking the server. */
export const SEARCH_DELAY_MS = 250;

/** The address of page `page` (from 1) of the images matching `q`. */
export function pickerUrl(base, q, page) {
  const query = String(q ?? "").trim();
  return `${base}?${query ? `q=${encodeURIComponent(query)}&` : ""}page=${page}`;
}

/**
 * What the library tab shows for one opening of the dialog: the current
 * search, the images loaded for it and the page being loaded. Answers are
 * kept per search and page, so going back to a search does not ask again;
 * an answer for a search no longer shown is kept but not shown.
 */
export function pickerState() {
  const cache = new Map();
  const key = (q, page) => `${page}\n${q}`;
  let q = null;
  let items = [];
  let page = 0;
  let more = true;
  let pending = null;
  return {
    /** Show the images matching `next`; false when that is the search shown. */
    search(next) {
      const query = String(next ?? "").trim();
      if (query === q) return false;
      q = query;
      items = [];
      page = 0;
      more = true;
      pending = null;
      return true;
    },
    query: () => q,
    items: () => items,
    hasMore: () => more,
    loading: () => pending !== null,
    /** The next page to load, `{q, page, cached}` (`cached`: a kept answer
     * or null), or null when all are shown or one is loading. */
    want() {
      if (!more || pending) return null;
      pending = { q, page: page + 1 };
      return { ...pending, cached: cache.get(key(q, page + 1)) ?? null };
    },
    /** Take the answer for `forQ`, `forPage`; true if it is now shown. */
    receive(forQ, forPage, res) {
      cache.set(key(forQ, forPage), res);
      if (!pending || pending.q !== forQ || pending.page !== forPage) return false;
      pending = null;
      page = forPage;
      const seen = new Set(items.map((i) => i.id));
      items = items.concat((res.items ?? []).filter((i) => !seen.has(i.id)));
      more = !!res.has_more;
      return true;
    },
    /** The page for `forQ`, `forPage` failed; true if it was the one awaited. */
    fail(forQ, forPage) {
      if (!pending || pending.q !== forQ || pending.page !== forPage) return false;
      pending = null;
      return true;
    },
  };
}

async function getPage(url) {
  const res = await fetch(url, { credentials: "same-origin", headers: { Accept: "application/json" } });
  if (!res.ok) throw new Error(String(res.status));
  return res.json();
}

/**
 * What a click on a library tile does: with `onPick` (choosing a cover)
 * it hands over the item, else it inserts the image (`src` the original,
 * `alt` the library's).
 */
export function tileAction(item, onPick) {
  if (onPick) return { pick: item };
  return { insert: { src: item.url, alt: item.alt ?? "" } };
}

/**
 * Which tab shows and what is hidden. Choosing a cover (`choosing`) takes a
 * stored image only: the library (and its upload), never the Link tab, its
 * address and alt fields or its Insert button.
 */
export function tabView(requested, choosing) {
  const tab = choosing || requested !== "link" ? "library" : "link";
  return {
    tab,
    hidden: {
      linkTab: !!choosing,
      libraryPanel: tab !== "library",
      linkPanel: tab !== "link",
    },
  };
}

/** Open the image dialog on `tab` ("library" or "link"); false when the
 * page has none. `t` looks up `editor.*` strings. With `onPick(item)` the
 * dialog chooses an image (`title` heads it) and `upload(file)` stores
 * one, resolving with its item. */
export function openPicker(editor, { t, tab = "library", onPick = null, upload = null, title = null }) {
  const dialog = document.getElementById("image-dialog");
  if (!dialog) return false;
  dialog.picker ??= wire(dialog, editor, t);
  dialog.picker.open(onPick ? "library" : tab, { onPick, upload, title });
  return true;
}

function wire(dialog, editor, t) {
  const $ = (id) => dialog.querySelector(`#${id}`);
  const api = dialog.dataset.mediaApi;
  const tabs = { library: $("image-tab-library"), link: $("image-tab-link") };
  const panels = { library: $("image-panel-library"), link: $("image-panel-link") };
  const search = $("image-search");
  const grid = $("image-grid");
  const more = $("image-more");
  const status = $("image-status");
  const fileInput = $("image-file");
  const url = $("image-url");
  const alt = $("image-alt");
  const linkError = $("image-link-error");
  const urlDescribedBy = url.getAttribute("aria-describedby");
  const heading = $("image-dialog-title");
  const insertTitle = heading.textContent;

  let state = null;
  let timer = null;
  let done = false;
  /** While choosing a cover: `{ onPick, upload }`. */
  let choosing = null;

  function select(requested, focus) {
    const view = tabView(requested, !!choosing);
    const name = view.tab;
    for (const [k, tabEl] of Object.entries(tabs)) {
      tabEl.setAttribute("aria-selected", String(k === name));
      tabEl.tabIndex = k === name ? 0 : -1;
    }
    tabs.link.hidden = view.hidden.linkTab;
    panels.library.hidden = view.hidden.libraryPanel;
    panels.link.hidden = view.hidden.linkPanel;
    if (name === "library" && !state) {
      state = pickerState();
      state.search(search.value);
      load();
    }
    if (focus) (name === "library" ? search : url).focus();
  }

  async function load() {
    const session = state;
    const want = session?.want();
    if (!want) return;
    more.disabled = true;
    status.textContent = t("media_loading");
    let res = want.cached;
    if (!res) {
      try {
        res = await getPage(pickerUrl(api, want.q, want.page));
      } catch {
        if (session === state && session.fail(want.q, want.page)) {
          status.textContent = t("media_load_failed");
          more.disabled = false;
        }
        return;
      }
    }
    if (session.receive(want.q, want.page, res) && session === state) show();
  }

  function show() {
    const items = state.items();
    // Tiles are only added while the search stays the same.
    if (grid.children.length > items.length) grid.replaceChildren();
    const firstNew = grid.children.length;
    for (const item of items.slice(firstNew)) grid.append(tile(item));
    more.hidden = !state.hasMore();
    more.disabled = false;
    if (items.length === 0 && !state.hasMore()) status.textContent = t(state.query() ? "media_no_match" : "media_empty");
    else status.textContent = "";
    return firstNew;
  }

  function tile(item) {
    const img = document.createElement("img");
    img.src = item.thumb_url || item.url;
    img.alt = "";
    img.loading = "lazy";
    const name = document.createElement("span");
    name.className = "image-tile-name";
    name.textContent = item.name;
    const button = document.createElement("button");
    button.type = "button";
    button.className = "image-tile";
    button.title = item.alt ? `${item.name} — ${item.alt}` : item.name;
    button.append(img, name);
    button.addEventListener("click", () => {
      const action = tileAction(item, choosing?.onPick);
      if (action.pick) pick(action.pick);
      else insert(action.insert);
    });
    const li = document.createElement("li");
    li.append(button);
    return li;
  }

  function insert(attrs) {
    done = true;
    dialog.close();
    editor.chain().focus().setImage(attrs).run();
  }

  function pick(item) {
    const { onPick } = choosing;
    done = true;
    dialog.close();
    onPick(item);
  }

  for (const [name, tabEl] of Object.entries(tabs)) tabEl.addEventListener("click", () => select(name, true));
  tabs.library.parentElement.addEventListener("keydown", (e) => {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    const wanted = e.key === "Home" ? "library" : e.key === "End" ? "link" : tabs.library.tabIndex === 0 ? "link" : "library";
    const next = tabView(wanted, !!choosing).tab;
    select(next, false);
    tabs[next].focus();
  });

  search.addEventListener("input", () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (state?.search(search.value)) {
        grid.replaceChildren();
        load();
      }
    }, SEARCH_DELAY_MS);
  });
  search.addEventListener("keydown", (e) => {
    if (e.key === "Enter") e.preventDefault();
  });
  more.addEventListener("click", async () => {
    const before = grid.children.length;
    await load();
    // Keep the keyboard where the new images start.
    if (more.hidden) grid.children[before]?.querySelector("button")?.focus();
  });

  $("image-upload").addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", async () => {
    const files = imageFiles(fileInput);
    fileInput.value = "";
    if (!files.length) return;
    if (choosing) {
      // A cover: the first image, picked once stored.
      if (!choosing.upload) return;
      const session = choosing;
      status.textContent = t("media_uploading");
      try {
        const item = await session.upload(files[0]);
        if (choosing === session && dialog.open) pick(item);
      } catch (err) {
        if (choosing === session) status.textContent = t("media_upload_failed", { reason: failureReason(err, t) });
      }
      return;
    }
    done = true;
    dialog.close();
    editor.commands.focus();
    editor.commands.uploadImages(files);
  });

  panels.link.addEventListener("submit", (event) => {
    event.preventDefault();
    if (choosing) return;
    const src = url.value.trim();
    if (!imageAllowed(src)) {
      linkError.textContent = t("tb_image_invalid");
      linkError.hidden = false;
      url.setAttribute("aria-invalid", "true");
      url.setAttribute("aria-describedby", withId(urlDescribedBy, linkError.id));
      url.focus();
      return;
    }
    insert({ src, alt: alt.value.trim() });
  });
  for (const close of dialog.querySelectorAll("[data-close]")) close.addEventListener("click", () => dialog.close());

  dialog.addEventListener("close", () => {
    clearTimeout(timer);
    state = null;
    grid.replaceChildren();
    const wasChoosing = choosing;
    choosing = null;
    if (!done && !wasChoosing) editor.commands.focus();
  });

  return {
    open(tab, { onPick = null, upload = null, title = null } = {}) {
      done = false;
      choosing = onPick ? { onPick, upload } : null;
      heading.textContent = choosing && title ? title : insertTitle;
      fileInput.multiple = !choosing;
      search.value = "";
      status.textContent = "";
      more.hidden = true;
      url.value = "";
      alt.value = "";
      linkError.hidden = true;
      url.removeAttribute("aria-invalid");
      if (urlDescribedBy) url.setAttribute("aria-describedby", urlDescribedBy);
      else url.removeAttribute("aria-describedby");
      dialog.showModal();
      select(tab, true);
    },
  };
}
