import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { getSchema } from "@tiptap/core";
import { Node } from "@tiptap/pm/model";
import { extensions } from "../src/extensions.js";

// The Markdown importer's goldens (tests/fixtures/markdown/*.json) are what
// the editor opens after an import: each must load into the editor schema.
const dir = new URL("../../tests/fixtures/markdown/", import.meta.url);
const goldens = readdirSync(dir).filter((name) => name.endsWith(".json")).sort();

test("there are import goldens", () => {
  assert.ok(goldens.length >= 7, goldens.join(", "));
});

/** Mark names of every text node, in document order. */
function jsonMarks(node, out = []) {
  if (node.type === "text") out.push((node.marks ?? []).map((m) => m.type).join(","));
  for (const child of node.content ?? []) jsonMarks(child, out);
  return out;
}

function docMarks(doc) {
  const out = [];
  doc.descendants((node) => {
    if (node.isText) out.push(node.marks.map((m) => m.type.name).join(","));
  });
  return out;
}

for (const name of goldens) {
  test(`${name} loads in the editor schema`, () => {
    const schema = getSchema(extensions());
    const json = JSON.parse(readFileSync(new URL(name, dir), "utf8"));
    const doc = Node.fromJSON(schema, json);
    doc.check();
    assert.equal(doc.type.name, "doc");
    assert.ok(doc.childCount > 0);
    // fromJSON sorts marks into schema order; the golden must already be in it.
    assert.deepEqual(jsonMarks(json), docMarks(doc));
  });
}
