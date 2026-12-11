import { test } from "node:test";
import assert from "node:assert/strict";
import { pickerUrl, pickerState, tileAction, tabView } from "../src/media_picker.js";

const item = (id) => ({ id, url: `/media/${id}`, thumb_url: `/media/${id}`, name: `${id}.png`, alt: "" });

test("pickerUrl encodes the search and numbers pages from 1", () => {
  assert.equal(pickerUrl("/api/v1/media", "", 1), "/api/v1/media?page=1");
  assert.equal(pickerUrl("/api/v1/media", "  ", 2), "/api/v1/media?page=2");
  assert.equal(pickerUrl("/api/v1/media", "a&b=c đỏ#x", 1), "/api/v1/media?q=a%26b%3Dc%20%C4%91%E1%BB%8F%23x&page=1");
  assert.equal(pickerUrl("/api/v1/media", " cat ", 3), "/api/v1/media?q=cat&page=3");
});

test("pages are asked for one at a time and appended", () => {
  const s = pickerState();
  s.search("");
  const first = s.want();
  assert.deepEqual([first.q, first.page, first.cached], ["", 1, null]);
  // Still loading: nothing more to ask for.
  assert.equal(s.want(), null);
  assert.equal(s.loading(), true);
  assert.equal(s.receive("", 1, { items: [item(1), item(2)], page: 1, has_more: true }), true);
  assert.equal(s.loading(), false);
  assert.equal(s.hasMore(), true);
  const second = s.want();
  assert.equal(second.page, 2);
  // A new upload shifted the list: the repeated item shows once.
  s.receive("", 2, { items: [item(2), item(3)], page: 2, has_more: false });
  assert.deepEqual(s.items().map((i) => i.id), [1, 2, 3]);
  assert.equal(s.hasMore(), false);
  assert.equal(s.want(), null);
});

test("a late answer to an older search is cached but not shown", () => {
  const s = pickerState();
  s.search("");
  s.want();
  s.search("cat");
  const cat = s.want();
  assert.equal(cat.q, "cat");
  assert.equal(s.receive("", 1, { items: [item(1)], has_more: false }), false);
  assert.deepEqual(s.items(), []);
  assert.equal(s.receive("cat", 1, { items: [item(9)], has_more: false }), true);
  assert.deepEqual(s.items().map((i) => i.id), [9]);
  // Back to the first search: its page comes from the cache.
  s.search("");
  assert.deepEqual(s.want().cached, { items: [item(1)], has_more: false });
});

test("a failed page can be asked for again", () => {
  const s = pickerState();
  s.search("x");
  s.want();
  assert.equal(s.fail("x", 1), true);
  assert.equal(s.loading(), false);
  assert.equal(s.want().page, 1);
  // A failure for a search no longer shown changes nothing.
  assert.equal(s.fail("y", 1), false);
});

test("the search is trimmed and an unchanged search keeps the list", () => {
  const s = pickerState();
  assert.equal(s.search(" a "), true);
  s.want();
  s.receive("a", 1, { items: [item(1)], has_more: false });
  assert.equal(s.search("a"), false);
  assert.deepEqual(s.items().map((i) => i.id), [1]);
});

test("a tile inserts the image, or hands the item over when choosing a cover", () => {
  const it = { ...item(5), alt: "Hồ" };
  assert.deepEqual(tileAction(it, null), { insert: { src: "/media/5", alt: "Hồ" } });
  assert.deepEqual(tileAction({ ...it, alt: undefined }, null), { insert: { src: "/media/5", alt: "" } });
  const onPick = () => {};
  assert.deepEqual(tileAction(it, onPick), { pick: it });
});

test("tabView shows one panel at a time", () => {
  assert.deepEqual(tabView("library", false), {
    tab: "library",
    hidden: { linkTab: false, libraryPanel: false, linkPanel: true },
  });
  assert.deepEqual(tabView("link", false), {
    tab: "link",
    hidden: { linkTab: false, libraryPanel: true, linkPanel: false },
  });
});

test("tabView keeps a cover choice on the library, without the Link tab", () => {
  for (const requested of ["library", "link", undefined]) {
    assert.deepEqual(tabView(requested, true), {
      tab: "library",
      hidden: { linkTab: true, libraryPanel: false, linkPanel: true },
    });
  }
});
