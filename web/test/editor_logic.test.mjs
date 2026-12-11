import { test } from "node:test";
import assert from "node:assert/strict";
import {
  takeStatusParams,
  clearMarker,
  keysToClear,
  errorCode,
  leaveWarning,
  isSettingsField,
  coverSrc,
  submitStep,
  sameText,
  pickOffer,
  confirmsSubmit,
  moveCopies,
  stopMessageKey,
  createdTitle,
} from "../src/editor_logic.js";

const doc = (text) => ({ type: "doc", content: [{ type: "paragraph", content: [{ type: "text", text }] }] });

test("saved and notice are read, then taken out of the address", () => {
  assert.deepEqual(takeStatusParams("?saved=draft"), { saved: "draft", notice: null, search: "" });
  assert.deepEqual(takeStatusParams("?x=1&notice=already_published&y=2"), {
    saved: null,
    notice: "already_published",
    search: "?x=1&y=2",
  });
  assert.deepEqual(takeStatusParams(""), { saved: null, notice: null, search: "" });
});

test("a form save clears the local copy only when the server made a newer revision", () => {
  const marker = clearMarker({ keys: ["featherpost:draft:7"], postId: 7, revisionId: 40 });
  // Saved: the page shows a newer revision and says so.
  assert.deepEqual(keysToClear(marker, { postId: 7, revisionId: 41, confirmed: true }), ["featherpost:draft:7"]);
  // Session expired, signed in again, back on a page whose address still
  // said "saved": same revision, nothing was stored.
  assert.deepEqual(keysToClear(marker, { postId: 7, revisionId: 40, confirmed: true }), []);
  // A newer revision without a confirmation (no saved/notice) is not enough.
  assert.deepEqual(keysToClear(marker, { postId: 7, revisionId: 41, confirmed: false }), []);
  // Another post's page never clears this one's copy.
  assert.deepEqual(keysToClear(marker, { postId: 8, revisionId: 99, confirmed: true }), []);
  // No marker, a broken one, or a page without a revision.
  assert.deepEqual(keysToClear(null, { postId: 7, revisionId: 41, confirmed: true }), []);
  assert.deepEqual(keysToClear("{", { postId: 7, revisionId: 41, confirmed: true }), []);
  assert.deepEqual(keysToClear(marker, { postId: null, revisionId: null, confirmed: true }), []);
});

test("a new post's form save clears the copy once the created post comes back", () => {
  const marker = clearMarker({ keys: ["featherpost:draft:new"], postId: null, revisionId: null });
  assert.deepEqual(keysToClear(marker, { postId: 12, revisionId: 2, confirmed: true }), ["featherpost:draft:new"]);
  // Back on the empty editor after signing in again: nothing was created.
  assert.deepEqual(keysToClear(marker, { postId: null, revisionId: null, confirmed: false }), []);
});

test("answers that are not JSON are read from the HTTP status", () => {
  assert.equal(errorCode(413, null), "too_large");
  assert.equal(errorCode(401, null), "unauthenticated");
  assert.equal(errorCode(403, null), "csrf");
  assert.equal(errorCode(404, null), "bad_request");
  assert.equal(errorCode(400, null), "bad_request");
  assert.equal(errorCode(502, null), "internal");
  assert.equal(errorCode(500, null), "internal");
  // A 2xx that is not JSON (e.g. a proxy's page): try again.
  assert.equal(errorCode(200, null), "network");
  // A JSON error code wins.
  assert.equal(errorCode(422, { error: { code: "invalid_content" } }), "invalid_content");
  assert.equal(errorCode(413, { error: { code: "too_large" } }), "too_large");
  assert.equal(errorCode(500, { error: {} }), "internal");
});

