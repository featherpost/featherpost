// The resize script the server adds to every page of an HTML post
// (assets/pages/resize.js), run against a fake window and document.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const SOURCE = readFileSync(new URL("../../assets/pages/resize.js", import.meta.url), "utf8");

/**
 * Run the script in a frame whose viewport is `viewport` px tall, whose
 * `<html>` box is `html` px tall and whose `<body>` content is `body` px
 * tall; return the heights it posts to the parent.
 */
function run({ viewport, html, body, framed = true }) {
  const posted = [];
  const parent = {
    postMessage(message, target) {
      // A plain copy: objects made in the script's context have another prototype.
      posted.push({ message: JSON.parse(JSON.stringify(message)), target });
    },
  };
  const window = {
    requestAnimationFrame: (callback) => callback(),
    addEventListener() {},
  };
  window.parent = framed ? parent : window;
  const document = {
    documentElement: {
      // Like a browser: never less than the viewport.
      scrollHeight: Math.max(viewport, html, body),
      getBoundingClientRect: () => ({ height: html }),
    },
    body: { scrollHeight: body },
  };
  vm.runInNewContext(SOURCE, { window, document });
  return posted;
}

test("a short page asks for its own height, not the frame's", () => {
  const posted = run({ viewport: 720, html: 350.4, body: 318 });
  assert.equal(posted.length, 1);
  assert.deepEqual(posted[0].message, { featherpost: "height", value: 351 });
  assert.equal(posted[0].target, "*");
});

test("a tall page asks for all of its height", () => {
  const posted = run({ viewport: 720, html: 1632, body: 1600 });
  assert.equal(posted[0].message.value, 1632);
});

test("content overflowing the body counts", () => {
  const posted = run({ viewport: 720, html: 400, body: 900 });
  assert.equal(posted[0].message.value, 900);
});

test("a page opened on its own posts nothing", () => {
  assert.deepEqual(run({ viewport: 720, html: 350, body: 300, framed: false }), []);
});
