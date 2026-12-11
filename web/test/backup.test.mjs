import { test } from "node:test";
import assert from "node:assert/strict";
import { backupNextPoll, formatBytes, runTimes, runTimesText } from "../src/backup.js";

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

test("sizes as the server writes them", () => {
  assert.equal(formatBytes(4_000_000, "vi"), "4 MB");
  assert.equal(formatBytes(2_049_999_999, "vi"), "2,0 GB");
  assert.equal(formatBytes(2_050_000_000, "en"), "2.1 GB");
  assert.equal(formatBytes(1_500, "en"), "2 kB");
  assert.equal(formatBytes(999, "vi"), "999 B");
  assert.equal(formatBytes(undefined, "vi"), "0 B");
});

test("polls every 3 s while running, then stops", () => {
  assert.equal(backupNextPoll({ running: true, bytes_sent: 1 }), 3000);
  assert.equal(backupNextPoll({ running: false, bytes_sent: 0 }), null);
  assert.equal(backupNextPoll(null), null);
});
