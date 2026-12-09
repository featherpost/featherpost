import { test } from "node:test";
import assert from "node:assert/strict";
import { PREVIEW_WINDOW, previewSubmit } from "../src/preview.js";

/** A fake submit event, preview form, autosave and window opener. */
function setup(kind) {
  const log = [];
  let release;
  const event = { defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
  const form = { target: "_blank", submit() { log.push(`submit:${this.target}`); } };
  const autosave = {
    state: () => ({ kind }),
    flush() {
      log.push("flush");
      return new Promise((resolve) => (release = resolve));
    },
  };
  const openWindow = (url, name) => log.push(`open:${name}`);
  return { log, event, form, autosave, openWindow, release: () => release() };
}

for (const kind of ["idle", "saved", "stopped"]) {
  test(`nothing to save (${kind}): the browser submits the preview form itself`, async () => {
    const s = setup(kind);
    const flushed = await previewSubmit(s.event, s);
    assert.equal(flushed, false);
    assert.equal(s.event.defaultPrevented, false);
    assert.deepEqual(s.log, []);
  });
}

for (const kind of ["pending", "saving", "error"]) {
  test(`unsaved text (${kind}): open the tab now, save, then submit into it`, async () => {
    const s = setup(kind);
    const done = previewSubmit(s.event, s);
    assert.equal(s.event.defaultPrevented, true);
    // The tab opens during the click, before waiting, so popup blockers allow it.
    assert.deepEqual(s.log, [`open:${PREVIEW_WINDOW}`, "flush"]);
    s.release();
    assert.equal(await done, true);
    assert.deepEqual(s.log, [`open:${PREVIEW_WINDOW}`, "flush", `submit:${PREVIEW_WINDOW}`]);
    // Later previews go to a new tab again.
    assert.equal(s.form.target, "_blank");
  });
}

test("a blocked popup: the preview opens in this tab once saved", async () => {
  const s = setup("pending");
  s.openWindow = (url, name) => {
    s.log.push(`open:${name}`);
    return null;
  };
  const done = previewSubmit(s.event, s);
  s.release();
  assert.equal(await done, true);
  assert.deepEqual(s.log, [`open:${PREVIEW_WINDOW}`, "flush", "submit:_self"]);
  assert.equal(s.form.target, "_blank");
});
