import { test } from "node:test";
import assert from "node:assert/strict";
import { linkAllowed, imageAllowed } from "../src/toolbar.js";
import { countWords, readingMinutes, splitTags, wordCountKey } from "../src/settings.js";

test("links follow render::doc: http(s), mailto, /path, #fragment", () => {
  for (const ok of ["https://example.com", "http://a.b/c?d=e", "mailto:a@b.c", "/posts/x", "#part", "HTTPS://X.Y"]) {
    assert.ok(linkAllowed(ok), ok);
  }
  for (const bad of ["javascript:alert(1)", "//evil.com", "ftp://x", "data:text/html,x", "example.com", "tel:123", "", "/\\evil.com", "/\t/x", "https://"]) {
    assert.ok(!linkAllowed(bad), bad);
  }
});

test("images need an absolute http(s) address or a stored image URL", () => {
  assert.ok(imageAllowed("https://example.com/a.png"));
  assert.ok(imageAllowed("http://example.com/a.png"));
  assert.ok(imageAllowed("HTTPS://example.com/a.png"));
  assert.ok(imageAllowed("  https://example.com/a.png "));
  for (const bad of ["/media/a.png", "data:image/png;base64,AA", "javascript:x", "a.png", "", "http:example.com/a.png", "https:/x.y/a.png", "https://", "https://x.y/\ta.png", "mailto:a@b.c"]) {
    assert.ok(!imageAllowed(bad), bad);
  }
  // render::media_url: /media/<aa>/<sha256>.<ext>, aa = the hash's first two characters.
  const hash = "ab" + "0123456789abcdef".repeat(3) + "0123456789abcd";
  assert.equal(hash.length, 64);
  for (const ext of ["png", "jpg", "gif", "webp"]) assert.ok(imageAllowed(`/media/ab/${hash}.${ext}`), ext);
  assert.ok(imageAllowed(` /media/ab/${hash}.jpg `));
  for (const bad of [
    "/media/../x",
    `/media/cd/${hash}.jpg`,
    `/media/ab/${hash}-640.webp`,
    `/media/ab/${hash}.svg`,
    `/media/ab/${hash}.JPG`,
    `/media/AB/${hash.toUpperCase()}.jpg`,
    `/media/ab/${hash}.jpg?x=1`,
    `/media/ab/${hash.slice(1)}.jpg`,
    `//media/ab/${hash}.jpg`,
    `/media/ab/${hash}.jpg/`,
  ]) {
    assert.ok(!imageAllowed(bad), bad);
  }
});

test("word count and reading time at 200 words a minute, rounded up, at least 1", () => {
  assert.equal(countWords(""), 0);
  assert.equal(countWords("  \n "), 0);
  assert.equal(countWords("xin chào  thế\ngiới"), 4);
  assert.equal(readingMinutes(0), 1);
  assert.equal(readingMinutes(200), 1);
  assert.equal(readingMinutes(201), 2);
});

test("an empty post shows no reading time", () => {
  assert.equal(wordCountKey(0), "word_count_zero");
  assert.equal(wordCountKey(1), "word_count_one");
  assert.equal(wordCountKey(2), "word_count");
});

test("tags split on commas without blanks or repeats", () => {
  assert.deepEqual(splitTags(" rust, Web ,, rust , web, Việt "), ["rust", "Web", "Việt"]);
  assert.deepEqual(splitTags(""), []);
});

test("editor.css styles every post font through the inline style TipTap writes", async () => {
  const { readFileSync } = await import("node:fs");
  const css = readFileSync(new URL("../src/editor.css", import.meta.url), "utf8");
  const FONTS = ["Literata", "Be Vietnam Pro", "Lora", "Noto Serif", "Inter", "Source Serif 4", "Merriweather", "Playfair Display", "Montserrat", "Nunito"];
  for (const font of FONTS) {
    assert.ok(css.includes(`[style*="font-family: ${font}"]`), font);
  }
  assert.ok(!/^\.font-[a-z0-9-]+ \{/m.test(css), "class rules never match the editor's markup");
});
