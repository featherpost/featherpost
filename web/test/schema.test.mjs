import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { getSchema } from "@tiptap/core";
import { extensions } from "../src/extensions.js";
import { parseVideoUrl } from "../src/nodes/embed.js";

const contract = JSON.parse(readFileSync(new URL("../schema.json", import.meta.url), "utf8"));
// The root node is structure only; the renderer does not list it.
const STRUCTURE_ONLY = new Set(["doc"]);

test("schema matches schema.json", () => {
  const schema = getSchema(extensions());
  const nodes = Object.keys(schema.nodes).filter((n) => !STRUCTURE_ONLY.has(n)).sort();
  const marks = Object.keys(schema.marks).sort();
  assert.deepEqual(nodes, contract.nodes);
  assert.deepEqual(marks, contract.marks);
});

test("parseVideoUrl accepts YouTube and Vimeo forms and rejects others", () => {
  const yt = { provider: "youtube", id: "dQw4w9WgXcQ" };
  assert.deepEqual(parseVideoUrl("https://www.youtube.com/watch?v=dQw4w9WgXcQ"), yt);
  assert.deepEqual(parseVideoUrl("https://youtube.com/watch?v=dQw4w9WgXcQ&t=3"), yt);
  assert.deepEqual(parseVideoUrl("https://youtu.be/dQw4w9WgXcQ"), yt);
  assert.deepEqual(parseVideoUrl("https://www.youtube.com/shorts/dQw4w9WgXcQ"), yt);
  assert.deepEqual(parseVideoUrl("https://vimeo.com/123456789"), { provider: "vimeo", id: "123456789" });
  assert.equal(parseVideoUrl("https://evil.example/watch?v=dQw4w9WgXcQ"), null);
  assert.equal(parseVideoUrl("https://www.youtube.com/watch?v=short"), null);
  assert.equal(parseVideoUrl("https://vimeo.com/abc"), null);
  assert.equal(parseVideoUrl("javascript:alert(1)"), null);
  assert.equal(parseVideoUrl("not a url"), null);
});
