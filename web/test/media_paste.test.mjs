import { test } from "node:test";
import assert from "node:assert/strict";
import { getSchema } from "@tiptap/core";
import { EditorState, TextSelection } from "@tiptap/pm/state";
import { extensions, uploadPlugin, uploadKey, uploadPos, uploadCount, finishUpload, failUpload, uploadBatch } from "../src/extensions.js";

const schema = getSchema(extensions());
const para = (text) => ({ type: "paragraph", content: text ? [{ type: "text", text }] : [] });
const docOf = (...paras) => schema.nodeFromJSON({ type: "doc", content: paras });
const fresh = (doc) => EditorState.create({ schema, doc, plugins: [uploadPlugin({ render: () => null })] });
const hello = docOf(para("Hello world"));

/** What the document shows, in order: text of each paragraph, src of each image. */
function blocks(state) {
  const out = [];
  state.doc.forEach((n) => {
    if (n.type.name === "image") out.push(n.attrs.src);
    else if (n.textContent) out.push(n.textContent);
  });
  return out;
}

/** Start uploads 1..n at `pos`, finish them in `order` (ids); failed ids in `fail`. */
function run(doc, pos, n, order, fail = []) {
  let state = fresh(doc);
  const ids = Array.from({ length: n }, (_, i) => i + 1);
  state = state.apply(state.tr.setMeta(uploadKey, { add: ids.map((id) => ({ id, pos })) }));
  assert.equal(uploadCount(state), n);
  const batch = uploadBatch(ids);
  for (const id of order) {
    const outcome = fail.includes(id) ? { error: new Error("no") } : { item: { url: `/m/${id}`, alt: "" } };
    for (const ready of batch.settle(id, outcome)) {
      state = state.apply(
        ready.outcome.item
          ? finishUpload(state, ready.id, { src: ready.outcome.item.url, alt: "" }, ready.later)
          : failUpload(state, ready.id),
      );
    }
  }
  assert.equal(uploadCount(state), 0, "no placeholder left");
  return state;
}

test("a pending upload is a decoration, not content", () => {
  let state = fresh(hello);
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 1, pos: 7 } }));
  assert.equal(uploadPos(state, 1), 7);
  assert.equal(uploadCount(state), 1);
  assert.deepEqual(state.doc.toJSON(), hello.toJSON());
  state = state.apply(state.tr.insertText("Oh ", 1));
  assert.equal(uploadPos(state, 1), 10);
});

const orders = [
  [1, 2, 3],
  [3, 1, 2],
  [2, 3, 1],
];

test("several uploads in the middle of a paragraph keep their order", () => {
  for (const order of orders) {
    assert.deepEqual(blocks(run(hello, 7, 3, order)), ["Hello ", "/m/1", "/m/2", "/m/3", "world"], `${order}`);
  }
});

test("several uploads at the end of a paragraph keep their order", () => {
  for (const order of orders) {
    assert.deepEqual(blocks(run(hello, 12, 3, order)), ["Hello world", "/m/1", "/m/2", "/m/3"], `${order}`);
  }
});

test("several uploads at the start of a paragraph keep their order", () => {
  for (const order of orders) {
    assert.deepEqual(blocks(run(hello, 1, 3, order)), ["/m/1", "/m/2", "/m/3", "Hello world"], `${order}`);
  }
});

test("several uploads in an empty paragraph are all kept, in order", () => {
  const doc = docOf(para("A"), para(""), para("B"));
  for (const order of orders) {
    assert.deepEqual(blocks(run(doc, 4, 3, order)), ["A", "/m/1", "/m/2", "/m/3", "B"], `${order}`);
  }
});

test("several uploads in an empty document are all kept, in order", () => {
  for (const order of orders) {
    assert.deepEqual(blocks(run(docOf(para("")), 1, 3, order)), ["/m/1", "/m/2", "/m/3"], `${order}`);
  }
});

test("a failed upload leaves the others in order", () => {
  assert.deepEqual(blocks(run(hello, 12, 3, [3, 2, 1], [2])), ["Hello world", "/m/1", "/m/3"]);
  assert.deepEqual(blocks(run(hello, 12, 3, [1, 2, 3], [1])), ["Hello world", "/m/2", "/m/3"]);
});

test("an upload whose placeholder was deleted goes to the caret", () => {
  let state = fresh(docOf(para("Hello world"), para("Bye")));
  state = state.apply(state.tr.setMeta(uploadKey, { add: { id: 1, pos: 7 } }));
  // The first paragraph is deleted, the caret is at the end of "Bye".
  state = state.apply(state.tr.delete(0, 13));
  assert.equal(uploadPos(state, 1), null);
  state = state.apply(state.tr.setSelection(TextSelection.create(state.doc, 4)));
  state = state.apply(finishUpload(state, 1, { src: "/m/1", alt: "" }));
  assert.deepEqual(blocks(state), ["Bye", "/m/1"]);
});

test("uploadBatch hands results over in the order the uploads started", () => {
  const b = uploadBatch([1, 2, 3]);
  assert.deepEqual(b.settle(2, "b"), []);
  assert.deepEqual(b.settle(1, "a"), [
    { id: 1, outcome: "a", later: [2, 3] },
    { id: 2, outcome: "b", later: [3] },
  ]);
  assert.deepEqual(b.settle(3, "c"), [{ id: 3, outcome: "c", later: [] }]);
});