test("leaving warns about unsaved text and about changed settings", () => {
  const no = (state, settingsDirty = false) => assert.equal(leaveWarning({ state, settingsDirty, submitting: false }), false);
  const yes = (state, settingsDirty = false) => assert.equal(leaveWarning({ state, settingsDirty, submitting: false }), true);
  no({ kind: "idle" });
  no({ kind: "saved", at: 1 });
  no({ kind: "stopped", code: "unauthenticated", kept: true });
  yes({ kind: "pending" });
  yes({ kind: "saving" });
  yes({ kind: "error", code: "network", retryIn: 2000 });
  yes({ kind: "stopped", code: "too_large" });
  yes({ kind: "stopped", code: "unauthenticated", kept: false });
  // Summary, slug and tags are not autosaved.
  yes({ kind: "idle" }, true);
  yes({ kind: "saved", at: 1 }, true);
  // Sending the form is leaving on purpose.
  assert.equal(leaveWarning({ state: { kind: "pending" }, settingsDirty: true, submitting: true }), false);
});

test("the settings fields that only the form saves", () => {
  for (const id of ["post-summary", "post-slug", "post-tags", "publish-time", "post-cover"]) assert.ok(isSettingsField({ id }), id);
  for (const id of ["post-title", "post-status", "", undefined]) assert.ok(!isSettingsField({ id }), String(id));
  assert.ok(!isSettingsField(null));
});

test("the cover slot shows the small variant when there is one", () => {
  assert.equal(coverSrc({ url: "/media/a.jpg", thumb_url: "/media/a-640.webp" }), "/media/a-640.webp");
  assert.equal(coverSrc({ url: "/media/a.jpg", thumb_url: "" }), "/media/a.jpg");
  assert.equal(coverSrc(null), "");
});

test("a second submit while one is under way is ignored", () => {
  assert.equal(submitStep("editing", "idle"), "send");
  assert.equal(submitStep("editing", "pending"), "send");
  // An autosave in flight (maybe creating the post) finishes first.
  assert.equal(submitStep("editing", "saving"), "wait");
  // Double click while waiting, or after the form went out: ignored.
  assert.equal(submitStep("waiting", "saving"), "ignore");
  assert.equal(submitStep("waiting", "idle"), "ignore");
  assert.equal(submitStep("sent", "idle"), "ignore");
  // The form sent again after the wait goes out.
  assert.equal(submitStep("resuming", "saving"), "send");
  assert.equal(submitStep("resuming", "idle"), "send");
});

test("same text ignores key order", () => {
  assert.ok(sameText({ title: "T", content: doc("a") }, { title: "T", content: JSON.parse(JSON.stringify(doc("a"))) }));
  assert.ok(sameText({ title: "T", content: { b: 1, a: [{ y: 1, x: 2 }] } }, { title: "T", content: { a: [{ x: 2, y: 1 }], b: 1 } }));
  assert.ok(!sameText({ title: "T", content: doc("a") }, { title: "U", content: doc("a") }));
  assert.ok(!sameText({ title: "T", content: doc("a") }, { title: "T", content: doc("b") }));
  assert.ok(!sameText(null, { title: "T", content: doc("a") }));
});

test("the offer: this device's copy of the current revision, else the server's autosave", () => {
  // The page shows the current revision, not the autosave.
  const shown = { title: "T", content: doc("revision") };
  const local = { title: "T", content: doc("local"), saved_at: "2026-12-09T10:05:00Z", base_revision: 40 };
  const autosave = { title: "T", content: doc("auto"), saved_at: "2026-12-09T10:00:00Z" };
  assert.deepEqual(pickOffer({ local, autosave, revisionId: 40, shown }), { copy: local, source: "local" });
  // A copy made from an older revision: a save came after it.
  assert.deepEqual(pickOffer({ local: { ...local, base_revision: 39 }, autosave, revisionId: 40, shown }), {
    copy: autosave,
    source: "server",
  });
  assert.equal(pickOffer({ local: { ...local, base_revision: 39 }, revisionId: 40, shown }), null);
  // A copy equal to what the page shows (the form came back with an error) is not offered.
  assert.equal(pickOffer({ local: { ...shown, saved_at: "x", base_revision: 40 }, revisionId: 40, shown }), null);
  // A new post: no revision yet on either side.
  const fresh = { title: "", content: doc("typed"), saved_at: "2026-12-09T10:05:00Z", base_revision: null };
  assert.deepEqual(pickOffer({ local: fresh, revisionId: null, shown: { title: "", content: doc("") } }), {
    copy: fresh,
    source: "local",
  });
});

