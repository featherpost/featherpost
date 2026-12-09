import { test } from "node:test";
import assert from "node:assert/strict";
import { linkAllowed, imageAllowed, FONTS } from "../src/toolbar.js";
import { countWords, readingMinutes, splitTags } from "../src/settings.js";

test("links follow render::doc: http(s), mailto, /path, #fragment", () => {
  for (const ok of ["https://example.com", "http://a.b/c?d=e", "mailto:a@b.c", "/posts/x", "#part", "HTTPS://X.Y"]) {
    assert.ok(linkAllowed(ok), ok);
  }
  for (const bad of ["javascript:alert(1)", "//evil.com", "ftp://x", "data:text/html,x", "example.com", "tel:123", "", "/\\evil.com", "/\t/x", "https://"]) {
    assert.ok(!linkAllowed(bad), bad);
  }
});

test("images need an absolute http(s) address", () => {
  assert.ok(imageAllowed("https://example.com/a.png"));
  assert.ok(imageAllowed("http://example.com/a.png"));
  assert.ok(imageAllowed("HTTPS://example.com/a.png"));
  assert.ok(imageAllowed("  https://example.com/a.png "));
  for (const bad of ["/media/a.png", "data:image/png;base64,AA", "javascript:x", "a.png", "", "http:example.com/a.png", "https:/x.y/a.png", "https://", "https://x.y/\ta.png", "mailto:a@b.c"]) {
    assert.ok(!imageAllowed(bad), bad);
  }
});

test("fonts match render::doc FONTS", () => {
  assert.deepEqual(FONTS, ["Literata", "Be Vietnam Pro", "Lora", "Noto Serif", "Inter", "Source Serif 4"]);
  assert.ok(FONTS.includes("Inter") && FONTS.includes("Source Serif 4"));
});

test("word count and reading time at 200 words a minute, rounded up, at least 1", () => {
  assert.equal(countWords(""), 0);
  assert.equal(countWords("  \n "), 0);
  assert.equal(countWords("xin chào  thế\ngiới"), 4);
  assert.equal(readingMinutes(0), 1);
  assert.equal(readingMinutes(200), 1);
  assert.equal(readingMinutes(201), 2);
});

test("tags split on commas without blanks or repeats", () => {
  assert.deepEqual(splitTags(" rust, Web ,, rust , web, Việt "), ["rust", "Web", "Việt"]);
  assert.deepEqual(splitTags(""), []);
});
