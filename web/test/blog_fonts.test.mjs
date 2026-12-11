import { test } from "node:test";
import assert from "node:assert/strict";
import { previewState } from "../src/blog_fonts.js";

const fonts = [
  { name: "Literata", class: "font-literata", italic: true },
  { name: "Lora", class: "font-lora", italic: true },
  { name: "Playfair Display", class: "font-playfair-display", italic: false },
];
const form = (heading, body, scale) => ({
  fonts,
  heading,
  body,
  scale,
});

test("the empty choice previews Literata and notes the theme default", () => {
  const s = previewState(form("", "", "normal"));
  assert.deepEqual(s.heading, { name: "Literata", cls: "font-literata", italic: true, note: "theme-default" });
  assert.equal(s.body.note, "theme-default");
  assert.equal(s.scaleClass, "scale-normal");
});

test("a family maps to its class and italic flag", () => {
  const s = previewState(form("Lora", "Playfair Display", "large"));
  assert.deepEqual(s.heading, { name: "Lora", cls: "font-lora", italic: true, note: "" });
  assert.equal(s.body.italic, false);
  assert.equal(s.scaleClass, "scale-large");
});