test("clock skew: a copy kept with a browser clock behind the server is still offered", () => {
  const shown = { title: "T", content: doc("revision") };
  // saved_at (browser) is an hour before the revision's time (server).
  const local = { title: "T", content: doc("kept at submit"), saved_at: "2026-12-09T09:00:00Z", base_revision: 40 };
  assert.deepEqual(pickOffer({ local, revisionId: 40, revisionAt: "2026-12-09T10:00:00Z", shown }), {
    copy: local,
    source: "local",
  });
  // Copies from before this change (no base_revision) keep the time check.
  const legacy = { title: "T", content: doc("old"), saved_at: "2026-12-09T09:00:00Z" };
  assert.equal(pickOffer({ local: legacy, revisionId: 40, revisionAt: "2026-12-09T10:00:00Z", shown }), null);
  const legacyNewer = { ...legacy, saved_at: "2026-12-09T11:00:00Z" };
  assert.deepEqual(pickOffer({ local: legacyNewer, revisionId: 40, revisionAt: "2026-12-09T10:00:00Z", shown }), {
    copy: legacyNewer,
    source: "local",
  });
});

test("an unanswered offer is offered again, before any newer copy", () => {
  // The page shows the current revision. A was offered; the writer typed B
  // while the banner showed, which autosaved B over the server copy and
  // cleared the local one.
  const shown = { title: "T", content: doc("revision") };
  const pendingA = { title: "T", content: doc("A"), saved_at: "2026-12-09T10:00:00Z", source: "local" };
  const autosaveB = { title: "T", content: doc("B"), saved_at: "2026-12-09T10:10:00Z" };
  const localC = { title: "T", content: doc("C"), saved_at: "2026-12-09T10:20:00Z", base_revision: 40 };
  assert.deepEqual(pickOffer({ pending: pendingA, autosave: autosaveB, revisionId: 40, shown }), {
    copy: pendingA,
    source: "local",
    pending: true,
  });
  assert.deepEqual(pickOffer({ pending: pendingA, local: localC, autosave: autosaveB, revisionId: 40, shown }), {
    copy: pendingA,
    source: "local",
    pending: true,
  });
  // After Discard of A (offer key gone), B is offered on the next open.
  assert.deepEqual(pickOffer({ autosave: autosaveB, revisionId: 40, shown }), { copy: autosaveB, source: "server" });
  // A pending offer equal to the page has nothing left to offer.
  assert.deepEqual(pickOffer({ pending: { ...shown, saved_at: "x" }, autosave: autosaveB, revisionId: 40, shown }), {
    copy: autosaveB,
    source: "server",
  });
  // Broken entries are skipped.
  assert.equal(pickOffer({ pending: { title: "x" }, revisionId: null, shown }), null);
});

test("only a page the form save lands on confirms it; a revision restore does not", () => {
  for (const saved of ["draft", "published", "scheduled", "unscheduled", "unpublished"]) {
    assert.ok(confirmsSubmit({ saved, notice: null }), saved);
  }
  for (const notice of ["already_published", "not_scheduled", "not_published"]) {
    assert.ok(confirmsSubmit({ saved: null, notice }), notice);
  }
  assert.ok(!confirmsSubmit({ saved: "restored", notice: null }));
  assert.ok(!confirmsSubmit({ saved: null, notice: null }));
  assert.ok(!confirmsSubmit({ saved: "other", notice: "other" }));
  // The case: a submit fails onto an error page, then Revisions, Restore in
  // the same tab: ?saved=restored with a newer revision. The copy stays.
  const marker = clearMarker({ keys: ["featherpost:draft:7"], postId: 7, revisionId: 40 });
  const confirmed = confirmsSubmit({ saved: "restored", notice: null });
  assert.deepEqual(keysToClear(marker, { postId: 7, revisionId: 41, confirmed }), []);
});

