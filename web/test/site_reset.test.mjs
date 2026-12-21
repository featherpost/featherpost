import { test } from "node:test";
import assert from "node:assert/strict";
import { titleMatches, typedWrong } from "../src/site_reset.js";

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

test("a word still being typed is not wrong yet", () => {
  assert.equal(typedWrong("", "GHICHEPNHO"), false);
  assert.equal(typedWrong("GHICHEP", "GHICHEPNHO"), false);
  assert.equal(typedWrong("GHICHEPNHO", "GHICHEPNHO"), false);
});

test("anything else typed is wrong at once", () => {
  assert.equal(typedWrong("ghi", "GHICHEPNHO"), true);
  assert.equal(typedWrong("GHICHEPNHO ", "GHICHEPNHO"), true);
  assert.equal(typedWrong("Ghi chép nhỏ", "GHICHEPNHO"), true);
});
