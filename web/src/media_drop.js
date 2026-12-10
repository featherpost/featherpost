// What the Images library sends when images are dropped on the page.

/** Whether a drag carries files (not text or a link). */
export function carriesFiles(dataTransfer) {
  return !!dataTransfer && Array.prototype.indexOf.call(dataTransfer.types || [], "Files") !== -1;
}

/** The dropped files that say they are images; the server checks them. */
export function droppedImages(files) {
  return Array.prototype.filter.call(files || [], function (file) {
    return /^image\//.test(file.type || "");
  });
}

/** Fill `data` (a FormData) as the upload form would: the CSRF token
 * first (the server reads it before any file), then one `file` per image. */
export function uploadForm(data, csrf, files) {
  data.append("_csrf", csrf);
  files.forEach(function (file) {
    data.append("file", file, file.name);
  });
  return data;
}
