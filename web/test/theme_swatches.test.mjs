import { test } from "node:test";
import assert from "node:assert/strict";
import { matchingSwatch } from "../src/theme_swatches.js";

test("a colour matches its swatch, case ignored", () => {
  const colors = ["#15171c", "#2448a8"];
  assert.equal(matchingSwatch("#2448A8", colors), "#2448a8");
  assert.equal(matchingSwatch("#15171c", colors), "#15171c");
});

test("another colour matches none", () => {
  assert.equal(matchingSwatch("#ff0000", ["#15171c"]), null);
  assert.equal(matchingSwatch("", ["#15171c"]), null);
});
