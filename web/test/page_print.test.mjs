// The print script of the About page (assets/pages/print.js), run against
// a fake window and document.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const SOURCE = readFileSync(new URL("../../assets/pages/print.js", import.meta.url), "utf8");
const HINT = "Open this page in a browser and choose Print.";

/** An event target that keeps its listeners, like a window or a button. */
function target() {
  const listeners = [];
  return {
    addEventListener(type, listener, options = {}) {
      listeners.push({ type, listener, once: options.once === true });
    },
    fire(type) {
      for (const entry of listeners.filter((entry) => entry.type === type)) {
        if (entry.once) {
          listeners.splice(listeners.indexOf(entry), 1);
        }
        entry.listener({ type });
      }
    },
  };
}

function element(name) {
  const node = {
    ...target(),
    name,
    children: [],
    textContent: "",
    offsetHeight: 56,
    append(...nodes) {
      node.children.push(...nodes);
    },
    attachShadow() {
      node.shadow = element("#shadow");
      return node.shadow;
    },
  };
  return node;
}

/**
 * Run the script on a page whose `print()` is `print`; returns the page and
 * how often `print()` was called.
 */
function run({ print = () => {}, fonts } = {}) {
  const page = { calls: 0, window: target(), root: element("html") };
  page.window.print = () => {
    page.calls += 1;
    print(page);
  };
  const document = {
    currentScript: { dataset: { print: "Print", hint: HINT } },
    documentElement: page.root,
    createElement: element,
    fonts,
  };
  class ResizeObserver {
    constructor(callback) {
      page.resized = callback;
    }
    observe(node) {
      page.observed = node;
    }
  }
  vm.runInNewContext(SOURCE, { window: page.window, document, ResizeObserver });
  return page;
}

/** The parts of the bar: its style sheet, button and hint. */
function bar(page) {
  assert.equal(page.root.children.length, 1);
  const [style, button, hint] = page.root.children[0].shadow.children;
  return { style, button, hint };
}

test("the dialog opens once, after the page has loaded", () => {
  const page = run();
  assert.equal(page.calls, 0);
  page.window.fire("load");
  assert.equal(page.calls, 1);
  page.window.fire("load");
  assert.equal(page.calls, 1);
});

test("the dialog waits for the fonts, also when one fails", async () => {
  for (const fail of [false, true]) {
    let settle;
    const ready = new Promise((resolve, reject) => {
      settle = fail ? reject : resolve;
    });
    const page = run({ fonts: { ready } });
    page.window.fire("load");
    assert.equal(page.calls, 0);
    settle(new Error("no font"));
    await ready.catch(() => {});
    await Promise.resolve();
    assert.equal(page.calls, 1);
  }
});

test("a bar offers a Print button and the hint", () => {
  const page = run();
  const { button, hint } = bar(page);
  assert.equal(button.name, "button");
  assert.equal(button.textContent, "Print");
  assert.equal(hint.textContent, HINT);
  page.window.fire("load");
  button.fire("click");
  button.fire("click");
  assert.equal(page.calls, 3);
});

test("the bar is hidden on paper", () => {
  const { style } = bar(run());
  assert.equal(style.name, "style");
  assert.ok(style.textContent.endsWith("@media print{:host{display:none!important}}"));
});

test("the page keeps room for the bar, on screen only", () => {
  const page = run();
  const host = page.root.children[0];
  const room = (height) => `@media screen{html{padding-bottom:${height}px!important}}`;
  // Inside the bar's element: when that is removed, the rule goes with it.
  const [rule] = host.children;
  assert.equal(rule.name, "style");
  assert.equal(rule.textContent, room(56));
  // It follows the bar: two lines on a phone, none when it is hidden.
  assert.equal(page.observed, host);
  for (const height of [76, 0]) {
    host.offsetHeight = height;
    page.resized();
    assert.equal(rule.textContent, room(height));
  }
});

test("a print() that throws leaves the bar in place", () => {
  const page = run({
    print() {
      throw new Error("blocked");
    },
  });
  page.window.fire("load");
  assert.equal(page.calls, 1);
  bar(page).button.fire("click");
  assert.equal(page.calls, 2);
  assert.equal(page.root.children.length, 1);
});

test("a browser without print() keeps the bar", () => {
  const page = run();
  delete page.window.print;
  page.window.fire("load");
  bar(page).button.fire("click");
  assert.equal(page.root.children.length, 1);
});

test("a page that already opened the dialog gets no second one", () => {
  const page = run();
  page.window.fire("beforeprint");
  page.window.fire("load");
  assert.equal(page.calls, 0);
});

test("a page whose print() fires events does not loop", () => {
  const page = run({
    print(page) {
      page.window.fire("beforeprint");
      page.window.fire("load");
      page.window.fire("afterprint");
    },
  });
  page.window.fire("load");
  assert.equal(page.calls, 1);
});

test("the script can stand inside a page", () => {
  assert.ok(!SOURCE.includes("<"));
});
