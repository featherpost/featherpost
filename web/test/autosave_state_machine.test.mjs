import { test, mock } from "node:test";
import assert from "node:assert/strict";
import { createAutosave } from "../src/autosave.js";

// Let pending promise callbacks run. setImmediate is not mocked.
const settle = () => new Promise((resolve) => setImmediate(resolve));

/** A save function whose calls the test answers one by one. */
function fakeSave() {
  const calls = [];
  const save = (snapshot) =>
    new Promise((resolve, reject) => {
      calls.push({ snapshot, resolve, reject });
    });
  return { save, calls };
}

function apiError(code) {
  return Object.assign(new Error(code), { code });
}

function setup(t, options = {}) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { save, calls } = fakeSave();
  let clock = 1000;
  const kept = [];
  const states = [];
  const autosave = createAutosave({
    save,
    now: () => clock,
    // Reports success, like the editor's localStorage write.
    keepLocal: (snapshot) => kept.push(snapshot) > 0,
    ...options,
  });
  autosave.onState((s) => states.push(s));
  return {
    autosave,
    calls,
    kept,
    states,
    tick: async (ms) => {
      clock += ms;
      t.mock.timers.tick(ms);
      await settle();
    },
  };
}

test("debounces changes into one save", async (t) => {
  const { autosave, calls, tick } = setup(t);
  assert.deepEqual(autosave.state(), { kind: "idle" });
  autosave.change({ n: 1 });
  assert.deepEqual(autosave.state(), { kind: "pending" });
  await tick(1000);
  autosave.change({ n: 2 });
  await tick(1000);
  autosave.change({ n: 3 });
  await tick(1999);
  assert.equal(calls.length, 0);
  await tick(1);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].snapshot, { n: 3 });
  assert.deepEqual(autosave.state(), { kind: "saving" });
  calls[0].resolve({ saved_at: "2026-12-09T10:00:00Z" });
  await settle();
  assert.equal(autosave.state().kind, "saved");
  assert.equal(autosave.state().at, 5000);
  await tick(10000);
  assert.equal(calls.length, 1);
});

test("a change during a save causes exactly one more save", async (t) => {
  const { autosave, calls, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  assert.equal(calls.length, 1);
  autosave.change({ n: 2 });
  autosave.change({ n: 3 });
  await tick(2000);
  // Only one save runs at a time.
  assert.equal(calls.length, 1);
  autosave.change({ n: 4 });
  calls[0].resolve({});
  await tick(2000);
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].snapshot, { n: 4 });
  calls[1].resolve({});
  await tick(30000);
  assert.equal(calls.length, 2);
  assert.equal(autosave.state().kind, "saved");
});

test("network errors retry on schedule then succeed", async (t) => {
  const { autosave, calls, tick } = setup(t, { retryMs: [2000, 5000, 15000] });
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("network"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "error", code: "network", retryIn: 2000 });
  await tick(1999);
  assert.equal(calls.length, 1);
  await tick(1);
  assert.equal(calls.length, 2);
  calls[1].reject(apiError("internal"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "error", code: "internal", retryIn: 5000 });
  // A change while waiting does not cut the wait short, but is saved.
  autosave.change({ n: 2 });
  await tick(4999);
  assert.equal(calls.length, 2);
  await tick(1);
  assert.equal(calls.length, 3);
  assert.deepEqual(calls[2].snapshot, { n: 2 });
  // An error with no code is a network error.
  calls[2].reject(new TypeError("Failed to fetch"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "error", code: "network", retryIn: 15000 });
  await tick(15000);
  calls[3].reject(apiError("network"));
  await settle();
  // The last delay repeats.
  assert.deepEqual(autosave.state(), { kind: "error", code: "network", retryIn: 15000 });
  await tick(15000);
  calls[4].resolve({});
  await settle();
  assert.equal(autosave.state().kind, "saved");
  // After a success the schedule starts again.
  autosave.change({ n: 3 });
  await tick(2000);
  calls[5].reject(apiError("network"));
  await settle();
  assert.equal(autosave.state().retryIn, 2000);
});

