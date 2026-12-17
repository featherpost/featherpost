// The import pages. Step 1: a folder (picked or dropped) or several files
// are zipped here, one file is sent as it is; the upload shows its
// progress and opens the report. Step 2: added images, one or several
// (zipped the same way). Limits and messages come from data-* attributes
// the server renders. Without JavaScript the plain forms post one file.
import {
  ZipBuilder,
  cleanPath,
  extensionOf,
  fileStates,
  format,
  planUpload,
  sizeLabel,
  uploadFields,
  zipName,
} from "./import_logic.js";

(function () {
  var lang = document.documentElement.lang || undefined;
  // Walking a dropped folder stops here; the plan then says "too many".
  var WALK_MAX = 20000;

  function words(list) {
    return String(list || "")
      .split(/\s+/)
      .filter(Boolean);
  }

  function limitsOf(form) {
    return {
      keep: words(form.dataset.keep),
      accepted: words(form.dataset.accepted),
      images: words(form.dataset.images),
      maxBytes: Number(form.dataset.maxBytes),
      maxImage: Number(form.dataset.maxImage),
      maxFiles: Number(form.dataset.maxFiles),
    };
  }

  function alertsOf(form) {
    return document.getElementById(form.dataset.alerts);
  }

  // `warn`: a mix-up the person can put right (amber), not a failure.
  function showAlert(form, text, warn) {
    var box = alertsOf(form);
    if (!box) return;
    var p = document.createElement("p");
    p.className = warn ? "alert alert-warn" : "alert";
    p.setAttribute("role", "alert");
    p.textContent = text;
    box.replaceChildren(p);
  }

  function clearAlerts(form) {
    var box = alertsOf(form);
    if (box) box.replaceChildren();
  }

  function planMessage(form, error) {
    var d = form.dataset;
    switch (error.code) {
      case "type":
        // Blog › About: a PDF is the CV, added in its own card.
        if (d.msgPdf && extensionOf(error.name) === "pdf") {
          return format(d.msgPdf, { detail: error.name.split("/").pop() });
        }
        return d.msgType;
      case "image_too_large":
        return format(d.msgImageTooLarge, { name: error.name });
      case "too_many":
        return d.msgTooMany;
      case "empty":
        return d.msgEmpty;
      default:
        return d.msgTooLarge;
    }
  }

  // The 422 page: its messages replace ours (same page, same ids).
  function showResponse(form, html) {
    var box = alertsOf(form);
    var doc = new DOMParser().parseFromString(html, "text/html");
    var incoming = box && doc.getElementById(box.id);
    if (!incoming || !incoming.firstElementChild) return false;
    box.replaceChildren.apply(
      box,
      Array.prototype.map.call(incoming.childNodes, function (node) {
        return document.importNode(node, true);
      }),
    );
    return true;
  }

  function readFile(file) {
    return file.arrayBuffer().then(function (buffer) {
      return new Uint8Array(buffer);
    });
  }

  // Each file of a dropped entry (recursively), with its path.
  function walk(entry, out) {
    if (out.length > WALK_MAX) return Promise.resolve();
    if (entry.isFile) {
      return new Promise(function (resolve, reject) {
        entry.file(function (file) {
          out.push({ file: file, path: entry.fullPath || file.name });
          resolve();
        }, reject);
      });
    }
    if (!entry.isDirectory) return Promise.resolve();
    var reader = entry.createReader();
    function next() {
      return new Promise(function (resolve, reject) {
        reader.readEntries(resolve, reject);
      }).then(function (batch) {
        if (batch.length === 0 || out.length > WALK_MAX) return undefined;
        return batch
          .reduce(function (chain, child) {
            return chain.then(function () {
              return walk(child, out);
            });
          }, Promise.resolve())
          .then(next);
      });
    }
    return next();
  }

  /**
   * One upload: zip when needed, then send with progress. `ui` shows it:
   * start(plan, name), zipping(done, total), progress(sent, total, ends),
   * uploaded(), reset().
   */
  function Uploader(form, ui) {
    this.form = form;
    this.ui = ui;
    this.xhr = null;
    this.cancelled = false;
  }

  Uploader.prototype.cancel = function () {
    this.cancelled = true;
    if (this.xhr) this.xhr.abort();
    this.xhr = null;
    this.ui.reset();
  };

  Uploader.prototype.run = function (picked, single) {
    var self = this;
    var form = this.form;
    self.cancelled = false;
    clearAlerts(form);
    var plan = planUpload(
      picked.map(function (p) {
        return { path: p.path, size: p.file.size };
      }),
      limitsOf(form),
      { single: single },
    );
    if (plan.error) {
      var pdf = plan.error.code === "type" && !!form.dataset.msgPdf && extensionOf(plan.error.name) === "pdf";
      showAlert(form, planMessage(form, plan.error), pdf);
      self.ui.reset();
      return Promise.resolve();
    }
    var name =
      plan.mode === "single"
        ? picked[0].file.name
        : zipName(
            picked.map(function (p) {
              return p.path;
            }),
          );
    self.ui.start(plan, name);
    var build;
    if (plan.mode === "single") {
      build = Promise.resolve({ blob: picked[0].file, ends: [picked[0].file.size] });
    } else {
      var zip = new ZipBuilder();
      build = plan.entries
        .reduce(function (chain, entry, i) {
          return chain.then(function () {
            if (self.cancelled) return undefined;
            var file = picked[entry.index].file;
            return readFile(file).then(function (data) {
              if (self.cancelled) return;
              zip.add(entry.path, data, entry.stored, file.lastModified ? new Date(file.lastModified) : undefined);
              self.ui.zipping(i + 1, plan.entries.length);
            });
          });
        }, Promise.resolve())
        .then(function () {
          if (self.cancelled) return null;
          var out = zip.finish();
          return { blob: new Blob(out.parts, { type: "application/zip" }), ends: out.ends };
        });
    }
    return build.then(
      function (built) {
        if (!built || self.cancelled) return;
        if (built.blob.size > Number(form.dataset.maxBytes)) {
          showAlert(form, form.dataset.msgTooLarge);
          self.ui.reset();
          return;
        }
        self.send(built.blob, name, plan.skipped, built.ends);
      },
      function () {
        showAlert(form, form.dataset.msgFailed);
        self.ui.reset();
      },
    );
  };

  Uploader.prototype.send = function (blob, name, skipped, ends) {
    var self = this;
    var form = this.form;
    var data = new FormData();
    uploadFields({
      token: form.elements._csrf.value,
      target: form.elements.target ? form.elements.target.value : "",
      skipped: skipped,
      blob: blob,
      name: name,
    }).forEach(function (field) {
      data.append.apply(data, field);
    });
    var xhr = new XMLHttpRequest();
    self.xhr = xhr;
    xhr.open("POST", form.action);
    xhr.upload.addEventListener("progress", function (event) {
      if (!event.lengthComputable) return;
      // The form fields around the file are a few hundred bytes.
      var sent = Math.max(0, Math.min(blob.size, event.loaded - (event.total - blob.size)));
      self.ui.progress(sent, blob.size, ends);
    });
    xhr.upload.addEventListener("load", function () {
      self.ui.progress(blob.size, blob.size, ends);
      self.ui.uploaded();
    });
    xhr.addEventListener("load", function () {
      self.xhr = null;
      var target = xhr.responseURL ? new URL(xhr.responseURL) : null;
      var posted = new URL(form.action, location.href);
      if (xhr.status === 200 && target && target.pathname !== posted.pathname) {
        self.ui.done(target.href);
        location.assign(target.href);
        return;
      }
      if (!(xhr.status === 422 && showResponse(form, xhr.responseText))) {
        showAlert(form, form.dataset.msgFailed);
      }
      self.ui.reset();
    });
    xhr.addEventListener("error", function () {
      self.xhr = null;
      showAlert(form, form.dataset.msgFailed);
      self.ui.reset();
    });
    self.ui.progress(0, blob.size, ends);
    xhr.send(data);
  };

  // Step 1: the queue card shows the name, size, phase and one row a file.
  function queueUi(form, queue) {
    var q = queue.dataset;
    var nameEl = queue.querySelector("[data-queue-name]");
    var metaEl = queue.querySelector("[data-queue-meta]");
    var barEl = queue.querySelector("[data-queue-bar]");
    var bar = barEl && barEl.parentElement;
    var statusEl = queue.querySelector("[data-queue-status]");
    var list = queue.querySelector("[data-queue-files]");
    var cont = queue.querySelector("[data-queue-continue]");
    var rows = [];
    var states = [];

    function setBar(fraction) {
      var pct = Math.round(Math.max(0, Math.min(1, fraction)) * 100);
      barEl.style.width = pct + "%";
      bar.setAttribute("aria-valuenow", String(pct));
    }

    function row(path, state) {
      var li = document.createElement("li");
      var p = document.createElement("span");
      p.className = "import-file-path";
      p.textContent = path;
      var s = document.createElement("span");
      s.className = "import-file-state state-" + state;
      s.textContent = q["state" + state.charAt(0).toUpperCase() + state.slice(1)];
      li.append(p, s);
      list.append(li);
      return s;
    }

    function setState(i, state) {
      if (states[i] === state) return;
      states[i] = state;
      rows[i].className = "import-file-state state-" + state;
      rows[i].textContent = q["state" + state.charAt(0).toUpperCase() + state.slice(1)];
    }

    return {
      start: function (plan, name) {
        form.classList.add("is-busy");
        queue.hidden = false;
        nameEl.textContent = name;
        var count = plan.entries.length;
        metaEl.textContent =
          (count === 1 ? q.msgFile : format(q.msgFiles, { n: count })) + " · " + sizeLabel(plan.total, lang);
        list.replaceChildren();
        rows = plan.entries.map(function (e) {
          return row(e.path, "waiting");
        });
        states = rows.map(function () {
          return "waiting";
        });
        plan.skipped.forEach(function (path) {
          row(path, "skipped");
        });
        cont.removeAttribute("href");
        cont.setAttribute("aria-disabled", "true");
        setBar(0);
        statusEl.textContent =
          plan.mode === "zip" ? format(q.msgZipping, { done: 0, total: count }) : "";
      },
      zipping: function (done, total) {
        statusEl.textContent = format(q.msgZipping, { done: done, total: total });
      },
      progress: function (sent, total, ends) {
        setBar(total ? sent / total : 1);
        statusEl.textContent = format(q.msgUploading, {
          sent: sizeLabel(sent, lang),
          total: sizeLabel(total, lang),
        });
        fileStates(ends, sent).forEach(function (state, i) {
          if (rows[i]) setState(i, state);
        });
      },
      uploaded: function () {
        statusEl.textContent = q.msgDone;
      },
      done: function (href) {
        cont.href = href;
        cont.removeAttribute("aria-disabled");
      },
      reset: function () {
        form.classList.remove("is-busy");
        queue.hidden = true;
        list.replaceChildren();
        Array.prototype.forEach.call(form.querySelectorAll("input[type=file]"), function (input) {
          input.value = "";
        });
      },
    };
  }

  // Step 2: one status line under the add button.
  function lineUi(form) {
    var line = form.querySelector("[data-add-status]");
    var hint = line ? line.textContent : "";
    var d = form.dataset;
    return {
      start: function () {
        form.classList.add("is-busy");
      },
      zipping: function (done, total) {
        if (line) line.textContent = format(d.msgZipping, { done: done, total: total });
      },
      progress: function (sent, total) {
        if (line) {
          line.textContent = format(d.msgUploading, {
            sent: sizeLabel(sent, lang),
            total: sizeLabel(total, lang),
          });
        }
      },
      uploaded: function () {},
      done: function () {},
      reset: function () {
        form.classList.remove("is-busy");
        if (line) line.textContent = hint;
        Array.prototype.forEach.call(form.querySelectorAll("input[type=file]"), function (input) {
          input.value = "";
        });
      },
    };
  }

  function loose(files) {
    return Array.prototype.map.call(files, function (file) {
      return { file: file, path: file.webkitRelativePath || file.name };
    });
  }

  var upload = document.querySelector("form[data-import=upload]");
  if (upload) {
    var queue = document.getElementById(upload.dataset.queue);
    var uploader = new Uploader(upload, queueUi(upload, queue));
    upload.classList.add("is-js");
    Array.prototype.forEach.call(upload.querySelectorAll("input[data-pick]"), function (input) {
      input.addEventListener("change", function () {
        if (!input.files || input.files.length === 0) return;
        var folder = input.getAttribute("data-pick") === "folder";
        uploader.run(loose(input.files), !folder);
      });
    });
    var cancel = queue.querySelector("[data-queue-cancel]");
    cancel.addEventListener("click", function () {
      uploader.cancel();
    });
    upload.addEventListener("dragover", function (event) {
      event.preventDefault();
      upload.classList.add("is-over");
    });
    upload.addEventListener("dragleave", function (event) {
      if (!upload.contains(event.relatedTarget)) upload.classList.remove("is-over");
    });
    upload.addEventListener("drop", function (event) {
      event.preventDefault();
      upload.classList.remove("is-over");
      var dt = event.dataTransfer;
      if (!dt) return;
      // Entries must be taken before the event ends.
      var entries = Array.prototype.map
        .call(dt.items || [], function (item) {
          return item.kind === "file" && item.webkitGetAsEntry ? item.webkitGetAsEntry() : null;
        })
        .filter(Boolean);
      if (entries.length === 0) {
        if (dt.files && dt.files.length > 0) uploader.run(loose(dt.files), dt.files.length === 1);
        return;
      }
      var single = entries.length === 1 && entries[0].isFile;
      var out = [];
      entries
        .reduce(function (chain, entry) {
          return chain.then(function () {
            return walk(entry, out);
          });
        }, Promise.resolve())
        .then(
          function () {
            out.forEach(function (p) {
              p.path = cleanPath(p.path);
            });
            uploader.run(out, single);
          },
          function () {
            showAlert(upload, upload.dataset.msgFailed);
          },
        );
    });
  }

  var add = document.querySelector("form[data-import=add]");
  if (add) {
    var adder = new Uploader(add, lineUi(add));
    add.classList.add("is-js");
    Array.prototype.forEach.call(add.querySelectorAll("input[data-pick]"), function (input) {
      // Several images are zipped; without JavaScript one is sent.
      input.multiple = true;
      input.addEventListener("change", function () {
        if (!input.files || input.files.length === 0) return;
        adder.run(
          Array.prototype.map.call(input.files, function (file) {
            return { file: file, path: file.name };
          }),
          true,
        );
      });
    });
  }
})();
