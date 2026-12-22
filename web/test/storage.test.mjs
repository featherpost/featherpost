import { test } from "node:test";
import assert from "node:assert/strict";
import { cardState, countLabel, nextPoll, selectAllState } from "../src/storage.js";

test("polls every 2 s while the run is running", () => {
  assert.equal(nextPoll({ status: "running" }), 2000);
});

test("stops once the run has ended or there is none", () => {
  assert.equal(nextPoll({ status: "done" }), null);
  assert.equal(nextPoll({ status: "failed" }), null);
  assert.equal(nextPoll({ status: "interrupted" }), null);
  assert.equal(nextPoll(null), null);
});

test("the card shows handled / total", () => {
  assert.deepEqual(cardState({ done: 12, total: 38 }), { pct: 31, label: "12 / 38" });
  assert.deepEqual(cardState({ done: 10, skipped: 2, total: 38 }), { pct: 31, label: "12 / 38" });
  assert.deepEqual(cardState({ done: 0, total: 0 }), { pct: 0, label: "0 / 0" });
});

test("select all is checked, mixed or clear", () => {
  assert.deepEqual(selectAllState(38, 38), { checked: true, indeterminate: false });
  assert.deepEqual(selectAllState(5, 38), { checked: false, indeterminate: true });
  assert.deepEqual(selectAllState(0, 38), { checked: false, indeterminate: false });
  assert.deepEqual(selectAllState(0, 0), { checked: false, indeterminate: false });
});

test("the confirm button counts the ticked items", () => {
  assert.equal(countLabel("Recompress {n} images", 2), "Recompress 2 images");
  assert.equal(countLabel("Nén lại {n} ảnh", 0), "Nén lại 0 ảnh");
  assert.equal(countLabel("Recompress {n} images", 1, "Recompress {n} image"), "Recompress 1 image");
  assert.equal(countLabel("Recompress {n} images", 1), "Recompress 1 images");
});
