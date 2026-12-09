import { test } from "node:test";
import assert from "node:assert/strict";
import {
  takeStatusParams,
  clearMarker,
  keysToClear,
  errorCode,
  leaveWarning,
  isSettingsField,
  submitStep,
  sameText,
  pickOffer,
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
  for (const id of ["post-summary", "post-slug", "post-tags", "publish-time"]) assert.ok(isSettingsField({ id }), id);
  for (const id of ["post-title", "post-status", "", undefined]) assert.ok(!isSettingsField({ id }), String(id));
  assert.ok(!isSettingsField(null));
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

test("the offer: a local copy newer than the server, else the server's autosave", () => {
  const shown = { title: "T", content: doc("server") };
  const local = { title: "T", content: doc("local"), saved_at: "2026-12-09T10:05:00Z" };
  const autosave = { title: "T", content: doc("auto"), saved_at: "2026-12-09T10:00:00Z" };
  assert.deepEqual(pickOffer({ local, autosave, revisionAt: "2026-12-09T09:00:00Z", shown }), { copy: local, source: "local" });
  // A local copy older than the server's text is not offered.
  const old = { ...local, saved_at: "2026-12-09T08:00:00Z" };
  assert.deepEqual(pickOffer({ local: old, autosave, revisionAt: "2026-12-09T09:00:00Z", shown }), {
    copy: autosave,
    source: "server",
  });
  assert.equal(pickOffer({ local: old, revisionAt: "2026-12-09T09:00:00Z", shown }), null);
  // A copy equal to what the page shows (the form came back with an error) is not offered.
  const same = { ...shown, saved_at: "2026-12-09T10:05:00Z" };
  assert.equal(pickOffer({ local: same, revisionAt: "2026-12-09T09:00:00Z", shown }), null);
});

test("an offer nobody answered is offered again, even after typing replaced its source", () => {
  const shown = { title: "T", content: doc("typed while the banner was up") };
  const pending = { title: "T", content: doc("recovered"), saved_at: "2026-12-09T10:00:00Z", source: "local" };
  // The local copy and the server autosave were overwritten by the new typing.
  const autosave = { title: "T", content: doc("typed while the banner was up"), saved_at: "2026-12-09T10:10:00Z" };
  assert.deepEqual(pickOffer({ pending, autosave, revisionAt: "2026-12-09T09:00:00Z", shown }), {
    copy: pending,
    source: "local",
  });
  // A newer unsaved copy wins over the old offer.
  const local = { title: "T", content: doc("newer still"), saved_at: "2026-12-09T10:20:00Z" };
  assert.deepEqual(pickOffer({ pending, local, autosave, revisionAt: "2026-12-09T09:00:00Z", shown }), {
    copy: local,
    source: "local",
  });
  // Broken entries are skipped.
  assert.equal(pickOffer({ pending: { title: "x" }, revisionAt: null, shown }), null);
});
