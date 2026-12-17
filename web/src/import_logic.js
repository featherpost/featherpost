// Pure helpers of the import page (import.js): which picked files are sent,
// the checks before sending, and the zip built in the browser. No DOM here,
// so the tests run them in Node.
import { Zip, ZipDeflate, ZipPassThrough } from "fflate";

/** Forward slashes, no leading `/` or `./`, no empty segments. */
export function cleanPath(path) {
  return String(path)
    .replace(/\\/g, "/")
    .split("/")
    .filter((part) => part !== "" && part !== ".")
    .join("/");
}

/**
 * Paths relative to the picked folder: cleaned, and when every path sits in
 * one top folder (a folder was picked or dropped), without it.
 */
export function relativePaths(paths) {
  const cleaned = paths.map(cleanPath);
  if (cleaned.length === 0 || !cleaned.every((p) => p.includes("/"))) return cleaned;
  const top = cleaned[0].split("/")[0];
  if (!cleaned.every((p) => p.split("/")[0] === top)) return cleaned;
  return cleaned.map((p) => p.slice(top.length + 1));
}

/** Files nobody means to import: Finder and Explorer leftovers. */
export function isJunk(path) {
  const parts = cleanPath(path).split("/");
  const name = parts[parts.length - 1];
  return name === ".DS_Store" || name === "Thumbs.db" || parts.includes("__MACOSX");
}

/** The lower-case extension of the file name, "" when it has none. */
export function extensionOf(path) {
  const name = cleanPath(path).split("/").pop() || "";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
}

/** Types sent without compression: already compressed. */
const STORED = new Set(["png", "jpg", "jpeg", "gif", "webp", "avif", "zip", "woff", "woff2", "mp3", "ogg"]);

/**
 * What to send for the picked `files` ({path, size}, in pick order).
 * `limits`: keep (extensions the server keeps), accepted (single-file
 * types), images (types under maxImage), maxBytes, maxImage, maxFiles.
 * `single`: the files were picked one by one (not a folder), so one
 * accepted file is sent as it is.
 *
 * Returns {mode: "single" | "zip", entries: [{index, path, size, stored}],
 * skipped: [path] (sorted), total, error: null | {code, name}}; codes:
 * type, too_large, image_too_large, too_many, empty.
 */
export function planUpload(files, limits, { single }) {
  const keep = new Set(limits.keep);
  const images = new Set(limits.images);
  const accepted = new Set(limits.accepted);
  const plan = { mode: "zip", entries: [], skipped: [], total: 0, error: null };
  if (single && files.length === 1) {
    const [file] = files;
    const path = cleanPath(file.path);
    plan.mode = "single";
    plan.total = file.size;
    if (!accepted.has(extensionOf(path))) {
      plan.error = { code: "type", name: path };
    } else if (file.size > limits.maxBytes) {
      plan.error = { code: "too_large", name: path };
    } else if (images.has(extensionOf(path)) && file.size > limits.maxImage) {
      plan.error = { code: "image_too_large", name: path };
    } else {
      plan.entries.push({ index: 0, path, size: file.size, stored: STORED.has(extensionOf(path)) });
    }
    return plan;
  }
  const paths = relativePaths(files.map((f) => f.path));
  files.forEach((file, index) => {
    const path = paths[index];
    if (!path || isJunk(path)) return;
    const ext = extensionOf(path);
    if (!keep.has(ext)) {
      plan.skipped.push(path);
      return;
    }
    plan.entries.push({ index, path, size: file.size, stored: STORED.has(ext) });
    plan.total += file.size;
  });
  plan.skipped.sort();
  const big = plan.entries.find((e) => images.has(extensionOf(e.path)) && e.size > limits.maxImage);
  if (plan.entries.length === 0) plan.error = { code: "empty", name: "" };
  else if (plan.entries.length > limits.maxFiles) plan.error = { code: "too_many", name: "" };
  else if (big) plan.error = { code: "image_too_large", name: big.path };
  else if (plan.total > limits.maxBytes) plan.error = { code: "too_large", name: "" };
  return plan;
}

