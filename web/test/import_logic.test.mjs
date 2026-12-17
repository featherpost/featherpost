import { test } from "node:test";
import assert from "node:assert/strict";
import { unzipSync, strFromU8 } from "fflate";
import {
  ZipBuilder,
  cleanPath,
  extensionOf,
  fileStates,
  format,
  isJunk,
  planUpload,
  relativePaths,
  sizeLabel,
  skippedField,
  uploadFields,
  zipName,
} from "../src/import_logic.js";

const KEEP = [
  "md", "markdown", "html", "htm", "css", "js", "mjs", "json", "map", "txt", "xml", "csv", "svg",
  "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "bmp", "woff", "woff2", "ttf", "otf", "eot",
  "wasm", "mp3", "wav", "ogg",
];
const LIMITS = {
  keep: KEEP,
  accepted: ["md", "markdown", "html", "htm", "zip"],
  images: ["png", "jpg", "jpeg", "gif", "webp"],
  maxBytes: 100 * 1024 * 1024,
  maxImage: 20 * 1024 * 1024,
  maxFiles: 2000,
};

test("paths are cleaned and made relative to the picked folder", () => {
  assert.equal(cleanPath("/trip/img/a.png"), "trip/img/a.png");
  assert.equal(cleanPath("./a.md"), "a.md");
  assert.equal(cleanPath("trip\\img\\a.png"), "trip/img/a.png");
  assert.equal(cleanPath("trip//img/a.png"), "trip/img/a.png");
  // One picked folder: its name goes.
  assert.deepEqual(relativePaths(["trip/README.md", "/trip/img/a.png"]), ["README.md", "img/a.png"]);
  // Two folders, or loose files: kept as they are.
  assert.deepEqual(relativePaths(["a/x.md", "b/y.md"]), ["a/x.md", "b/y.md"]);
  assert.deepEqual(relativePaths(["x.md", "y.png"]), ["x.md", "y.png"]);
  // A single file in a folder keeps its own name.
  assert.deepEqual(relativePaths(["trip/README.md"]), ["README.md"]);
  assert.deepEqual(relativePaths([]), []);
});

test("junk files are recognised anywhere", () => {
  assert.ok(isJunk(".DS_Store"));
  assert.ok(isJunk("img/.DS_Store"));
  assert.ok(isJunk("Thumbs.db"));
  assert.ok(isJunk("img/Thumbs.db"));
  assert.ok(isJunk("__MACOSX/._a.png"));
  assert.ok(isJunk("trip/__MACOSX/x"));
  assert.ok(!isJunk("README.md"));
  assert.ok(!isJunk("img/DS_Store.png"));
});

test("extensions are lower case, empty for none", () => {
  assert.equal(extensionOf("a/B.PNG"), "png");
  assert.equal(extensionOf("Makefile"), "");
  assert.equal(extensionOf(".hidden"), "");
  assert.equal(extensionOf("v1.2/readme"), "");
  assert.equal(extensionOf("a.tar.gz"), "gz");
});

test("a single accepted file is sent as it is", () => {
  const plan = planUpload([{ path: "notes.md", size: 10 }], LIMITS, { single: true });
  assert.equal(plan.mode, "single");
  assert.equal(plan.error, null);
  assert.deepEqual(plan.entries.map((e) => e.path), ["notes.md"]);
  const zip = planUpload([{ path: "site.zip", size: 10 }], LIMITS, { single: true });
  assert.equal(zip.mode, "single");
  // Not an accepted type: said here, nothing sent.
  const docx = planUpload([{ path: "a.docx", size: 10 }], LIMITS, { single: true });
  assert.deepEqual(docx.error, { code: "type", name: "a.docx" });
  // Too large.
  const big = planUpload([{ path: "a.zip", size: LIMITS.maxBytes + 1 }], LIMITS, { single: true });
  assert.equal(big.error.code, "too_large");
  // One image (adding missing images on step 2) has the image limit too.
  const ADD = { ...LIMITS, accepted: ["png", "jpg", "jpeg", "gif", "webp", "zip"] };
  const image = planUpload([{ path: "Big.JPG", size: LIMITS.maxImage + 1 }], ADD, { single: true });
  assert.deepEqual(image.error, { code: "image_too_large", name: "Big.JPG" });
  const fine = planUpload([{ path: "ok.png", size: LIMITS.maxImage }], ADD, { single: true });
  assert.equal(fine.error, null);
  // A zip of the same size is not an image.
  const imageZip = planUpload([{ path: "imgs.zip", size: LIMITS.maxImage + 1 }], ADD, { single: true });
  assert.equal(imageZip.error, null);
});

test("several files are zipped; skipped types are listed, not sent", () => {
  const files = [
    { path: "trip/README.md", size: 10 },
    { path: "trip/img/a.png", size: 20 },
    { path: "trip/notes.docx", size: 30 },
    { path: "trip/.DS_Store", size: 1 },
    { path: "trip/__MACOSX/._a.png", size: 1 },
    { path: "trip/video.MOV", size: 40 },
    { path: "trip/Makefile", size: 5 },
  ];
  const plan = planUpload(files, LIMITS, { single: false });
  assert.equal(plan.mode, "zip");
  assert.equal(plan.error, null);
  assert.deepEqual(plan.entries.map((e) => [e.path, e.index, e.stored]), [
    ["README.md", 0, false],
    ["img/a.png", 1, true],
  ]);
  assert.deepEqual(plan.skipped, ["Makefile", "notes.docx", "video.MOV"]);
  assert.equal(plan.total, 30);
  // A single file picked from a folder is zipped too (it may need its folder).
  const one = planUpload([{ path: "trip/README.md", size: 1 }], LIMITS, { single: false });
  assert.equal(one.mode, "zip");
});

