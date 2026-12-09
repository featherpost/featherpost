import { test } from "node:test";
import assert from "node:assert/strict";
import { options } from "../build-options.mjs";

test("the bundle keeps the licence notices of its packages", () => {
  // MIT and BSD ask for their notice to ship with the code: esbuild moves
  // the `/*! ... */` and `@license` comments to the end of each file.
  assert.equal(options.legalComments, "eof");
});