/** The zip's name: the picked folder, else the first post file. */
export function zipName(paths) {
  const cleaned = paths.map(cleanPath);
  if (cleaned.length > 0 && cleaned.every((p) => p.includes("/"))) {
    const top = cleaned[0].split("/")[0];
    if (cleaned.every((p) => p.split("/")[0] === top)) return `${top}.zip`;
  }
  const post = cleaned.find((p) => ["md", "markdown", "html", "htm"].includes(extensionOf(p)));
  if (post) {
    const name = post.split("/").pop();
    return `${name.slice(0, name.lastIndexOf("."))}.zip`;
  }
  return "import.zip";
}

/** The `skipped` form field: one path a line, at most 2,000 lines and 64 KiB. */
export function skippedField(paths, maxLines = 2000, maxBytes = 64 * 1024) {
  const encoder = new TextEncoder();
  const out = [];
  let bytes = 0;
  for (const path of paths.slice(0, maxLines)) {
    const size = encoder.encode(path).length + (out.length > 0 ? 1 : 0);
    if (bytes + size > maxBytes) break;
    out.push(path);
    bytes += size;
  }
  return out.join("\n");
}

/**
 * The fields of the upload request, in the order the server reads them:
 * the token first (nothing of the file is read without it), then what the
 * upload is for and what was left out, and the file last.
 */
export function uploadFields({ token, target, skipped, blob, name }) {
  const fields = [["_csrf", token]];
  if (target) fields.push(["target", target]);
  if (skipped.length > 0) fields.push(["skipped", skippedField(skipped)]);
  fields.push(["file", blob, name]);
  return fields;
}

/** Replace each `{name}` of `template` with `values[name]`. */
export function format(template, values) {
  return String(template).replace(/\{(\w+)\}/g, (whole, name) =>
    Object.prototype.hasOwnProperty.call(values, name) ? String(values[name]) : whole,
  );
}

/** A size as the server shows it (B, KB, MB with one decimal), in `lang`. */
export function sizeLabel(bytes, lang) {
  const KB = 1024;
  if (bytes < KB) return `${bytes} B`;
  if (bytes < KB * KB) return `${Math.round(bytes / KB)} KB`;
  const mb = new Intl.NumberFormat(lang || undefined, {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  }).format(bytes / (KB * KB));
  return `${mb} MB`;
}

/**
 * The state of each file once `loaded` bytes of the zip are sent: `ends`
 * holds where each file's data ends in the zip.
 */
export function fileStates(ends, loaded) {
  let current = false;
  return ends.map((end) => {
    if (end <= loaded && loaded > 0) return "sent";
    if (!current) {
      current = true;
      return "sending";
    }
    return "waiting";
  });
}

/**
 * A zip built entry by entry on the main thread (the admin's
 * Content-Security-Policy allows no blob workers). Images and other
 * compressed files are stored, text is deflated (level 6).
 */
export class ZipBuilder {
  constructor() {
    this.parts = [];
    this.size = 0;
    this.ends = [];
    this.error = null;
    this.done = false;
    this.zip = new Zip((err, data, final) => {
      if (err) {
        this.error = err;
        return;
      }
      this.parts.push(data);
      this.size += data.length;
      if (final) this.done = true;
    });
  }

  /** Add one file; `stored` sends its bytes as they are. */
  add(path, data, stored, mtime) {
    const entry = stored ? new ZipPassThrough(path) : new ZipDeflate(path, { level: 6 });
    // Zip dates run from 1980 to 2099; others keep the default (now).
    const year = mtime instanceof Date ? mtime.getFullYear() : NaN;
    if (year >= 1980 && year <= 2099) entry.mtime = mtime;
    this.zip.add(entry);
    entry.push(data, true);
    if (this.error) throw this.error;
    this.ends.push(this.size);
  }

  /** Close the zip: its parts (for a Blob), size and the file ends. */
  finish() {
    this.zip.end();
    if (this.error) throw this.error;
    return { parts: this.parts, size: this.size, ends: this.ends };
  }
}
