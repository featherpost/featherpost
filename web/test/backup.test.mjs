import { test } from "node:test";
import assert from "node:assert/strict";
import { runTimes, runTimesText } from "../src/backup.js";

test("every 6 h from 03:00", () => {
  assert.deepEqual(runTimes("6", "03:00"), ["03:00", "09:00", "15:00", "21:00"]);
});

test("counted from the start hour both ways, as the server does", () => {
  assert.deepEqual(runTimes("12", "21:30"), ["09:30", "21:30"]);
  assert.deepEqual(runTimes("24", "02:15"), ["02:15"]);
  assert.equal(runTimes("1", "00:05").length, 24);
  assert.equal(runTimes("1", "00:05")[23], "23:05");
});

test("an unusable value leaves the line alone", () => {
  assert.equal(runTimes("5", "03:00"), null);
  assert.equal(runTimes("6", ""), null);
  assert.equal(runTimes("6", "25:00"), null);
  assert.equal(runTimes("", "03:00"), null);
});

test("the line keeps the server's zone name", () => {
  assert.equal(
    runTimesText("Chạy lúc {times} (giờ của blog, {zone}).", ["03:00", "15:00"], "Asia/Ho_Chi_Minh"),
    "Chạy lúc 03:00 · 15:00 (giờ của blog, Asia/Ho_Chi_Minh).",
  );
});
