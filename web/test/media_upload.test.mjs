import { test } from "node:test";
import assert from "node:assert/strict";
import { createUploadQueue, imageFiles, pastedImages, sendImage, failureReason } from "../src/media_upload.js";

const file = (name, type) => ({ name, type });
const later = (ms, value, fail) => new Promise((ok, no) => setTimeout(() => (fail ? no(value) : ok(value)), ms));

test("the queue sends one upload at a time, in order, even when the first is slower", async () => {
  const log = [];
  let running = 0;
  const queue = createUploadQueue({
    upload: async (f) => {
      running += 1;
      assert.equal(running, 1, "one upload at a time");
      log.push(`start ${f.name}`);
      await later(f.name === "a" ? 30 : 1);
      log.push(`end ${f.name}`);
      running -= 1;
      return { url: f.name };
    },
  });
  const done = [];
  const a = queue.add(file("a")).then((r) => done.push(r.url));
  const b = queue.add(file("b")).then((r) => done.push(r.url));
  assert.equal(queue.size(), 2);
  await Promise.all([a, b]);
  assert.deepEqual(log, ["start a", "end a", "start b", "end b"]);
  assert.deepEqual(done, ["a", "b"]);
  assert.equal(queue.size(), 0);
});

test("a failed upload rejects only its own promise", async () => {
  const queue = createUploadQueue({
    upload: (f) => (f.name === "bad" ? later(5, new Error("nope"), true) : later(1, { url: f.name })),
  });
  const bad = queue.add(file("bad"));
  const good = queue.add(file("good"));
  await assert.rejects(bad, /nope/);
  assert.deepEqual(await good, { url: "good" });
  assert.equal(queue.size(), 0);
});

test("imageFiles keeps PNG, JPEG, GIF and WebP only", () => {
  const files = [
    file("a.png", "image/png"),
    file("b.svg", "image/svg+xml"),
    file("c.jpg", "image/jpeg"),
    file("d.txt", "text/plain"),
    file("e.gif", "image/gif"),
    file("f.webp", "image/webp"),
    file("g.heic", "image/heic"),
    file("h", ""),
  ];
  assert.deepEqual(
    imageFiles({ files }).map((f) => f.name),
    ["a.png", "c.jpg", "e.gif", "f.webp"],
  );
  assert.deepEqual(imageFiles(null), []);
  assert.deepEqual(imageFiles({}), []);
});

test("sendImage posts one file field with the CSRF header", async () => {
  let seen;
  const fetch = async (url, init) => {
    seen = { url, init };
    return { ok: true, status: 201, json: async () => ({ id: 1, url: "/media/ab/x.png" }) };
  };
  const item = await sendImage({ fetch, url: "/api/v1/media", csrf: "tok" }, new Blob(["x"], { type: "image/png" }));
  assert.equal(item.id, 1);
  assert.equal(seen.url, "/api/v1/media");
  assert.equal(seen.init.method, "POST");
  assert.equal(seen.init.credentials, "same-origin");
  assert.equal(seen.init.headers["X-CSRF-Token"], "tok");
  assert.equal(seen.init.body.getAll("file").length, 1);
});

test("a failed upload carries the server's message as its reason", async () => {
  const refuse = async () => ({
    ok: false,
    status: 400,
    json: async () => ({ error: { code: "bad_request", message: "Not a PNG, JPEG, GIF or WebP image." } }),
  });
  const err = await sendImage({ fetch: refuse, url: "/u", csrf: "t" }, new Blob(["x"])).catch((e) => e);
  assert.equal(err.code, "bad_request");
  assert.equal(err.reason, "Not a PNG, JPEG, GIF or WebP image.");
  const t = (key) => `<${key}>`;
  // A code the editor knows: its own words, in the writer's language.
  assert.equal(failureReason(err, t), "<media_reason_other>");
  for (const code of ["too_large", "unsupported_type", "invalid"]) {
    assert.equal(failureReason({ code, reason: "English text" }, t), `<media_reason_${code}>`);
  }
  assert.equal(failureReason({ code: "image_busy", reason: "English text" }, t), "<media_reason_busy>");
  // A full disk: our own words with the used percent, never the English text.
  const tv = (key, vars = {}) => `<${key}${vars.percent === undefined ? "" : ` ${vars.percent}`}>`;
  const full = async () => ({
    ok: false,
    status: 507,
    json: async () => ({ error: { code: "disk_full", message: "The disk is almost full.", percent: 96 } }),
  });
  const refused = await sendImage({ fetch: full, url: "/u", csrf: "t" }, new Blob(["x"])).catch((e) => e);
  assert.equal(refused.percent, 96);
  assert.equal(failureReason(refused, tv), "<media_reason_disk_full 96>");
  assert.equal(failureReason({ code: "disk_full", reason: "The disk is almost full." }, tv), "<media_reason_disk_full_plain>");
  // An unknown code: the server's message.
  assert.equal(failureReason({ code: "rate_limited", reason: "Slow down." }, t), "Slow down.");

  // A proxy page (not JSON) and a network failure: a reason of our own.
  const proxy = async () => ({ ok: false, status: 413, json: async () => JSON.parse("<html>") });
  const tooBig = await sendImage({ fetch: proxy, url: "/u", csrf: "t" }, new Blob(["x"])).catch((e) => e);
  assert.equal(failureReason(tooBig, t), "<media_reason_too_large>");
  const offline = async () => {
    throw new TypeError("Failed to fetch");
  };
  const lost = await sendImage({ fetch: offline, url: "/u", csrf: "t" }, new Blob(["x"])).catch((e) => e);
  assert.equal(failureReason(lost, t), "<media_reason_network>");
  const broken = await sendImage({ fetch: async () => ({ ok: false, status: 502, json: async () => null }), url: "/u", csrf: "t" }, new Blob(["x"])).catch((e) => e);
  assert.equal(failureReason(broken, t), "<media_reason_other>");
});

test("a paste that carries formatted text is not uploaded as a picture", () => {
  const png = file("a.png", "image/png");
  const clip = (html) => ({ files: [png], getData: (type) => (type === "text/html" ? html : "") });
  assert.deepEqual(pastedImages(clip("<p>Formatted <b>text</b></p>")), []);
  assert.deepEqual(pastedImages(clip("")), [png]);
  assert.deepEqual(pastedImages({ files: [png] }), [png]);
  assert.deepEqual(pastedImages(null), []);
});
