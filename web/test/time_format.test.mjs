import { test } from "node:test";
import assert from "node:assert/strict";
import { formatTime } from "../src/time_format.js";

const AT = "2026-12-09T15:04:00Z";
const opts = { lang: "en-US", timeZone: "UTC" };

test("date shows the day only", () => {
  assert.equal(formatTime(AT, "date", opts), "Dec 9, 2026");
});

test("datetime adds hours and minutes", () => {
  const text = formatTime(AT, "datetime", opts);
  assert.match(text, /^Dec 9, 2026.*03:04\sPM$/);
});

test("in the given time zone", () => {
  assert.equal(formatTime(AT, "date", { lang: "en-US", timeZone: "Pacific/Kiritimati" }), "Dec 10, 2026");
});

test("an invalid date or unknown format keeps the server text (null)", () => {
  assert.equal(formatTime("not a date", "date", opts), null);
  assert.equal(formatTime(AT, "weekday", opts), null);
  assert.equal(formatTime(AT, null, opts), null);
});

test("a bad locale keeps the server text", () => {
  assert.equal(formatTime(AT, "date", { lang: "!!", timeZone: "UTC" }), null);
});

test("a select option gets the local time in front of the rest of its text", async () => {
  const { optionText } = await import("../src/time_format.js");
  assert.match(optionText(AT, " · Saved · Một (current)", opts), /^Dec 9, 2026.*03:04\sPM · Saved · Một \(current\)$/);
  assert.equal(optionText("bad", " · x", opts), null);
  assert.equal(optionText(AT, null, opts), null);
});

test("schedule fields go from UTC to local input and back", async () => {
  const { toLocalInput, fromLocalInput } = await import("../src/time_format.js");
  const local = toLocalInput(AT);
  assert.match(local, /^\d{4}-\d\d-\d\dT\d\d:\d\d$/);
  assert.equal(fromLocalInput(local), "2026-12-09T15:04:00.000Z");
  assert.equal(toLocalInput(""), "");
  assert.equal(toLocalInput("nope"), "");
  assert.equal(fromLocalInput(""), "");
  assert.equal(fromLocalInput("nope"), "");
});

test("a time alone is hours and minutes in the given zone", () => {
  assert.equal(
    formatTime("2026-12-22T12:35:00Z", "time", { lang: "en-GB", timeZone: "Asia/Ho_Chi_Minh" }),
    "19:35",
  );
});
