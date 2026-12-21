import { test } from "node:test";
import assert from "node:assert/strict";
import { titleMatches } from "../src/site_reset.js";

test("only the exact word matches", () => {
  assert.equal(titleMatches("GHICHEPNHO", "GHICHEPNHO"), true);
  assert.equal(titleMatches("GHICHEPNHO ", "GHICHEPNHO"), false);
  assert.equal(titleMatches(" GHICHEPNHO", "GHICHEPNHO"), false);
});

test("case, accents and inner spaces count", () => {
  assert.equal(titleMatches("ghichepnho", "GHICHEPNHO"), false);
  assert.equal(titleMatches("Ghi chép nhỏ", "GHICHEPNHO"), false);
  assert.equal(titleMatches("GHI CHEP NHO", "GHICHEPNHO"), false);
  assert.equal(titleMatches("", "GHICHEPNHO"), false);
});
