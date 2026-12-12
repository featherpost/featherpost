import { test } from "node:test";
import assert from "node:assert/strict";
import { canShare, shareData, closeOtherMenus } from "../src/share.js";

test("share needs navigator.share", () => {
  assert.equal(canShare({ share() {} }), true);
  assert.equal(canShare({}), false);
  assert.equal(canShare(undefined), false);
});

test("share data carries the link and a title when there is one", () => {
  assert.deepEqual(shareData("https://a.test/admin/invite/ab", "Invite"), {
    url: "https://a.test/admin/invite/ab",
    title: "Invite",
  });
  assert.deepEqual(shareData("https://a.test/x", ""), { url: "https://a.test/x" });
  assert.deepEqual(shareData("https://a.test/x", null), { url: "https://a.test/x" });
});

test("opening one row menu closes the others", () => {
  const menus = [{ open: true }, { open: true }, { open: false }];
  closeOtherMenus(menus, menus[1]);
  assert.deepEqual(
    menus.map((m) => m.open),
    [false, true, false],
  );
  closeOtherMenus(menus, null);
  assert.deepEqual(
    menus.map((m) => m.open),
    [false, false, false],
  );
});
