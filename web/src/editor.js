// Mounts the post editor: TipTap, toolbar, settings and autosave.
import { Editor } from "@tiptap/core";
import { extensions, uploadCount } from "./extensions.js";
import { createAutosave } from "./autosave.js";
import { mountToolbar, el } from "./toolbar.js";
import { mountSettings } from "./settings.js";
import { previewSubmit } from "./preview.js";
import { createUploadQueue, sendImage, failureReason } from "./media_upload.js";
import { openPicker } from "./media_picker.js";
import {
  LOCAL_PREFIX,
  OFFER_PREFIX,
  CLEAR_KEY,
  takeStatusParams,
  clearMarker,
  keysToClear,
  errorCode,
  leaveWarning,
  isSettingsField,
  submitStep,
  sameText,
  pickOffer,
  confirmsSubmit,
  moveCopies,
  stopMessageKey,
  createdTitle,
} from "./editor_logic.js";

/** The document, or null for one with no blocks (ProseMirror needs at
 * least one; TipTap then starts with an empty paragraph). */
function usable(doc) {
  return doc && Array.isArray(doc.content) && doc.content.length > 0 ? doc : null;
}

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

  // Pasted, dropped and chosen images: uploaded one at a time.
  const uploads = createUploadQueue({
    upload: (file) => sendImage({ fetch: (...args) => fetch(...args), url: `${data.api_base}/media`, csrf: data.csrf }, file),
  });

  // A post the server already rejected keeps its content field: the text
  // sent with the form, shown again with the error.
  const editor = new Editor({
    element: mount,
    extensions: extensions({
      placeholder: t("placeholder"),
      upload: readOnly
        ? undefined
        : {
            upload: (file) => uploads.add(file),
            uploading: t("media_uploading"),
            failed: (err) => show(t("media_upload_failed", { reason: failureReason(err, t) }), "error"),
          },
    }),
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

  const openImage = () => openPicker(editor, { t });
  mountToolbar(document.getElementById("toolbar"), editor, t, { openImage });

  // The hint inside an empty text: drag, paste or choose an image.
  const hint = document.getElementById("editor-hint");
  if (hint && !readOnly) {
    mount.append(hint);
    hint.querySelector("[data-choose-image]")?.addEventListener("click", openImage);
    // Hidden too while an image is uploading into the empty text.
    const showHint = () => (hint.hidden = !editor.isEmpty || uploadCount(editor.state) > 0);
    editor.on("transaction", showHint);
    showHint();
  }
  const settings = mountSettings({
    form,
    t,
    chooseCover: readOnly
      ? null
      : (onPick) => openPicker(editor, { t, onPick, upload: (file) => uploads.add(file), title: t("cover_choose") }),
  });
  settings.words(editor.getText());
  editor.on("update", () => settings.words(editor.getText()));

  // Local copies: kept when the session ends while writing, offered on the
  // next open, removed once the server has the text.
  const localKey = () => `${LOCAL_PREFIX}${data.id ?? "new"}`;
  /** The copy offered for restore and not yet answered. */
  const offerKey = () => `${OFFER_PREFIX}${data.id ?? "new"}`;
  const snapshot = () => ({ title: title?.value ?? "", content: editor.getJSON() });
  /** Write the local copy; false if storage is full or blocked. */
  function keepLocal(snap) {
    try {
      localStorage.setItem(
        localKey(),
        JSON.stringify({
          title: snap.title,
          content: snap.content,
          saved_at: new Date().toISOString(),
          // The revision this text was made from (server-assigned): offered
          // again only while no newer revision exists. No clock involved.
          base_revision: data.revision_id ?? null,
        }),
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

  // The server has shown `saved`/`notice` already: take them out of the
  // address so a reload, or a form sent after the session ended (whose
  // sign-in comes back to this address), does not repeat them.
  const params = takeStatusParams(location.search);
  if (params.saved !== null || params.notice !== null) {
    history.replaceState(history.state, "", `${location.pathname}${params.search}${location.hash}`);
  }
  // After a form save: remove the local copy only if the server confirms a
  // save made after the submit (a newer revision of the same post).
  try {
    const keys = keysToClear(sessionStorage.getItem(CLEAR_KEY), {
      postId: data.id ?? null,
      revisionId: data.revision_id ?? null,
      // Only the page a form save lands on; not e.g. a revision restore
      // reached after a failed submit in the same tab.
      confirmed: confirmsSubmit(params),
    });
    for (const key of keys) localStorage.removeItem(key);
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
      // Not JSON (e.g. a reverse proxy's page): read the HTTP status.
      const code = errorCode(res.status, json);
      throw Object.assign(new Error(code), { code });
    }
    return json;
  }

  // A new post is created on the first change; autosave starts after that.
  let creating = null;
  function ensurePost() {
    if (data.id != null) return Promise.resolve();
    creating ??= api("/posts")
      .then(({ id, edit_url, revision_id }) => {
        data.id = id;
        data.revision_id = revision_id ?? null;
        // Copies kept under "new" belong to this post now, made from its
        // first revision.
        moveCopies(localStorage, id, data.revision_id);
        history.replaceState(null, "", edit_url);
        form.action = `/admin/posts/${id}`;
        form.dataset.postId = String(id);
        created(id);
      })
      .finally(() => {
        creating = null;
      });
    return creating;
  }

  /** The page of a post that exists now: preview, trash and the tab title. */
  function created(id) {
    document.title = createdTitle(document.title, t("new_title"), t("title"));
    const previewForm = document.getElementById("preview-form");
    if (previewForm) previewForm.action = `/admin/posts/${id}/preview`;
    const previewButton = form.querySelector(".preview-button");
    if (previewButton) previewButton.disabled = false;
    const trashForm = document.getElementById("trash-form");
    if (trashForm) trashForm.action = `/admin/posts/${id}/trash`;
    const trashButton = form.querySelector(".trash-button");
    if (trashButton) trashButton.hidden = false;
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
      case "stopped":
        return show(t(stopMessageKey(s)), "error");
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

  // Summary, slug, tags and the schedule time are saved only by the form.
  let settingsDirty = false;
  const markSettings = (event) => {
    if (isSettingsField(event.target)) settingsDirty = true;
  };
  form.addEventListener("input", markSettings);
  form.addEventListener("change", markSettings);

  // The local copy waits for a pause in typing; leaving writes it now.
  window.addEventListener("pagehide", () => autosave.keepNow());
  window.addEventListener("beforeunload", (event) => {
    autosave.keepNow();
    if (leaveWarning({ state: autosave.state(), settingsDirty, submitting, uploading: uploads.size() > 0 })) {
      event.preventDefault();
      event.returnValue = "";
    }
  });

  // "editing", "waiting" (for an autosave in flight), "resuming", "sent".
  let phase = "editing";
  form.addEventListener("submit", (event) => {
    const step = submitStep(phase, autosave.state().kind);
    // A second click while the form is on its way: a new post would be
    // created twice.
    if (step === "ignore") {
      event.preventDefault();
      return;
    }
    // A save in flight (perhaps creating the post) must finish first: a
    // late autosave would land after the form's save and come back as
    // "unsaved changes", and a post still being created would be created
    // twice. Stop autosave, wait, then send the form.
    if (step === "wait") {
      event.preventDefault();
      phase = "waiting";
      submitting = true;
      autosave.cancel();
      const submitter = event.submitter;
      autosave.idle().then(() => {
        phase = "resuming";
        form.requestSubmit(submitter && submitter.form === form ? submitter : undefined);
      });
      return;
    }
    phase = "sent";
    contentField.value = JSON.stringify(editor.getJSON());
    settings.beforeSubmit(event.submitter);
    submitting = true;
    autosave.cancel();
    // Keep the text on this device until the server confirms the save: an
    // expired session, a network or proxy error must not lose it.
    if (!readOnly) keepLocal(snapshot());
    try {
      const keys = [localKey()];
      if (startedNew) keys.push(`${LOCAL_PREFIX}new`);
      sessionStorage.setItem(
        CLEAR_KEY,
        clearMarker({ keys, postId: data.id ?? null, revisionId: data.revision_id ?? null }),
      );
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

  // Offer unsaved work: this device's copy of the current revision, else the
  // server's autosave. The offered copy is kept under its own key until
  // Restore or Discard, so typing while the banner shows (which autosaves
  // over the server copy and clears the local one) does not lose it. An
  // unanswered offer is offered again before anything newer and its key is
  // never overwritten; newer text waits in the server autosave or this
  // device's copy until the offer is answered.
  if (!readOnly) {
    const pending = readLocal(offerKey());
    const shown = snapshot();
    if (pending && sameText(pending, shown)) {
      // The page already shows it: nothing left to offer.
      forget(offerKey());
    }
    const choice = pickOffer({
      pending,
      local: readLocal(localKey()),
      autosave: data.autosave,
      revisionId: data.revision_id ?? null,
      revisionAt: data.revision_at,
      shown,
    });
    if (choice && !choice.pending) {
      try {
        localStorage.setItem(
          offerKey(),
          JSON.stringify({
            title: choice.copy.title ?? "",
            content: choice.copy.content,
            saved_at: choice.copy.saved_at,
            source: choice.source,
          }),
        );
      } catch {
        // Storage full or blocked: offered for this visit only.
      }
    }
    if (choice) offer(choice.copy, choice.source === "local");
  }

  function forget(key) {
    try {
      localStorage.removeItem(key);
    } catch {
      // Ignore.
    }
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
              forget(offerKey());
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
              forget(offerKey());
              // Remove this device's copy only if it is still the one
              // offered, not newer text kept since.
              if (isLocal && readLocal(localKey())?.saved_at === copy.saved_at) forget(localKey());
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