test("creating the post moves the new post's copies to its id", () => {
  const store = new Map([
    ["featherpost:offer:new", "A"],
    ["featherpost:draft:new", "D"],
    ["featherpost:draft:3", "other post"],
  ]);
  const storage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  moveCopies(storage, 12);
  assert.equal(store.get("featherpost:offer:12"), "A");
  assert.equal(store.get("featherpost:draft:12"), "D");
  assert.ok(!store.has("featherpost:offer:new"));
  assert.ok(!store.has("featherpost:draft:new"));
  assert.equal(store.get("featherpost:draft:3"), "other post");
  // Nothing to move: nothing written.
  const empty = new Map();
  moveCopies({ getItem: (k) => empty.get(k) ?? null, setItem: (k, v) => empty.set(k, v), removeItem: (k) => empty.delete(k) }, 5);
  assert.equal(empty.size, 0);
  // Storage that throws is ignored.
  moveCopies({ getItem() { throw new Error("blocked"); } }, 5);
});

test("a moved pre-create copy counts as made from the new post's revision", () => {
  const store = new Map([
    ["featherpost:draft:new", JSON.stringify({ title: "T", content: doc("typed"), saved_at: "x", base_revision: null })],
  ]);
  const storage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  moveCopies(storage, 12, 40);
  const moved = JSON.parse(store.get("featherpost:draft:12"));
  assert.equal(moved.base_revision, 40);
  // So the next open of post 12 (still at revision 40) offers it.
  const choice = pickOffer({
    pending: null,
    local: moved,
    autosave: null,
    revisionId: 40,
    revisionAt: "2026-12-09T00:00:00Z",
    shown: { title: "", content: doc("") },
  });
  assert.equal(choice?.source, "local");
  // A copy that is not JSON is moved as it is.
  store.set("featherpost:draft:new", "not json");
  moveCopies(storage, 13, 41);
  assert.equal(store.get("featherpost:draft:13"), "not json");
});

test("each stop code has its own message", () => {
  assert.equal(stopMessageKey({ code: "unauthenticated", kept: true }), "signed_out");
  assert.equal(stopMessageKey({ code: "csrf", kept: true }), "signed_out");
  assert.equal(stopMessageKey({ code: "csrf", kept: false }), "save_failed");
  assert.equal(stopMessageKey({ code: "too_large" }), "too_large");
  assert.equal(stopMessageKey({ code: "invalid_content" }), "invalid_content");
  assert.equal(stopMessageKey({ code: "in_trash" }), "in_trash");
  assert.equal(stopMessageKey({ code: "conflict" }), "stop_conflict");
  assert.equal(stopMessageKey({ code: "invalid_input" }), "stop_invalid_input");
  assert.equal(stopMessageKey({ code: "bad_request" }), "stop_bad_request");
  assert.equal(stopMessageKey({ code: "something_new" }), "save_failed");
});

test("the tab title of a new post becomes the edit title once created", () => {
  assert.equal(createdTitle("New post · Featherpost", "New post", "Edit post"), "Edit post · Featherpost");
  assert.equal(createdTitle("Bài mới · Featherpost", "Bài mới", "Sửa bài"), "Sửa bài · Featherpost");
  // Already changed: left alone.
  assert.equal(createdTitle("Edit post · Featherpost", "New post", "Edit post"), "Edit post · Featherpost");
});

test("leaving while an image is still uploading warns", () => {
  const idle = { kind: "idle" };
  assert.equal(leaveWarning({ state: idle, settingsDirty: false, submitting: false, uploading: true }), true);
  assert.equal(leaveWarning({ state: idle, settingsDirty: false, submitting: false, uploading: false }), false);
  assert.equal(leaveWarning({ state: idle, settingsDirty: false, submitting: false }), false);
});
