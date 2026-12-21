import { test } from "node:test";
import assert from "node:assert/strict";
import { titleMatches } from "../src/site_reset.js";

test("the typed name matches when trimmed", () => {
  assert.equal(titleMatches("Ghi chép nhỏ", "Ghi chép nhỏ"), true);
  assert.equal(titleMatches("  Ghi chép nhỏ \n", "Ghi chép nhỏ"), true);
});

test("case and inner spaces count", () => {
  assert.equal(titleMatches("ghi chép nhỏ", "Ghi chép nhỏ"), false);
  assert.equal(titleMatches("Ghi  chép nhỏ", "Ghi chép nhỏ"), false);
  assert.equal(titleMatches("", "Ghi chép nhỏ"), false);
});
