import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { embedSrc, parseVideoUrl } from "../src/nodes/embed.js";

// Shared with the Rust tests (render::doc), so both sides accept the same ids.
const fixture = JSON.parse(
  readFileSync(new URL("../../tests/fixtures/editor/embeds.json", import.meta.url), "utf8"),
);

test("embedSrc follows the shared id list", () => {
  for (const { provider, id, src } of fixture.ids) {
    assert.equal(embedSrc({ provider, id }), src, `${provider} ${JSON.stringify(id)}`);
  }
});

test("embedSrc rejects missing attributes", () => {
  assert.equal(embedSrc({ provider: "youtube", id: null }), null);
  assert.equal(embedSrc({ provider: null, id: "dQw4w9WgXcQ" }), null);
});

test("parseVideoUrl follows the shared URL list", () => {
  for (const { url, provider, id } of fixture.urls) {
    const expected = provider ? { provider, id } : null;
    assert.deepEqual(parseVideoUrl(url), expected, url);
  }
});
