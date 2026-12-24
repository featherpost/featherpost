import { test } from "node:test";
import assert from "node:assert/strict";
import { fieldChanged, formChanged, initSaveChanges } from "../src/save_changes.js";

const text = (name, saved, value = saved) => ({ name, type: "text", defaultValue: saved, value });
const box = (type, saved, checked = saved) => ({ name: "b", type, defaultChecked: saved, checked, value: "on", defaultValue: "on" });
const select = (options) => ({ name: "s", type: "select-one", options });
const option = (defaultSelected, selected) => ({ defaultSelected, selected });

function fakeForm(elements, { refused = false, unsaved = false } = {}) {
  const listeners = {};
  return {
    elements,
    hasAttribute: (name) => unsaved && name === "data-unsaved",
    querySelector: () => (refused ? {} : null),
    addEventListener: (type, run) => (listeners[type] = run),
    fire: (type) => listeners[type](),
  };
}

test("a text field is changed while it differs from the saved value", () => {
  assert.equal(fieldChanged(text("title", "Blog")), false);
  assert.equal(fieldChanged(text("title", "Blog", "Blog 2")), true);
});

test("checkboxes and radios compare the tick, not the value", () => {
  assert.equal(fieldChanged(box("checkbox", true)), false);
  assert.equal(fieldChanged(box("checkbox", true, false)), true);
  assert.equal(fieldChanged(box("radio", false, true)), true);
});

test("a select compares the chosen option", () => {
  assert.equal(fieldChanged(select([option(true, true), option(false, false)])), false);
  assert.equal(fieldChanged(select([option(true, false), option(false, true)])), true);
});

test("a select whose saved value is not listed counts as changed", () => {
  assert.equal(fieldChanged(select([option(false, true), option(false, false)])), true);
});

test("a colour ignores case: browsers lower it", () => {
  assert.equal(fieldChanged({ name: "c", type: "color", defaultValue: "#2448A8", value: "#2448a8" }), false);
});

test("fields that are not sent, hidden or marked do not count", () => {
  assert.equal(fieldChanged(text("", "a", "b")), false);
  assert.equal(fieldChanged({ ...text("x", "a", "b"), disabled: true }), false);
  assert.equal(fieldChanged({ ...text("x", "a", "b"), type: "hidden" }), false);
  assert.equal(fieldChanged({ ...text("x", "", "b"), hasAttribute: (n) => n === "data-save-ignore" }), false);
  assert.equal(fieldChanged({ name: "x", type: "submit", value: "a", defaultValue: "b" }), false);
});

test("a refused form still holds unsaved values", () => {
  assert.equal(formChanged(fakeForm([text("t", "a")])), false);
  assert.equal(formChanged(fakeForm([text("t", "a")], { refused: true })), true);
  assert.equal(formChanged(fakeForm([text("t", "a")], { unsaved: true })), true);
});

test("the button follows the form, and goes off again when the change is undone", () => {
  const field = text("title", "Blog");
  const form = fakeForm([field]);
  const button = { form, disabled: false };
  const win = { addEventListener() {} };
  initSaveChanges({ querySelectorAll: () => [button] }, win);
  assert.equal(button.disabled, true);
  field.value = "Blog 2";
  form.fire("input");
  assert.equal(button.disabled, false);
  field.value = "Blog";
  form.fire("change");
  assert.equal(button.disabled, true);
});
