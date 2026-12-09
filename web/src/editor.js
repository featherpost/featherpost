// Mounts the post editor: TipTap, toolbar, settings and autosave.
import { Editor } from "@tiptap/core";
import { extensions } from "./extensions.js";
import { createAutosave } from "./autosave.js";
import { mountToolbar, el } from "./toolbar.js";
import { mountSettings } from "./settings.js";
import { previewSubmit } from "./preview.js";

/** The document, or null for one with no blocks (ProseMirror needs at
 * least one; TipTap then starts with an empty paragraph). */
function usable(doc) {
  return doc && Array.isArray(doc.content) && doc.content.length > 0 ? doc : null;
}

const LOCAL_PREFIX = "featherpost:draft:";
const CLEAR_KEY = "featherpost:clear";

function main() {
  const dataNode = document.getElementById("post-data");
  const mount = document.getElementById("editor");
  const form = document.getElementById("post-form");
  if (!dataNode || !mount || !form) return;
  const data = JSON.parse(dataNode.textContent);
  const lang = document.documentElement.lang || undefined;

  /** `editor.<key>` from the catalog, with `{name}` placeholders filled in. */
  const t = (key, vars = {}) => {
    let text = data.i18n?.[`editor.${key}`] ?? key;
    for (const [k, v] of Object.entries(vars)) text = text.split(`{${k}}`).join(String(v));
    return text;
  };

  const title = document.getElementById("post-title");
  const status = document.getElementById("save-status");
  const contentField = form.elements.namedItem("content_json");
  const readOnly = !!data.read_only;
  const startedNew = data.id == null;

  // A post the server already rejected keeps its content field: the text
  // sent with the form, shown again with the error.
  const editor = new Editor({
    element: mount,
    extensions: extensions({ placeholder: t("placeholder") }),
    content: usable(data.content) ?? "",
    editable: !readOnly,
    editorProps: {
      attributes: {
        class: "prose",
        role: "textbox",
        "aria-multiline": "true",
        "aria-label": t("content_label"),
      },
    },
  });

  mountToolbar(document.getElementById("toolbar"), editor, t);
  const settings = mountSettings({ form, t });
  settings.words(editor.getText());
  editor.on("update", () => settings.words(editor.getText()));

  // Local copies: kept when the session ends while writing, offered on the
  // next open, removed once the server has the text.
  const localKey = () => `${LOCAL_PREFIX}${data.id ?? "new"}`;
  const snapshot = () => ({ title: title?.value ?? "", content: editor.getJSON() });
  /** Write the local copy; false if storage is full or blocked. */
  function keepLocal(snap) {
    try {
      localStorage.setItem(
        localKey(),
        JSON.stringify({ title: snap.title, content: snap.content, saved_at: new Date().toISOString() }),
      );
      return true;
    } catch {
      return false;
    }
  }
  function readLocal(key) {
    try {
      const copy = JSON.parse(localStorage.getItem(key) ?? "null");
      return copy && typeof copy === "object" && copy.content ? copy : null;
    } catch {
      return null;
    }
  }
  function clearLocal() {
    try {
      localStorage.removeItem(localKey());
      if (startedNew) localStorage.removeItem(`${LOCAL_PREFIX}new`);
    } catch {
      // Ignore.
    }
  }

  // After a successful form save the page comes back with ?saved=.
  try {
    const pending = sessionStorage.getItem(CLEAR_KEY);
    if (pending && new URLSearchParams(location.search).has("saved")) {
      for (const key of JSON.parse(pending)) localStorage.removeItem(key);
    }
    sessionStorage.removeItem(CLEAR_KEY);
  } catch {
    // Ignore.
  }

  // The API.
  async function api(path, body) {
    const headers = { "X-CSRF-Token": data.csrf, Accept: "application/json" };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await fetch(`${data.api_base}${path}`, {
      method: "POST",
      credentials: "same-origin",
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    let json;
    try {
      json = await res.json();
    } catch {
      json = null;
    }
    if (!res.ok || json === null) {
      // No JSON error code: treat it like a network failure and retry.
      const code = json?.error?.code ?? "network";
      throw Object.assign(new Error(code), { code });
    }
    return json;
  }

  // A new post is created on the first change; autosave starts after that.
  let creating = null;
  function ensurePost() {
    if (data.id != null) return Promise.resolve();
    creating ??= api("/posts")
      .then(({ id, edit_url }) => {
        data.id = id;
        history.replaceState(null, "", edit_url);
        form.action = `/admin/posts/${id}`;
        form.dataset.postId = String(id);
      })
      .finally(() => {
        creating = null;
      });
    return creating;
  }

  const autosave = createAutosave({
    save: async (snap) => {
      await ensurePost();
      return api(`/posts/${data.id}/autosave`, { title: snap.title, content_json: snap.content });
    },
    keepLocal,
  });

  // The status line.
  const time = (at) => new Intl.DateTimeFormat(lang, { hour: "2-digit", minute: "2-digit" }).format(at);
  let countdown = null;
  function show(text, kind) {
    if (!status) return;
    status.textContent = text;
    status.classList.toggle("is-saved", kind === "saved");
    status.classList.toggle("is-error", kind === "error");
  }
  autosave.onState((s) => {
    clearInterval(countdown);
    countdown = null;
    switch (s.kind) {
      case "saving":
        return show(t("saving"));
      case "saved":
        clearLocal();
        return show(t("saved_at", { time: time(new Date(s.at)) }), "saved");
      case "error": {
        // Autosave keeps the text on this device until the server has it.
        let left = Math.ceil(s.retryIn / 1000);
        show(t("retrying", { seconds: left }), "error");
        countdown = setInterval(() => {
          left -= 1;
          if (left > 0) show(t("retrying", { seconds: left }), "error");
        }, 1000);
        return;
      }
      case "stopped": {
        // "Kept on this device" only when the copy was written.
        if (s.kept === false) return show(t("save_failed"), "error");
        const key =
          { unauthenticated: "signed_out", csrf: "signed_out", too_large: "too_large", invalid_content: "invalid_content", in_trash: "in_trash" }[
            s.code
          ] ?? "save_failed";
        return show(t(key), "error");
      }
      default:
    }
  });

  let submitting = false;
  function changed() {
    if (readOnly || submitting) return;
    // A new post is created by the first save, so stops and retries apply.
    autosave.change(snapshot());
  }
  editor.on("update", changed);
  title?.addEventListener("input", changed);

  // Back from signing in again in another tab: try now.
  window.addEventListener("focus", () => autosave.retry());
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") autosave.retry();
  });

  window.addEventListener("beforeunload", (event) => {
    if (submitting) return;
    const s = autosave.state();
    // Only a stop whose text was written to this device is safe to leave.
    const unsaved =
      s.kind === "pending" || s.kind === "saving" || s.kind === "error" || (s.kind === "stopped" && s.kept !== true);
    if (unsaved) {
      event.preventDefault();
      event.returnValue = "";
    }
  });

  let saveSettled = false;
  form.addEventListener("submit", (event) => {
    // A save in flight (perhaps creating the post) must finish first: a
    // late autosave would land after the form's save and come back as
    // "unsaved changes", and a post still being created would be created
    // twice. Stop autosave, wait, then send the form.
    if (!saveSettled && autosave.state().kind === "saving") {
      event.preventDefault();
      submitting = true;
      autosave.cancel();
      const submitter = event.submitter;
      autosave.idle().then(() => {
        saveSettled = true;
        form.requestSubmit(submitter && submitter.form === form ? submitter : undefined);
      });
      return;
    }
    contentField.value = JSON.stringify(editor.getJSON());
    settings.beforeSubmit(event.submitter);
    submitting = true;
    autosave.cancel();
    try {
      const keys = [localKey()];
      if (startedNew) keys.push(`${LOCAL_PREFIX}new`);
      sessionStorage.setItem(CLEAR_KEY, JSON.stringify(keys));
    } catch {
      // Ignore.
    }
  });
  // Preview: save unsaved typing first, then open the preview.
  const previewForm = document.getElementById("preview-form");
  previewForm?.addEventListener("submit", (event) => {
    if (readOnly) return;
    previewSubmit(event, {
      form: previewForm,
      autosave,
      openWindow: (url, name) => window.open(url, name),
    });
  });
  // "Back" after a submit restores this page from the browser's cache with
  // autosave turned off: load it again instead.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted && submitting) location.reload();
  });

  // Offer unsaved work: a copy on this device newer than everything on the
  // server, else the server's autosave.
  if (!readOnly) {
    const stamp = (s) => {
      const n = Date.parse(s ?? "");
      return Number.isNaN(n) ? 0 : n;
    };
    const local = readLocal(localKey());
    const newest = Math.max(stamp(data.autosave?.saved_at), stamp(data.revision_at));
    if (local && stamp(local.saved_at) > newest) offer(local, true);
    else if (data.autosave) offer(data.autosave, false);
  }

  function offer(copy, isLocal) {
    const when = new Intl.DateTimeFormat(lang, { dateStyle: "medium", timeStyle: "short" }).format(new Date(copy.saved_at));
    const banner = el(
      "div",
      { class: "notice restore-banner", role: "region", "aria-label": t("autosave_found", { time: when }) },
      el("span", {}, t("autosave_found", { time: when })),
      el(
        "span",
        { class: "restore-actions" },
        el(
          "button",
          {
            type: "button",
            class: "button",
            onclick: () => {
              if (title) title.value = copy.title ?? "";
              editor.commands.setContent(usable(copy.content) ?? "");
              banner.remove();
              changed();
              editor.commands.focus();
            },
          },
          t("restore"),
        ),
        el(
          "button",
          {
            type: "button",
            class: "button",
            onclick: () => {
              banner.remove();
              if (isLocal) {
                try {
                  localStorage.removeItem(localKey());
                } catch {
                  // Ignore.
                }
              }
              title?.focus();
            },
          },
          t("discard"),
        ),
      ),
    );
    const label = document.querySelector('label[for="post-title"]') ?? title;
    label?.before(banner);
  }
}

main();
