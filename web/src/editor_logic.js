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
 * (a stop counts only when its copy was written to this device), or
 * settings changed since the page loaded, which only the form saves. */
export function leaveWarning({ state, settingsDirty, submitting }) {
  if (submitting) return false;
  if (settingsDirty) return true;
  const k = state.kind;
  return k === "pending" || k === "saving" || k === "error" || (k === "stopped" && state.kept !== true);
}

const SETTINGS_FIELDS = new Set(["post-summary", "post-slug", "post-tags", "publish-time"]);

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

/**
 * The copy to offer for restore, or null: the newest of
 * - `pending`: a copy offered before and neither restored nor discarded
 *   (typing while the banner was shown may have replaced its source);
 * - `local`: this device's copy, if newer than everything on the server;
 * - `autosave`: the server's unsaved work.
 * A copy equal to what the page shows is never offered.
 * Returns `{ copy, source }`, source "local" or "server".
 */
export function pickOffer({ pending, local, autosave, revisionAt, shown }) {
  const candidates = [];
  if (usable(pending)) candidates.push({ copy: pending, source: pending.source === "server" ? "server" : "local" });
  if (usable(local) && stamp(local.saved_at) > Math.max(stamp(autosave?.saved_at), stamp(revisionAt))) {
    candidates.push({ copy: local, source: "local" });
  }
  if (usable(autosave)) candidates.push({ copy: autosave, source: "server" });
  let best = null;
  for (const c of candidates) {
    if (sameText(c.copy, shown)) continue;
    if (!best || stamp(c.copy.saved_at) > stamp(best.copy.saved_at)) best = c;
  }
  return best;
}