test("unauthenticated keeps a local copy and stops", async (t) => {
  const { autosave, calls, kept, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("unauthenticated"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: true });
  assert.deepEqual(kept, [{ n: 1 }]);
  await tick(60000);
  assert.equal(calls.length, 1);
  // Later text is kept too, without trying the server again.
  autosave.change({ n: 2 });
  await tick(60000);
  assert.equal(calls.length, 1);
  assert.deepEqual(kept, [{ n: 1 }, { n: 2 }]);
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: true });
  // After signing in again, retry() tries once more.
  autosave.retry();
  await settle();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].snapshot, { n: 2 });
  calls[1].resolve({});
  await settle();
  assert.equal(autosave.state().kind, "saved");
});

test("too_large stops retrying", async (t) => {
  for (const code of ["too_large", "invalid_content", "in_trash", "not_found"]) {
    await t.test(code, async (t) => {
      const { autosave, calls, kept, tick } = setup(t);
      autosave.change({ n: 1 });
      await tick(2000);
      calls[0].reject(apiError(code));
      await settle();
      assert.deepEqual(autosave.state(), { kind: "stopped", code });
      await tick(120000);
      assert.equal(calls.length, 1);
      assert.deepEqual(kept, []);
    });
  }
});

test("too_large tries again once the text changes", async (t) => {
  const { autosave, calls, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("too_large"));
  await settle();
  autosave.change({ n: 2 });
  assert.deepEqual(autosave.state(), { kind: "pending" });
  await tick(2000);
  assert.equal(calls.length, 2);
  calls[1].reject(apiError("too_large"));
  await settle();
  await tick(120000);
  assert.equal(calls.length, 2);
});

test("flush saves immediately", async (t) => {
  const { autosave, calls, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(500);
  const done = autosave.flush();
  await settle();
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].snapshot, { n: 1 });
  calls[0].resolve({});
  await done;
  assert.equal(autosave.state().kind, "saved");
  // The debounce timer was cancelled.
  await tick(5000);
  assert.equal(calls.length, 1);
  // Nothing to save: flush resolves at once.
  await autosave.flush();
  assert.equal(calls.length, 1);
});

test("flush waits for a running save, then saves the newer text", async (t) => {
  const { autosave, calls, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  autosave.change({ n: 2 });
  const done = autosave.flush();
  await settle();
  assert.equal(calls.length, 1);
  calls[0].resolve({});
  await settle();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].snapshot, { n: 2 });
  calls[1].resolve({});
  await done;
  assert.equal(autosave.state().kind, "saved");
});

test("cancel stops every later save", async (t) => {
  const { autosave, calls, tick } = setup(t);
  autosave.change({ n: 1 });
  autosave.cancel();
  autosave.change({ n: 2 });
  await tick(60000);
  assert.equal(calls.length, 0);
});

test("onState reports each new state", async (t) => {
  const { autosave, calls, states, tick } = setup(t);
  autosave.change({ n: 1 });
  autosave.change({ n: 2 });
  await tick(2000);
  calls[0].resolve({});
  await settle();
  assert.deepEqual(
    states.map((s) => s.kind),
    ["pending", "saving", "saved"],
  );
});

test("csrf keeps a local copy and stops, like unauthenticated", async (t) => {
  const { autosave, calls, kept, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("csrf"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "csrf", kept: true });
  assert.deepEqual(kept, [{ n: 1 }]);
  autosave.change({ n: 2 });
  await tick(2000);
  assert.deepEqual(kept, [{ n: 1 }, { n: 2 }]);
  await tick(60000);
  assert.equal(calls.length, 1);
});

test("a failed local copy is reported in the state", async (t) => {
  let ok = false;
  const { autosave, calls, tick } = setup(t, { keepLocal: () => ok });
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("unauthenticated"));
  await settle();
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: false });
  // Storage works again: the next change is kept.
  ok = true;
  autosave.change({ n: 2 });
  await tick(2000);
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: true });
  ok = false;
  autosave.change({ n: 3 });
  await tick(2000);
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: false });
});

