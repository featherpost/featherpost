// The Storage page's running card: while a cleanup run is active, ask
// /admin/storage/run every 2 s and update the count, the progress bar and
// the space freed; once the run has ended, reload the page to show its
// result. Without JavaScript the card has a "Reload" link.

/** Milliseconds until the next poll of `run`, or null to stop polling. */
export function nextPoll(run) {
  return run && run.status === "running" ? 2000 : null;
}

/** The card's progress: `pct` (0 to 100) and `label` ("12 / 38"). */
export function cardState(run) {
  var total = Math.max(0, Number(run.total) || 0);
  var handled = (Number(run.done) || 0) + (Number(run.skipped) || 0);
  var pct = total === 0 ? 0 : Math.min(100, Math.floor((handled * 100) / total));
  return { pct: pct, label: handled + " / " + total };
}

/** Wire the poller on `doc` when it shows an active run. */
export function initStorage(doc) {
  var card = doc.querySelector("[data-run-active]");
  if (!card || !window.fetch) return;
  var url = card.getAttribute("data-run-url");
  var count = card.querySelector("[data-run-count]");
  var progress = card.querySelector("[data-run-progress]");
  var freed = card.querySelector("[data-run-freed]");
  var freedTemplate = freed && freed.getAttribute("data-freed-template");

  function show(run) {
    var state = cardState(run);
    if (count) count.textContent = state.label;
    if (progress) {
      progress.max = Math.max(1, Number(run.total) || 0);
      progress.value = (Number(run.done) || 0) + (Number(run.skipped) || 0);
      progress.textContent = state.pct + "%";
    }
    if (freed && freedTemplate && run.freed_text) {
      freed.textContent = freedTemplate.replace("{size}", run.freed_text);
    }
  }

  function poll() {
    fetch(url, { credentials: "same-origin", headers: { accept: "application/json" } })
      .then(function (res) {
        if (!res.ok) throw new Error(String(res.status));
        return res.json();
      })
      .then(function (run) {
        if (run) show(run);
        var wait = nextPoll(run);
        if (wait === null) {
          location.reload();
        } else {
          setTimeout(poll, wait);
        }
      })
      .catch(function () {
        // A failed look: try again a little later; the Reload link stays.
        setTimeout(poll, 10000);
      });
  }

  setTimeout(poll, 2000);
}
