// Autosave as a small state machine with no DOM, so it can be tested with
// fake timers. The editor feeds it snapshots and shows its state.
//
// States: idle, pending (waiting for a pause in typing), saving, saved,
// error (will retry), stopped (will not retry on its own).

/** Failures worth trying again after a wait. A save that throws without a
 * `code` (fetch failed, the answer was not JSON) counts as "network". */
const RETRY = new Set(["network", "internal"]);
/** Stops that a new edit may clear: the next text may be small enough. */
const RESUME_ON_CHANGE = new Set(["too_large", "invalid_content"]);
/** Stops that `retry()` may clear, e.g. after signing in again in another tab. */
const RESUME_ON_RETRY = new Set(["unauthenticated", "csrf", ...RESUME_ON_CHANGE]);

export function createAutosave({
  save,
  now = () => Date.now(),
  delayMs = 2000,
  retryMs = [2000, 5000, 15000, 30000],
  keepLocal = () => {},
}) {
  let current = { kind: "idle" };
  let snapshot = null;
  let dirty = false;
  let timer = null;
  let running = false;
  let attempt = 0;
  let cancelled = false;
  let flushWanted = false;
  let waiters = [];
  const listeners = [];

  function set(next) {
    if (JSON.stringify(next) === JSON.stringify(current)) return;
    current = next;
    for (const cb of listeners) cb(next);
  }

  function clearTimer() {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  function schedule(ms) {
    clearTimer();
    timer = setTimeout(() => {
      timer = null;
      run();
    }, ms);
  }

  function settleWaiters() {
    flushWanted = false;
    const done = waiters;
    waiters = [];
    for (const resolve of done) resolve();
  }

  function run() {
    if (cancelled || running || !dirty) return;
    clearTimer();
    const snap = snapshot;
    dirty = false;
    running = true;
    set({ kind: "saving" });
    let result;
    try {
      result = Promise.resolve(save(snap));
    } catch (err) {
      result = Promise.reject(err);
    }
    result.then(
      () => finish(null, snap),
      (err) => finish(err, snap),
    );
  }

  function finish(err, snap) {
    running = false;
    if (cancelled) return settleWaiters();
    if (!err) {
      attempt = 0;
      if (dirty && (flushWanted || timer === null)) return run();
      if (dirty) return set({ kind: "pending" });
      set({ kind: "saved", at: now() });
      return settleWaiters();
    }
    // The text was not stored: it still needs saving.
    dirty = true;
    const code = (err && typeof err.code === "string" && err.code) || "network";
    clearTimer();
    if (RETRY.has(code)) {
      const retryIn = retryMs[Math.min(attempt, retryMs.length - 1)];
      attempt += 1;
      set({ kind: "error", code, retryIn });
      schedule(retryIn);
    } else {
      set({ kind: "stopped", code });
      if (code === "unauthenticated") keepLocal(snapshot ?? snap);
    }
    settleWaiters();
  }

  return {
    /** The text changed; `snap` is what to save. */
    change(snap) {
      if (cancelled) return;
      snapshot = snap;
      dirty = true;
      if (current.kind === "stopped") {
        if (current.code === "unauthenticated") keepLocal(snap);
        if (!RESUME_ON_CHANGE.has(current.code)) return;
      }
      // While waiting to retry, the retry saves the newest text.
      if (current.kind === "error") return;
      schedule(delayMs);
      if (!running) set({ kind: "pending" });
    },

    /** Save now. Resolves once nothing is left to try. */
    flush() {
      if (cancelled) return Promise.resolve();
      if (current.kind === "stopped" && !RESUME_ON_RETRY.has(current.code)) {
        return Promise.resolve();
      }
      if (!running && !dirty) return Promise.resolve();
      clearTimer();
      flushWanted = true;
      const done = new Promise((resolve) => waiters.push(resolve));
      run();
      return done;
    },

    /** Try again now after an error or a stop that may have cleared. */
    retry() {
      if (current.kind === "error" || (current.kind === "stopped" && RESUME_ON_RETRY.has(current.code))) {
        run();
      }
    },

    /** No more saves, e.g. while the form is being submitted. */
    cancel() {
      cancelled = true;
      clearTimer();
      settleWaiters();
    },

    state() {
      return current;
    },

    onState(cb) {
      listeners.push(cb);
    },
  };
}
