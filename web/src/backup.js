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
