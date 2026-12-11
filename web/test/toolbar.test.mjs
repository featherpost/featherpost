import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { withId, fontOptions, TEXT_COLORS, HIGHLIGHTS, COLOR_NAMES } from "../src/toolbar.js";

test("withId adds an id to aria-describedby once", () => {
  assert.equal(withId(null, "e"), "e");
  assert.equal(withId("", "e"), "e");
  assert.equal(withId("hint", "e"), "e hint");
  assert.equal(withId("e hint", "e"), "e hint");
  // Repeated validation: still once.
  let value = "hint";
  for (let i = 0; i < 3; i++) value = withId(value, "e");
  assert.equal(value, "e hint");
});

test("every palette colour has a name in both catalogs", () => {
  const catalogs = ["en", "vi"].map((l) =>
    readFileSync(new URL(`../../templates/admin/locales/${l}.toml`, import.meta.url), "utf8"),
  );
  for (const c of [...TEXT_COLORS, ...HIGHLIGHTS]) {
    const name = COLOR_NAMES[c];
    assert.ok(name, `name for ${c}`);
    for (const catalog of catalogs) assert.ok(catalog.includes(`"editor.color_${name}" =`), `${name}`);
  }
});

test("the font menu offers the default and the given families", () => {
  const labels = (list) => fontOptions(list, "Mặc định");
  assert.deepEqual(labels(["Lora", "Nunito"]), [["", "Mặc định"], ["Lora", "Lora"], ["Nunito", "Nunito"]]);
  assert.deepEqual(labels(undefined), [["", "Mặc định"]]);
  assert.deepEqual(labels("nope"), [["", "Mặc định"]]);
});
