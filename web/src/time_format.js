// How admin.js formats <time datetime data-format="date|datetime|time">, kept
// free of the DOM so it can be tested.

const OPTIONS = {
  date: { year: "numeric", month: "short", day: "numeric" },
  datetime: { year: "numeric", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" },
  time: { hour: "2-digit", minute: "2-digit" },
};

/**
 * The text for a `datetime` value in `format` ("date", "datetime" or
 * "time"), in
 * the locale `lang` and the time zone `timeZone` (both default to the
 * browser's). Null when the format is unknown, the date is invalid or the
 * locale is rejected: the server-rendered text then stays.
 */
export function formatTime(datetime, format, { lang, timeZone } = {}) {
  const opts = Object.hasOwn(OPTIONS, format ?? "") ? OPTIONS[format] : null;
  const date = new Date(datetime);
  if (!opts || Number.isNaN(date.getTime())) return null;
  try {
    return new Intl.DateTimeFormat(lang, timeZone ? { ...opts, timeZone } : opts).format(date);
  } catch {
    return null;
  }
}

/**
 * The text of a revision `<option data-datetime data-rest>`: the local date
 * and time, then `rest` (kind, title, current marker). Null keeps the
 * server text (UTC).
 */
export function optionText(datetime, rest, opts = {}) {
  if (typeof rest !== "string") return null;
  const when = formatTime(datetime, "datetime", opts);
  return when === null ? null : when + rest;
}

const pad = (n) => String(n).padStart(2, "0");

/**
 * An RFC 3339 time as "YYYY-MM-DDTHH:MM" in the browser's time zone, for
 * `<input type="datetime-local">`; "" when it does not parse.
 */
export function toLocalInput(iso) {
  const d = new Date(iso);
  if (!iso || Number.isNaN(d.getTime())) return "";
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/**
 * The value of a `datetime-local` input (local time) as an RFC 3339 UTC
 * time; "" when it is empty or does not parse.
 */
export function fromLocalInput(value) {
  if (!value) return "";
  const d = new Date(value);
  return Number.isNaN(d.getTime()) ? "" : d.toISOString();
}
