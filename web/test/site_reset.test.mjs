import { test } from "node:test";
import assert from "node:assert/strict";
import { titleMatches } from "../src/site_reset.js";

test("the typed word matches when trimmed", () => {
  assert.equal(titleMatches("GHICHEPNHO", "GHICHEPNHO"), true);
  assert.equal(titleMatches("  GHICHEPNHO \n", "GHICHEPNHO"), true);
});

test("case, accents and inner spaces count", () => {
  assert.equal(titleMatches("ghichepnho", "GHICHEPNHO"), false);
  assert.equal(titleMatches("Ghi chép nhỏ", "GHICHEPNHO"), false);
  assert.equal(titleMatches("GHI CHEP NHO", "GHICHEPNHO"), false);
  assert.equal(titleMatches("", "GHICHEPNHO"), false);
});