test("pre-checks stop the upload with a reason", () => {
  const many = Array.from({ length: 2001 }, (_, i) => ({ path: `f${i}.md`, size: 1 }));
  assert.equal(planUpload(many, LIMITS, { single: false }).error.code, "too_many");
  const total = [
    { path: "a.md", size: LIMITS.maxBytes },
    { path: "b.css", size: 1 },
  ];
  assert.equal(planUpload(total, LIMITS, { single: false }).error.code, "too_large");
  const image = [
    { path: "a.md", size: 1 },
    { path: "img/big.JPG", size: LIMITS.maxImage + 1 },
  ];
  assert.deepEqual(planUpload(image, LIMITS, { single: false }).error, {
    code: "image_too_large",
    name: "img/big.JPG",
  });
  const nothing = [{ path: "a.docx", size: 1 }, { path: "b.pdf", size: 1 }];
  assert.equal(planUpload(nothing, LIMITS, { single: false }).error.code, "empty");
  // Skipped files do not count against the limits.
  const skippedBig = [
    { path: "a.md", size: 1 },
    { path: "movie.mov", size: LIMITS.maxBytes * 2 },
  ];
  assert.equal(planUpload(skippedBig, LIMITS, { single: false }).error, null);
});

test("the zip is named after the folder, else the first post file", () => {
  assert.equal(zipName(["trip/README.md", "trip/a.png"]), "trip.zip");
  assert.equal(zipName(["img/a.png", "Notes.md"]), "Notes.zip");
  assert.equal(zipName(["a.png"]), "import.zip");
});

test("the skipped field keeps at most 2,000 lines and 64 KiB", () => {
  assert.equal(skippedField(["a", "b"]), "a\nb");
  const lines = Array.from({ length: 2500 }, (_, i) => `f${i}`);
  assert.equal(skippedField(lines).split("\n").length, 2000);
  const long = Array.from({ length: 100 }, () => "x".repeat(1000));
  assert.ok(new TextEncoder().encode(skippedField(long)).length <= 64 * 1024);
  assert.equal(skippedField([]), "");
});

test("messages are filled in", () => {
  assert.equal(format("{name} is larger than {n} MB.", { name: "a.png", n: 20 }), "a.png is larger than 20 MB.");
  assert.equal(format("no {x}", {}), "no {x}");
  assert.equal(sizeLabel(512, "en"), "512 B");
  assert.equal(sizeLabel(24 * 1024 + 100, "en"), "24 KB");
  assert.equal(sizeLabel(1536 * 1024, "en"), "1.5 MB");
  assert.equal(sizeLabel(1536 * 1024, "vi"), "1,5 MB");
});

test("file rows follow the bytes sent", () => {
  assert.deepEqual(fileStates([10, 30, 60], 0), ["sending", "waiting", "waiting"]);
  assert.deepEqual(fileStates([10, 30, 60], 10), ["sent", "sending", "waiting"]);
  assert.deepEqual(fileStates([10, 30, 60], 45), ["sent", "sent", "sending"]);
  assert.deepEqual(fileStates([10, 30, 60], 60), ["sent", "sent", "sent"]);
});

test("a zip of nested folders round-trips, images stored and text deflated", () => {
  const enc = new TextEncoder();
  const text = enc.encode("# Trip\n\n".repeat(200));
  const image = new Uint8Array(1000).map((_, i) => (i * 7) % 256);
  const builder = new ZipBuilder();
  builder.add("README.md", text, false);
  builder.add("img/day 1/photo.png", image, true);
  builder.add("ghi-chú/bài.md", enc.encode("xin chào"), false);
  const { parts, size, ends } = builder.finish();
  const bytes = new Uint8Array(size);
  let offset = 0;
  for (const part of parts) {
    bytes.set(part, offset);
    offset += part.length;
  }
  assert.equal(offset, size);
  assert.equal(ends.length, 3);
  assert.ok(ends[0] < ends[1] && ends[1] < ends[2] && ends[2] <= size);
  const methods = {};
  const files = unzipSync(bytes, {
    filter(file) {
      methods[file.name] = file.compression;
      return true;
    },
  });
  assert.deepEqual(Object.keys(files).sort(), ["README.md", "ghi-chú/bài.md", "img/day 1/photo.png"]);
  assert.equal(strFromU8(files["README.md"]), "# Trip\n\n".repeat(200));
  assert.deepEqual(files["img/day 1/photo.png"], image);
  assert.equal(strFromU8(files["ghi-chú/bài.md"]), "xin chào");
  assert.equal(methods["README.md"], 8, "text is deflated");
  assert.equal(methods["img/day 1/photo.png"], 0, "images are stored");
});

test("the upload's token and target come before its file", () => {
  const upload = { token: "t", target: "about", skipped: ["a.mov"], blob: "bytes", name: "cv.zip" };
  assert.deepEqual(uploadFields(upload), [
    ["_csrf", "t"],
    ["target", "about"],
    ["skipped", "a.mov"],
    ["file", "bytes", "cv.zip"],
  ]);
  // An ordinary import has no target, and an empty one is not sent.
  assert.deepEqual(uploadFields({ ...upload, target: "", skipped: [] }), [
    ["_csrf", "t"],
    ["file", "bytes", "cv.zip"],
  ]);
});
