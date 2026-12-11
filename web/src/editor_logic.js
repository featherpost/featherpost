// Decisions the editor makes, kept free of the DOM so they can be tested.

/** Local copy of unsaved text: `featherpost:draft:<id or "new">`. */
export const LOCAL_PREFIX = "featherpost:draft:";
/** A copy offered for restore and not yet answered: `featherpost:offer:<id or "new">`. */
export const OFFER_PREFIX = "featherpost:offer:";
/** sessionStorage: what to clear once the form save has worked. */
export const CLEAR_KEY = "featherpost:clear";

/** Read `saved` and `notice` from a query string and return it without them,
 * so a reload (or a sign-in that comes back here) does not repeat them. */
export function takeStatusParams(search) {
  const params = new URLSearchParams(search);
  const saved = params.get("saved");
  const notice = params.get("notice");
  params.delete("saved");
  params.delete("notice");
  const rest = params.toString();
  return { saved, notice, search: rest ? `?${rest}` : "" };
}

/** The marker written just before the form is sent: the local copies to
 * remove, the post, and its revision at that moment. */
export function clearMarker({ keys, postId, revisionId }) {
  return JSON.stringify({ keys, post_id: postId ?? null, revision_id: revisionId ?? null });
}

/**
 * The local copies to remove on load. Only when this page confirms a save
 * (`saved` or `notice` was in the address) of the same post and shows a
 * revision newer than the one the form was sent from: every manual save
 * makes a new revision. A failed submit (expired session, network error,
 * proxy error) leaves the revision as it was, so the copy stays.
 */
export function keysToClear(marker, { postId, revisionId, confirmed }) {
  let m;
  try {
    m = JSON.parse(marker ?? "null");
  } catch {
    return [];
  }
  if (!confirmed || !m || typeof m !== "object" || !Array.isArray(m.keys)) return [];
  if (m.post_id != null && m.post_id !== postId) return [];
  if (typeof revisionId !== "number") return [];
  const before = typeof m.revision_id === "number" ? m.revision_id : 0;
  if (revisionId <= before) return [];
  return m.keys.filter((key) => typeof key === "string");
}

/** The error code of a failed API call. A JSON error code wins; an answer
 * that is not JSON (e.g. a reverse proxy's HTML page) is read from its
 * status, so a proxy's 413 stops with "too large" instead of retrying. */
export function errorCode(status, json) {
  const code = json?.error?.code;
  if (typeof code === "string" && code) return code;
  if (status === 413) return "too_large";
  if (status === 401) return "unauthenticated";
  if (status === 403) return "csrf";
  if (status >= 400 && status < 500) return "bad_request";
  if (status >= 500) return "internal";
  return "network";
}

/** Whether leaving the page loses something: text autosave has not stored
 * (a stop counts only when its copy was written to this device), settings
 * changed since the page loaded, which only the form saves, or an image
 * still uploading (`uploading`). */
export function leaveWarning({ state, settingsDirty, submitting, uploading = false }) {
  if (submitting) return false;
  if (settingsDirty || uploading) return true;
  const k = state.kind;
  return k === "pending" || k === "saving" || k === "error" || (k === "stopped" && state.kept !== true);
}

const SETTINGS_FIELDS = new Set(["post-summary", "post-slug", "post-tags", "publish-time", "post-cover"]);

/** The picture the cover slot shows for a library item: its small
 * variant when made, else the original. */
export function coverSrc(item) {
  return item?.thumb_url || item?.url || "";
}

/** Fields saved only by the form, not by autosave. */
export function isSettingsField(target) {
  return !!target && SETTINGS_FIELDS.has(target.id);
}

/**
 * What the form's submit handler does. `phase`: "editing"; "waiting" for an
 * autosave in flight; "resuming" (the form sent again after that wait);
 * "sent". A second submit while one is under way is ignored, so a double
 * click on a new post cannot create it twice.
 */
export function submitStep(phase, autosaveKind) {
  if (phase === "waiting" || phase === "sent") return "ignore";
  if (phase === "editing" && autosaveKind === "saving") return "wait";
  return "send";
}

/** JSON with object keys sorted, to compare documents. */
function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`)
      .join(",")}}`;
  }
  return JSON.stringify(value ?? null);
}

/** Same title and document. */
export function sameText(a, b) {
  if (!a || !b) return false;
  return (a.title ?? "") === (b.title ?? "") && canonical(a.content) === canonical(b.content);
}

function stamp(s) {
  const n = Date.parse(s ?? "");
  return Number.isNaN(n) ? 0 : n;
}

const usable = (copy) => !!copy && typeof copy === "object" && !!copy.content;