test("while waiting to retry, the local copy follows the text", async (t) => {
  const { autosave, calls, kept, tick } = setup(t, { retryMs: [30000] });
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("network"));
  await settle();
  assert.deepEqual(kept, [{ n: 1 }]);
  autosave.change({ n: 2 });
  autosave.change({ n: 3 });
  // Debounced like saves.
  assert.deepEqual(kept, [{ n: 1 }]);
  await tick(2000);
  assert.deepEqual(kept, [{ n: 1 }, { n: 3 }]);
  // Still only the retry timer talks to the server.
  assert.equal(calls.length, 1);
  await tick(28000);
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].snapshot, { n: 3 });
});

test("idle() waits for a running save to settle, also after cancel", async (t) => {
  const { autosave, calls, tick } = setup(t);
  let done = false;
  await autosave.idle();
  autosave.change({ n: 1 });
  await tick(2000);
  const waiting = autosave.idle().then(() => (done = true));
  autosave.cancel();
  await settle();
  assert.equal(done, false);
  calls[0].reject(apiError("network"));
  await waiting;
  assert.equal(done, true);
  // Cancelled: no retry.
  await tick(60000);
  assert.equal(calls.length, 1);
});

test("conflict, invalid_input and bad_request stop, and the next edit tries once more", async (t) => {
  for (const code of ["conflict", "invalid_input", "bad_request"]) {
    await t.test(code, async (t) => {
      const { autosave, calls, tick } = setup(t);
      autosave.change({ n: 1 });
      await tick(2000);
      calls[0].reject(apiError(code));
      await settle();
      assert.deepEqual(autosave.state(), { kind: "stopped", code });
      await tick(120000);
      assert.equal(calls.length, 1);
      autosave.change({ n: 2 });
      assert.deepEqual(autosave.state(), { kind: "pending" });
      await tick(2000);
      assert.equal(calls.length, 2);
      assert.deepEqual(calls[1].snapshot, { n: 2 });
    });
  }
});

test("signed out: the local copy is written after a pause in typing, not per keystroke", async (t) => {
  const { autosave, calls, kept, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("unauthenticated"));
  await settle();
  assert.deepEqual(kept, [{ n: 1 }]);
  autosave.change({ n: 2 });
  autosave.change({ n: 3 });
  await tick(1000);
  autosave.change({ n: 4 });
  assert.deepEqual(kept, [{ n: 1 }]);
  await tick(2000);
  assert.deepEqual(kept, [{ n: 1 }, { n: 4 }]);
  assert.deepEqual(autosave.state(), { kind: "stopped", code: "unauthenticated", kept: true });
  // Leaving the page writes the waiting copy at once.
  autosave.change({ n: 5 });
  autosave.keepNow();
  assert.deepEqual(kept, [{ n: 1 }, { n: 4 }, { n: 5 }]);
  await tick(5000);
  assert.equal(kept.length, 3);
  // Nothing waiting: keepNow writes nothing.
  autosave.keepNow();
  assert.equal(kept.length, 3);
});

test("keepNow also writes the copy waiting during a retry", async (t) => {
  const { autosave, calls, kept, tick } = setup(t);
  autosave.change({ n: 1 });
  await tick(2000);
  calls[0].reject(apiError("network"));
  await settle();
  assert.deepEqual(kept, [{ n: 1 }]);
  autosave.change({ n: 2 });
  autosave.keepNow();
  assert.deepEqual(kept, [{ n: 1 }, { n: 2 }]);
});

test("a save cancelled by the form that fails signed out still keeps the text", async (t) => {
  for (const code of ["unauthenticated", "csrf", "network"]) {
    await t.test(code, async (t) => {
      const { autosave, calls, kept, tick } = setup(t);
      autosave.change({ n: 1 });
      await tick(2000);
      autosave.cancel();
      calls[0].reject(apiError(code));
      await settle();
      assert.deepEqual(kept, [{ n: 1 }]);
    });
  }
  await t.test("too_large keeps nothing", async (t) => {
    const { autosave, calls, kept, tick } = setup(t);
    autosave.change({ n: 1 });
    await tick(2000);
    autosave.cancel();
    calls[0].reject(apiError("too_large"));
    await settle();
    assert.deepEqual(kept, []);
  });
});
