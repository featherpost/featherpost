import { test } from "node:test";
import assert from "node:assert/strict";
import { backupNextPoll, formatBytes, reloadUrl, retryAfterFailure, runTimes, runTimesText, runningText, usableAnswer } from "../src/backup.js";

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

test("the end-of-run reload drops the one-time messages", () => {
  assert.equal(
    reloadUrl("https://a.example/admin/storage?notice=started"),
    "https://a.example/admin/storage",
  );
  assert.equal(
    reloadUrl("https://a.example/admin/storage/backups?page=2&notice=busy&error=x#top"),
    "https://a.example/admin/storage/backups?page=2#top",
  );
  assert.equal(reloadUrl("https://a.example/admin"), "https://a.example/admin");
});

test("gives up after 5 failed looks in a row", () => {
  assert.equal(retryAfterFailure(1), 10000);
  assert.equal(retryAfterFailure(4), 10000);
  assert.equal(retryAfterFailure(5), null);
});

test("a redirected or non-JSON answer (signed out) stops the poller", () => {
  const json = { ok: true, redirected: false, headers: { get: () => "application/json" } };
  assert.equal(usableAnswer(json), true);
  assert.equal(usableAnswer({ ...json, redirected: true }), false);
  assert.equal(usableAnswer({ ...json, ok: false }), false);
  assert.equal(usableAnswer({ ...json, headers: { get: () => "text/html; charset=utf-8" } }), false);
});

test("the running line names an export in megabytes", () => {
  const backup = "Đang sao lưu… ({size} đã gửi)";
  const exporting = "Đang tải bản export… ({mb} MB)";
  assert.equal(runningText(backup, exporting, { kind: "export", bytes_sent: 4_400_000 }, "vi"), "Đang tải bản export… (4 MB)");
  assert.equal(runningText(backup, exporting, { kind: "manual", bytes_sent: 4_000_000 }, "vi"), "Đang sao lưu… (4 MB đã gửi)");
  assert.equal(runningText(backup, null, { kind: "export", bytes_sent: 4_000_000 }, "vi"), "Đang sao lưu… (4 MB đã gửi)");
});