/** `?saved=` values the editor form's actions redirect to. `restored`
 * (a revision restore) is not one: it says nothing about submitted text. */
const FORM_SAVED = new Set(["draft", "published", "scheduled", "unscheduled", "unpublished"]);
/** `?notice=` values after a form save whose status change did not apply
 * (the text was saved first). */
const FORM_NOTICES = new Set(["already_published", "not_scheduled", "not_published"]);

/** Whether this page is where a successful editor form submit lands. */
export function confirmsSubmit({ saved, notice }) {
  return FORM_SAVED.has(saved) || FORM_NOTICES.has(notice);
}

/**
 * Whether this device's copy is worth offering on a page showing revision
 * `revisionId`. The copy records the revision it was made from
 * (`base_revision`, set by the server): a later manual save makes a newer
 * revision, so an older base means the copy was saved or overtaken. No
 * clock comparison, so a browser clock behind the server does not hide it.
 * Copies from before `base_revision` existed keep the time check.
 */
function localWorthOffering(local, { revisionId, revisionAt, autosave }) {
  if (!usable(local)) return false;
  if ("base_revision" in local) {
    const base = typeof local.base_revision === "number" ? local.base_revision : 0;
    const page = typeof revisionId === "number" ? revisionId : 0;
    return base >= page;
  }
  return stamp(local.saved_at) > Math.max(stamp(autosave?.saved_at), stamp(revisionAt));
}

/**
 * The copy to offer for restore, or null. A copy equal to what the page
 * shows is never offered.
 * 1. `pending`: a copy offered before and neither restored nor discarded.
 *    It is offered again, before anything newer, until answered: typing
 *    while the banner showed replaced its source, and the newer text is
 *    safe in the server autosave meanwhile. Returned with `pending: true`
 *    (its key must not be overwritten).
 * 2. `local`: this device's copy, if made from the page's revision or later.
 * 3. `autosave`: the server's unsaved work.
 * Returns `{ copy, source }`, source "local" or "server".
 */
export function pickOffer({ pending, local, autosave, revisionId, revisionAt, shown }) {
  if (usable(pending) && !sameText(pending, shown)) {
    return { copy: pending, source: pending.source === "server" ? "server" : "local", pending: true };
  }
  if (localWorthOffering(local, { revisionId, revisionAt, autosave }) && !sameText(local, shown)) {
    return { copy: local, source: "local" };
  }
  if (usable(autosave) && !sameText(autosave, shown)) return { copy: autosave, source: "server" };
  return null;
}

/** Once a new post has an id, move its copies from the `new` keys to the
 * id's, so an unanswered offer comes back on this post, not on the next
 * new one. The local copy was made before the post existed (its
 * `base_revision` is null): it is based on the new post's first revision
 * `revisionId`, so the next open of the post still offers it. Storage
 * errors are ignored. */
export function moveCopies(storage, id, revisionId = null) {
  try {
    for (const prefix of [OFFER_PREFIX, LOCAL_PREFIX]) {
      let value = storage.getItem(`${prefix}new`);
      if (value === null) continue;
      if (prefix === LOCAL_PREFIX && typeof revisionId === "number") value = rebased(value, revisionId);
      storage.setItem(`${prefix}${id}`, value);
      storage.removeItem(`${prefix}new`);
    }
  } catch {
    // Ignore.
  }
}

/** A stored copy with a missing base revision set to `revisionId`;
 * anything unreadable is returned as it is. */
function rebased(value, revisionId) {
  try {
    const copy = JSON.parse(value);
    if (!copy || typeof copy !== "object" || typeof copy.base_revision === "number") return value;
    return JSON.stringify({ ...copy, base_revision: revisionId });
  } catch {
    return value;
  }
}

/** Catalog keys (`editor.<key>`) of the message for an autosave stop. */
const STOP_MESSAGES = {
  unauthenticated: "signed_out",
  csrf: "signed_out",
  too_large: "too_large",
  invalid_content: "invalid_content",
  in_trash: "in_trash",
  conflict: "stop_conflict",
  invalid_input: "stop_invalid_input",
  bad_request: "stop_bad_request",
};

/** The message key for a "stopped" autosave state. "Kept on this device"
 * only when that copy was written. */
export function stopMessageKey({ code, kept }) {
  if (kept === false) return "save_failed";
  return Object.hasOwn(STOP_MESSAGES, code) ? STOP_MESSAGES[code] : "save_failed";
}

/** The tab title once a new post exists: "New post · …" becomes "Edit post · …". */
export function createdTitle(current, newTitle, editTitle) {
  return current.startsWith(newTitle) ? editTitle + current.slice(newTitle.length) : current;
}
