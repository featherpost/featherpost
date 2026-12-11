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

/** The line's text from its template ("Runs at {times} ({zone})"). */
export function runTimesText(template, times, zone) {
  return String(template).split("{times}").join(times.join(" · ")).split("{zone}").join(zone);
}

/** Wire the line on `doc` when Settings › Backup is shown. */
export function initBackup(doc) {
  var line = doc.querySelector("[data-run-times]");
  var every = doc.querySelector("[data-run-every]");
  var start = doc.querySelector("[data-run-start]");
  if (!line || !every || !start) return;
  var template = line.getAttribute("data-template");
  var zone = line.getAttribute("data-zone");
  function update() {
    var times = runTimes(every.value, start.value);
    if (times) line.textContent = runTimesText(template, times, zone);
  }
  every.addEventListener("change", update);
  start.addEventListener("input", update);
  start.addEventListener("change", update);
}
