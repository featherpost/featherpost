import { test } from "node:test";
import assert from "node:assert/strict";
import { calloutKindOf } from "../src/nodes/callout.js";

/** A stand-in for an element with only attributes. */
const elem = (attrs) => ({ getAttribute: (name) => attrs[name] ?? null });

test("the kind comes from the class render::doc writes", () => {
  assert.equal(calloutKindOf(elem({ class: "callout callout-tip" })), "tip");
  assert.equal(calloutKindOf(elem({ class: "callout callout-warning extra" })), "warning");
});

test("data-kind is the fallback (HTML the editor wrote before)", () => {
  assert.equal(calloutKindOf(elem({ class: "callout", "data-kind": "warning" })), "warning");
});

test("unknown kinds become note", () => {
  assert.equal(calloutKindOf(elem({ class: "callout callout-evil" })), "note");
  assert.equal(calloutKindOf(elem({ class: "callout", "data-kind": "evil" })), "note");
  assert.equal(calloutKindOf(elem({})), "note");
});
