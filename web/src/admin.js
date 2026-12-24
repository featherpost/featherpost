// Formats <time datetime data-format="date|datetime|time"> and revision options in
// the browser's locale and time zone. The server-rendered UTC text stays
// when JavaScript is off.
import { formatTime, fromLocalInput, optionText, toLocalInput } from "./time_format.js";
import { initBlogFonts } from "./blog_fonts.js";
import { carriesFiles, droppedImages, showsDropAnswer, uploadForm } from "./media_drop.js";
import { initSelectAll, initStorage } from "./storage.js";
import { initBackup, initBackupProgress } from "./backup.js";
import { initSaveChanges } from "./save_changes.js";
import { initShare } from "./share.js";
import { initSiteReset } from "./site_reset.js";
import { initThemeSwatches } from "./theme_swatches.js";

(function () {
  var lang = document.documentElement.lang || undefined;
  var nodes = document.querySelectorAll("time[datetime][data-format]");
  Array.prototype.forEach.call(nodes, function (node) {
    var text = formatTime(node.getAttribute("datetime"), node.getAttribute("data-format"), { lang: lang });
    if (text !== null) node.textContent = text;
  });
  // <option> holds text only: the time is in data-datetime, the rest of
  // the label in data-rest.
  var options = document.querySelectorAll("option[data-datetime][data-rest]");
  Array.prototype.forEach.call(options, function (option) {
    var text = optionText(option.getAttribute("data-datetime"), option.getAttribute("data-rest"), { lang: lang });
    if (text !== null) option.textContent = text;
  });
})();

// A <select data-auto-submit> or <input type="radio" data-auto-submit>
// sends its form when the choice changes; the form's own button does the
// same without JavaScript.
(function () {
  var selects = document.querySelectorAll("select[data-auto-submit], input[type=radio][data-auto-submit]");
  Array.prototype.forEach.call(selects, function (select) {
    if (!select.form) return;
    select.form.classList.add("is-auto");
    select.addEventListener("change", function () {
      select.form.submit();
    });
  });
})();

// An <input type="file" data-auto-submit> sends its form as soon as a file
// is picked; the form's own upload button does the same without JavaScript.
(function () {
  var inputs = document.querySelectorAll("input[type=file][data-auto-submit]");
  Array.prototype.forEach.call(inputs, function (input) {
    if (!input.form) return;
    input.form.classList.add("is-auto");
    input.addEventListener("change", function () {
      var file = input.files && input.files[0];
      if (!file) return;
      // Too large: say so here instead of sending megabytes to be refused.
      var max = Number(input.getAttribute("data-max-bytes"));
      if (max && file.size > max) {
        // The message goes into the element named by data-alerts, else
        // into the image rows around the form.
        var target = input.getAttribute("data-alerts");
        var rows = target ? document.getElementById(target) : input.form.closest(".image-rows");
        var alert = rows && rows.querySelector(":scope > .alert");
        if (rows && !alert) {
          alert = document.createElement("p");
          alert.className = "alert";
          alert.setAttribute("role", "alert");
          rows.insertBefore(alert, rows.firstChild);
        }
        if (alert) alert.textContent = input.getAttribute("data-too-large");
        input.value = "";
        return;
      }
      input.form.submit();
    });
  });
})();

