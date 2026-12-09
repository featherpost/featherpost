// How admin.js formats <time datetime data-format="date|datetime">, kept
// free of the DOM so it can be tested.

const OPTIONS = {
  date: { year: "numeric", month: "short", day: "numeric" },
  datetime: { year: "numeric", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" },
};

/**
 * The text for a `datetime` value in `format` ("date" or "datetime"), in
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
