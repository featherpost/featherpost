import { test } from "node:test";
import assert from "node:assert/strict";
import { getSchema } from "@tiptap/core";
import { EditorState } from "@tiptap/pm/state";
import { extensions, uploadPlugin, uploadKey, uploadPos, finishUpload } from "../src/extensions.js";

const schema = getSchema(extensions());
const doc = schema.nodeFromJSON({
  type: "doc",
  content: [{ type: "paragraph", content: [{ type: "text", text: "Hello world" }] }],
});
const fresh = () => EditorState.create({ schema, doc, plugins: [uploadPlugin({ render: () => null })] });

test("a pending upload is a decoration, not content", () => {
  let state = fresh();
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 1, pos: 7 } }));
  assert.equal(uploadPos(state, 1), 7);
  assert.deepEqual(state.doc.toJSON(), doc.toJSON());
  // Typing before it moves it along.
  state = state.apply(state.tr.insertText("Oh ", 1));
  assert.equal(uploadPos(state, 1), 10);
});

test("a finished upload puts the image where its placeholder was", () => {
  let state = fresh();
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 1, pos: 7 } }));
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 2, pos: 7 } }));
  state = state.apply(finishUpload(state, 1, { src: "/media/aa/1.png", alt: "one" }));
  state = state.apply(finishUpload(state, 2, { src: "/media/aa/2.png", alt: "" }));
  assert.equal(uploadPos(state, 1), null);
  assert.equal(uploadPos(state, 2), null);
  const images = [];
  state.doc.descendants((n) => {
    if (n.type.name === "image") images.push(n.attrs.src);
  });
  // In the order they were added.
  assert.deepEqual(images, ["/media/aa/1.png", "/media/aa/2.png"]);
  assert.equal(state.doc.textContent, "Hello world");
});

test("a failed upload only removes its placeholder", () => {
  let state = fresh();
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 1, pos: 3 } }));
  state = state.apply(state.tr.setMeta(uploadKey, { remove: 1 }));
  assert.equal(uploadPos(state, 1), null);
  assert.deepEqual(state.doc.toJSON(), doc.toJSON());
  // An upload whose placeholder is gone inserts nothing.
  assert.equal(finishUpload(state, 1, { src: "/media/aa/1.png", alt: "" }), null);
});
