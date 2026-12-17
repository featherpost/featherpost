// The print script of the About page (assets/pages/print.js), run against
// a fake window and document.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const SOURCE = readFileSync(new URL("../../assets/pages/print.js", import.meta.url), "utf8");
const HINT = "Open this page in a browser and choose Print.";
const HIDDEN = "featherpost-room{display:none!important}";

/** Errors thrown by listeners: a browser reports them and goes on. */
const reported = [];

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
        try {
          entry.listener({ type });
        } catch (error) {
          reported.push(error.message);
        }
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
    scrollHeight: 800,
    append(...nodes) {
      node.children.push(...nodes);
    },
    attachShadow() {
      node.shadow = element("#shadow");
      return node.shadow;
    },
    getBoundingClientRect() {
      return { top: 0, bottom: 800 };
    },
  };
  return node;
}

/** An image of the page: `complete` once loaded, like the real one. */
function image({ loading = "auto", complete = false } = {}) {
  return { ...target(), loading, complete };
}

/** Lets the script's promises settle. */
function settle() {
  return new Promise((resolve) => setImmediate(resolve));
}

/**
 * Run the script on a page whose `print()` is `print`; returns the page and
 * how often `print()` was called. Timers are kept, not run: `page.timers`.
 */
function run({ print = () => {}, fonts, images = [], style = () => ({}) } = {}) {
  const page = {
    calls: 0,
    window: target(),
    root: element("html"),
    body: element("body"),
    timers: [],
  };
  page.window.print = () => {
    page.calls += 1;
    print(page);
  };
  page.window.innerHeight = 800;
  page.window.pageYOffset = 0;
  const document = {
    currentScript: { dataset: { print: "Print", hint: HINT } },
    documentElement: page.root,
    body: page.body,
    images,
    createElement: element,
    fonts,
  };
  class ResizeObserver {
    constructor(callback) {
      page.resized = callback;
      page.observed = [];
    }
    observe(node) {
      page.observed.push(node);
    }
  }
  const getComputedStyle = (node) => ({ overflowY: "visible", ...style(node) });
  const setTimeout = (callback, ms) => {
    page.timers.push({ callback, ms });
  };
  vm.runInNewContext(SOURCE, {
    window: page.window,
    document,
    ResizeObserver,
    getComputedStyle,
    setTimeout,
  });
  return page;
}

/** Fires `load` and lets the wait for fonts and images end. */
async function load(page) {
  page.window.fire("load");
  await settle();
}

/** The bar's element and the spacer after the last line. */
function parts(page) {
  assert.equal(page.root.children.length, 2);
  const [host, end] = page.root.children;
  return { host, end };
}

/** The parts of the bar: its style sheet, button and hint. */
function bar(page) {
  const [style, button, hint] = parts(page).host.shadow.children;
  return { style, button, hint };
}

/** The room rules inside the bar's element. */
function room(page) {
  const [rule] = parts(page).host.children;
  assert.equal(rule.name, "style");
  return rule.textContent;
}

test("the dialog opens once, after the page has loaded", async () => {
  const page = run();
  assert.equal(page.calls, 0);
  await load(page);
  assert.equal(page.calls, 1);
  await load(page);
  assert.equal(page.calls, 1);
});

test("the dialog waits for the fonts, also when one fails", async () => {
  for (const fail of [false, true]) {
    let end;
    const ready = new Promise((resolve, reject) => {
      end = fail ? reject : resolve;
    });
    const page = run({ fonts: { ready } });
    await load(page);
    assert.equal(page.calls, 0);
    end(new Error("no font"));
    await settle();
    assert.equal(page.calls, 1);
  }
});

test("lazy images are loaded before the dialog opens", async () => {
  const lazy = image({ loading: "lazy" });
  const done = image({ complete: true });
  const broken = image();
  const page = run({ images: [lazy, done, broken] });
  await load(page);
  assert.equal(lazy.loading, "eager");
  assert.equal(page.calls, 0);
  lazy.fire("load");
  await settle();
  assert.equal(page.calls, 0);
  broken.fire("error");
  await settle();
  assert.equal(page.calls, 1);
});

test("an image that never loads holds the dialog back a few seconds only", async () => {
  const page = run({ images: [image()] });
  await load(page);
  assert.equal(page.calls, 0);
  const [timer] = page.timers;
  assert.ok(timer.ms > 0 && timer.ms <= 5000, `waits ${timer.ms} ms`);
  timer.callback();
  await settle();
  assert.equal(page.calls, 1);
});

test("a bar offers a Print button and the hint", async () => {
  const page = run();
  const { button, hint } = bar(page);
  assert.equal(button.name, "button");
  assert.equal(button.textContent, "Print");
  assert.equal(hint.textContent, HINT);
  await load(page);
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
  const { host, end } = parts(page);
  const rules = (height) => `${HIDDEN}@media screen{html{padding-bottom:${height}px!important}}`;
  // Inside the bar's element: when that is removed, the rule goes with it.
  assert.equal(room(page), rules(56));
  assert.equal(end.name, "featherpost-room");
  // It follows the bar: two lines on a phone, none when it is hidden.
  assert.ok(page.observed.includes(host));
  for (const height of [76, 0]) {
    host.offsetHeight = height;
    page.resized();
    assert.equal(room(page), rules(height));
  }
});

test("text running past a fixed-height page gets room after its last line", () => {
  const page = run();
  page.root.scrollHeight = 1200;
  page.resized();
  const text = room(page);
  assert.ok(text.startsWith(`${HIDDEN}@media screen{`), text);
  assert.ok(text.includes("featherpost-room{display:block!important"), text);
  assert.ok(text.includes("top:1200px!important"), text);
  assert.ok(text.includes("height:56px!important"), text);
});

test("a body that scrolls on its own ends above the bar", () => {
  const style = (node) =>
    node.name === "html"
      ? { overflowY: "hidden" }
      : {
          overflowY: "auto",
          boxSizing: "content-box",
          paddingTop: "20px",
          paddingBottom: "20px",
          borderTopWidth: "2px",
          borderBottomWidth: "2px",
          marginBottom: "0px",
        };
  const page = run({ style });
  // 800 visible, less the bar (56), padding (40) and border (4).
  assert.ok(room(page).includes("body{max-height:700px!important}"), room(page));
});

test("the dialog still opens when making room fails", async () => {
  const page = run();
  page.root.getBoundingClientRect = () => {
    throw new Error("no layout");
  };
  // The plain load listener reports the failure, as a browser would.
  reported.length = 0;
  await load(page);
  assert.equal(page.calls, 1);
  assert.deepEqual(reported, ["no layout"]);
});

test("a print() that throws leaves the bar in place", async () => {
  const page = run({
    print() {
      throw new Error("blocked");
    },
  });
  await load(page);
  assert.equal(page.calls, 1);
  bar(page).button.fire("click");
  assert.equal(page.calls, 2);
  parts(page);
});

test("a browser without print() keeps the bar", async () => {
  const page = run();
  delete page.window.print;
  await load(page);
  bar(page).button.fire("click");
  parts(page);
});

test("a page that already opened the dialog gets no second one", async () => {
  const page = run();
  page.window.fire("beforeprint");
  await load(page);
  assert.equal(page.calls, 0);
});

test("a page whose print() fires events does not loop", async () => {
  const page = run({
    print(page) {
      page.window.fire("beforeprint");
      page.window.fire("load");
      page.window.fire("afterprint");
    },
  });
  await load(page);
  assert.equal(page.calls, 1);
});

test("the script can stand inside a page", () => {
  assert.ok(!SOURCE.includes("<"));
});