// An <input type="datetime-local" data-utc data-utc-target="id"> shows the
// stored UTC time in local time, and its form sends the chosen time in UTC
// through the hidden input named by data-utc-target. A [data-tz-name]
// element shows the browser's time zone.
(function () {
  var inputs = document.querySelectorAll("input[type=datetime-local][data-utc-target]");
  Array.prototype.forEach.call(inputs, function (input) {
    var hidden = document.getElementById(input.getAttribute("data-utc-target"));
    if (!hidden || !input.form) return;
    if (!input.value) input.value = toLocalInput(input.getAttribute("data-utc"));
    input.form.addEventListener("submit", function () {
      hidden.value = fromLocalInput(input.value);
    });
  });
  var zone = "UTC";
  try {
    zone = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch (e) {
    // Keep "UTC".
  }
  Array.prototype.forEach.call(document.querySelectorAll("[data-tz-name]"), function (node) {
    node.textContent = zone;
  });
})();

// Blog › Info: while the blog is still on UTC, offer the device's own time
// zone. Nothing changes until the button is pressed and the form saved.
(function () {
  var select = document.querySelector("select[data-tz-select]");
  var hint = document.querySelector("[data-tz-suggest]");
  if (!select || !hint || select.value !== "UTC") return;
  var zone = "";
  try {
    zone = Intl.DateTimeFormat().resolvedOptions().timeZone || "";
  } catch (e) {
    return;
  }
  // Browsers may name the zone by an older alias (Chrome: "Asia/Saigon" for
  // "Asia/Ho_Chi_Minh"), so compare each option's name as the browser
  // resolves it too.
  function resolved(name) {
    try {
      return new Intl.DateTimeFormat("en", { timeZone: name }).resolvedOptions().timeZone;
    } catch (e) {
      return "";
    }
  }
  var match = null;
  if (zone && zone !== "UTC") {
    match = Array.prototype.find.call(select.options, function (o) {
      return o.value === zone;
    }) || Array.prototype.find.call(select.options, function (o) {
      return o.value !== "UTC" && resolved(o.value) === zone;
    });
  }
  if (!match) return;
  var name = hint.querySelector("[data-tz-suggest-name]");
  if (name) name.textContent = match.value;
  hint.hidden = false;
  var use = hint.querySelector("[data-tz-use]");
  if (use) {
    use.addEventListener("click", function () {
      select.value = match.value;
      select.dispatchEvent(new Event("change", { bubbles: true }));
      hint.hidden = true;
      select.focus();
    });
  }
})();

// The colour mode radios (Settings › Appearance) show their choice at once;
// Save keeps it for the account. Leaving without saving keeps the old mode.
(function () {
  var radios = document.querySelectorAll("input[type=radio][data-color-preview]");
  Array.prototype.forEach.call(radios, function (radio) {
    radio.addEventListener("change", function () {
      if (radio.checked) document.documentElement.setAttribute("data-color-mode", radio.value);
    });
  });
})();

// Images library. "Copy link" puts the image's full address on the
// clipboard (without JavaScript the address is shown as text). Images
// dropped anywhere on the page go through the upload form: on success the
// server sends the browser to the last one; refusals come back as a page.
(function () {
  Array.prototype.forEach.call(document.querySelectorAll("button[data-copy]"), function (button) {
    if (!navigator.clipboard) return;
    button.hidden = false;
    button.addEventListener("click", function () {
      var url = new URL(button.getAttribute("data-copy"), location.href).href;
      navigator.clipboard.writeText(url).then(function () {
        var label = button.querySelector("span");
        if (label) label.textContent = button.getAttribute("data-copied");
      });
    });
  });

  var zone = document.querySelector("[data-media-drop]");
  var form = zone && document.getElementById(zone.getAttribute("data-media-drop"));
  if (!form || !window.fetch || !window.FormData) return;
  Array.prototype.forEach.call(document.querySelectorAll("[data-drop-hint]"), function (hint) {
    hint.hidden = false;
  });
  var status = document.querySelector("[data-drop-status]");
  function say(text) {
    if (!status) return;
    status.textContent = text;
    status.hidden = false;
  }
  var depth = 0;
  document.addEventListener("dragenter", function (event) {
    if (!carriesFiles(event.dataTransfer)) return;
    depth += 1;
    zone.classList.add("is-dragging");
  });
  document.addEventListener("dragleave", function () {
    if (depth > 0) depth -= 1;
    if (depth === 0) zone.classList.remove("is-dragging");
  });
  document.addEventListener("dragover", function (event) {
    if (carriesFiles(event.dataTransfer)) event.preventDefault();
  });
  document.addEventListener("drop", function (event) {
    if (!carriesFiles(event.dataTransfer)) return;
    event.preventDefault();
    depth = 0;
    zone.classList.remove("is-dragging");
    var files = droppedImages(event.dataTransfer.files);
    if (!files.length) {
      say(zone.getAttribute("data-drop-none"));
      return;
    }
    var data = uploadForm(new FormData(), form.elements._csrf.value, files);
    zone.setAttribute("aria-busy", "true");
    // The answer is the page to show (the server redirects to the last
    // image, or lists refusals): show it as it came, without loading it twice.
    // Another answer (a proxy's 413 page, a 500) is not shown.
    fetch(form.action, { method: "POST", body: data, credentials: "same-origin" })
      .then(function (res) {
        if (!showsDropAnswer(res)) throw new Error(String(res.status));
        return res.text().then(function (html) {
          document.open();
          document.write(html);
          document.close();
          if (res.redirected) history.replaceState(null, "", res.url);
        });
      })
      .catch(function () {
        zone.removeAttribute("aria-busy");
        say(zone.getAttribute("data-drop-failed"));
      });
  });
})();

initBlogFonts(document);
initStorage(document);
initSelectAll(document);
initThemeSwatches(document);
initBackup(document);
initBackupProgress(document);
initShare(document, navigator);
initSiteReset(document);
initSaveChanges(document, window);
