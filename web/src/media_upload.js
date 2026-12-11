// Image uploads from the editor (paste, drop, the image dialog) to
// POST /api/v1/media. The server takes one heavy upload at a time, so the
// editor sends them one after another.
import { errorCode } from "./editor_logic.js";

/** The image types the server stores (never SVG). */
export const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/** The files of a paste or drop (`DataTransfer`) the server can store. */
export function imageFiles(dataTransfer) {
  return Array.from(dataTransfer?.files ?? []).filter((file) => IMAGE_TYPES.includes(file.type));
}

/** The images of a paste. None when it also carries formatted text: word
 * processors, spreadsheets and browsers add a picture of what was copied,
 * and the text is what the writer means to paste. */
export function pastedImages(clipboardData) {
  if (!clipboardData) return [];
  if (typeof clipboardData.getData === "function" && clipboardData.getData("text/html")) return [];
  return imageFiles(clipboardData);
}

/**
 * A queue that runs `upload(file)` for one file at a time, in the order
 * added. `add(file)` resolves or rejects with that file's own result; a
 * failure does not stop the files after it. `size()` counts the files
 * waiting or uploading.
 */
export function createUploadQueue({ upload }) {
  let tail = Promise.resolve();
  let size = 0;
  return {
    add(file) {
      size += 1;
      const run = tail.then(() => upload(file));
      tail = run.then(
        () => {},
        () => {},
      );
      return run.finally(() => {
        size -= 1;
      });
    },
    size: () => size,
  };
}

/** Send `file` as the one `file` field; resolves with the media item. A
 * failure is an Error with `code` (as `errorCode`), `reason`, the
 * server's message when it sent one, and `percent`, the used percent of
 * the disk when the server refused it as full. */
export async function sendImage({ fetch, url, csrf }, file) {
  const body = new FormData();
  body.append("file", file, file.name ?? "image");
  let res;
  try {
    res = await fetch(url, {
      method: "POST",
      credentials: "same-origin",
      headers: { "X-CSRF-Token": csrf, Accept: "application/json" },
      body,
    });
  } catch {
    throw failure(0, null);
  }
  let json = null;
  try {
    json = await res.json();
  } catch {
    json = null;
  }
  if (!res.ok || json === null) throw failure(res.status, json);
  return json;
}

function failure(status, json) {
  const code = errorCode(status, json);
  const message = json?.error?.message;
  const percent = json?.error?.percent;
  return Object.assign(new Error(code), {
    code,
    reason: typeof message === "string" && message ? message : null,
    percent: Number.isFinite(percent) ? percent : null,
  });
}

/** Errors the editor explains in its own words (the server's message is
 * English); any other code shows the server's message. */
const KNOWN_REASONS = {
  network: "media_reason_network",
  too_large: "media_reason_too_large",
  unsupported_type: "media_reason_unsupported_type",
  invalid: "media_reason_invalid",
  image_busy: "media_reason_busy",
};
const GENERIC_CODES = new Set(["bad_request", "internal", "csrf"]);

/** The words after "Could not upload the image:" for a failed upload. */
export function failureReason(err, t) {
  if (err?.code === "disk_full") {
    return Number.isFinite(err.percent) ? t("media_reason_disk_full", { percent: err.percent }) : t("media_reason_disk_full_plain");
  }
  const known = KNOWN_REASONS[err?.code];
  if (known) return t(known);
  if (err?.reason && !GENERIC_CODES.has(err?.code)) return err.reason;
  return t("media_reason_other");
}
