// Settings › Backup: the "Runs at …" line follows the frequency and start
// time as they change. The times are wall-clock times in the blog's time
// zone (start + k × every hours within the day, as the server computes
// them), so no time zone math happens here; the zone name stays the one
// the server wrote. Without JavaScript the line shows the saved schedule.

function pad(n) {
  return (n < 10 ? "0" : "") + n;
}

/** The day's run times ("03:00") for every `every` hours from `start`
 * ("HH:MM"), ascending; null when either is not usable. */
export function runTimes(every, start) {
  var hours = Number(every);
  var match = /^(\d{2}):(\d{2})/.exec(String(start));
  if (!match || !hours || hours < 1 || hours > 24 || 24 % hours !== 0) return null;
  var hour = Number(match[1]);
  var minute = Number(match[2]);
  if (hour > 23 || minute > 59) return null;
  var times = [];
  for (var h = hour % hours; h < 24; h += hours) times.push(pad(h) + ":" + pad(minute));
  return times;
}

/** A line's text from its template ("Runs at {times} ({zone})"; the
 * phone's has no zone). */
export function runTimesText(template, times, zone) {
  return String(template).split("{times}").join(times.join(" · ")).split("{zone}").join(zone);
}

/** Wire the lines on `doc` (the long one and the phone's short one) when
 * Settings › Backup is shown. */
export function initBackup(doc) {
  var lines = doc.querySelectorAll("[data-run-times]");
  var every = doc.querySelector("[data-run-every]");
  var start = doc.querySelector("[data-run-start]");
  if (!lines.length || !every || !start) return;
  function update() {
    var times = runTimes(every.value, start.value);
    if (!times) return;
    Array.prototype.forEach.call(lines, function (line) {
      line.textContent = runTimesText(line.getAttribute("data-template"), times, line.getAttribute("data-zone"));
    });
  }
  every.addEventListener("change", update);
  start.addEventListener("input", update);
  start.addEventListener("change", update);
}

// The Storage card and Backup history while a backup runs: ask
// /admin/backup/run every 3 s and update the "N MB sent" line; once the run
// has ended, reload the page to show its result. Without JavaScript the
// page shows the bytes sent when it was loaded.

/** A size as the admin writes it (decimal units; GB with one decimal, MB
 * and kB whole; a comma decimal separator in Vietnamese). */
export function formatBytes(bytes, lang) {
  var n = Math.max(0, Number(bytes) || 0);
  var text;
  if (n >= 1e9) {
    var tenths = Math.floor((n + 5e7) / 1e8);
    text = Math.floor(tenths / 10) + "." + (tenths % 10) + " GB";
  } else if (n >= 1e6) {
    text = Math.floor((n + 5e5) / 1e6) + " MB";
  } else if (n >= 1e3) {
    text = Math.floor((n + 500) / 1e3) + " kB";
  } else {
    text = n + " B";
  }
  return String(lang || "").slice(0, 2) === "vi" ? text.replace(".", ",") : text;
}

/** Milliseconds until the next look at `progress`, or null to stop. */
export function backupNextPoll(progress) {
  return progress && progress.running ? 3000 : null;
}

/** The running line: the export wording (`{mb}` megabytes) for an export,
 * else the backup wording (`{size}`). */
export function runningText(template, exportTemplate, progress, lang) {
  if (progress && progress.kind === "export" && exportTemplate) {
    var mb = Math.floor((progress.bytes_sent + 5e5) / 1e6);
    return String(exportTemplate).split("{mb}").join(String(mb));
  }
  var size = formatBytes(progress && progress.bytes_sent, lang);
  return String(template).split("{size}").join(size);
}

/** The page to load once the run has ended: the same one without the
 * one-time `notice` and `error` messages ("Backup started" again). */
export function reloadUrl(href) {
  var url = new URL(href);
  url.searchParams.delete("notice");
  url.searchParams.delete("error");
  return url.toString();
}

/** Milliseconds before the next look after `failures` failed looks in a
 * row, or null to give up (the page still shows its own line). */
export function retryAfterFailure(failures) {
  return failures >= 5 ? null : 10000;
}

/** Whether `res` is the progress JSON: not a redirect to sign-in or an
 * error page. */
export function usableAnswer(res) {
  var type = (res.headers && res.headers.get("content-type")) || "";
  return Boolean(res.ok) && !res.redirected && type.indexOf("application/json") === 0;
}

/** Wire the poller on `doc` when the page shows a running backup. */
export function initBackupProgress(doc) {
  var box = doc.querySelector("[data-backup-running]");
  if (!box || !window.fetch) return;
  var url = box.getAttribute("data-backup-url");
  var lines = doc.querySelectorAll("[data-backup-sent]");
  var lang = doc.documentElement.lang;
  var failures = 0;

  function poll() {
    fetch(url, { credentials: "same-origin", headers: { accept: "application/json" } })
      .then(function (res) {
        // Signed out (a redirect to the sign-in page) or an error page:
        // stop; reloading would only show the same.
        if (!usableAnswer(res)) return null;
        return res.json().then(function (progress) {
          failures = 0;
          if (backupNextPoll(progress) === null) {
            location.replace(reloadUrl(location.href));
            return;
          }
          Array.prototype.forEach.call(lines, function (line) {
            line.textContent = runningText(
              line.getAttribute("data-template"),
              line.getAttribute("data-template-export"),
              progress,
              lang,
            );
          });
          setTimeout(poll, 3000);
        });
      })
      .catch(function () {
        // A failed look: try again a little later, a few times.
        failures += 1;
        var wait = retryAfterFailure(failures);
        if (wait !== null) setTimeout(poll, wait);
      });
  }

  setTimeout(poll, 3000);
}
