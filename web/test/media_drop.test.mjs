import { test } from "node:test";
import assert from "node:assert/strict";
import { carriesFiles, droppedImages, showsDropAnswer, uploadForm } from "../src/media_drop.js";

const file = (name, type) => ({ name, type });

test("only image files are sent", () => {
  const files = [file("a.png", "image/png"), file("clip.mov", "video/quicktime"), file("b.webp", "image/webp"), file("x", "")];
  assert.deepEqual(
    droppedImages(files).map((f) => f.name),
    ["a.png", "b.webp"],
  );
  assert.deepEqual(droppedImages(null), []);
});

test("a drag of files is told apart from a drag of text", () => {
  assert.equal(carriesFiles({ types: ["Files"] }), true);
  assert.equal(carriesFiles({ types: ["text/plain"] }), false);
  assert.equal(carriesFiles(null), false);
});

test("the form sends the token first, then each file", () => {
  const sent = [];
  const data = { append: (...args) => sent.push(args) };
  const a = file("a.png", "image/png");
  uploadForm(data, "tok", [a]);
  assert.deepEqual(sent, [["_csrf", "tok"], ["file", a, "a.png"]]);
});

test("only the library's own answers to a drop are shown", () => {
  assert.equal(showsDropAnswer({ ok: true, status: 200 }), true);
  assert.equal(showsDropAnswer({ ok: false, status: 422 }), true);
  for (const status of [413, 500, 502, 403]) assert.equal(showsDropAnswer({ ok: false, status }), false);
  assert.equal(showsDropAnswer(null), false);
});
