// Featherpost: opens the print dialog of the About page's print version
// once the page has loaded, and adds a thin bar for browsers that block
// the dialog: a Print button and a line saying what to do instead.
//
// The server adds this file to the entry page of an uploaded HTML page
// opened with ?print=1, and puts the same text inline in the page it builds
// from Markdown. The texts of the bar come from the data-print and
// data-hint attributes of the script's own tag.
(function () {
  "use strict";
  var texts = document.currentScript.dataset;
  var asked = false;

  // Some in-app browsers have no print() or throw: the bar is what is left.
  function openDialog() {
    try {
      window.print();
    } catch (error) {
      return;
    }
  }

  // Once, and not at all when the page has already opened the dialog.
  function openOnce() {
    if (!asked) {
      asked = true;
      openDialog();
    }
  }

  window.addEventListener("beforeprint", function () {
    asked = true;
  });
  window.addEventListener(
    "load",
    function () {
      // Without its fonts the first print would show the fallback ones.
      var fonts = document.fonts && document.fonts.ready;
      if (fonts) {
        fonts.then(openOnce, openOnce);
      } else {
        openOnce();
      }
    },
    { once: true },
  );

  // In a shadow tree, with !important: the page's own CSS can neither
  // restyle the bar nor bring it back on paper.
  var host = document.createElement("div");
  var style = document.createElement("style");
  style.textContent =
    ":host{all:initial!important;position:fixed!important;left:0!important;right:0!important;" +
    "bottom:0!important;z-index:2147483647!important;display:flex!important;" +
    "flex-wrap:wrap!important;align-items:center!important;gap:8px 12px!important;" +
    "padding:8px 16px!important;background:#fff!important;" +
    "border-top:1px solid #e3e5e8!important;color:#15171c!important;" +
    "font:14px/1.4 system-ui,-apple-system,sans-serif!important}" +
    "button{min-height:40px;padding:0 16px;border:0;border-radius:6px;background:#15171c;" +
    "color:#fff;font:inherit;font-weight:600;cursor:pointer}" +
    "button:focus-visible{outline:2px solid #15171c;outline-offset:2px}" +
    "span{flex:1 1 200px}" +
    "@media print{:host{display:none!important}}";
  var button = document.createElement("button");
  button.textContent = texts.print;
  button.addEventListener("click", openDialog);
  var hint = document.createElement("span");
  hint.textContent = texts.hint;
  host.attachShadow({ mode: "open" }).append(style, button, hint);

  // Room below the page, so the bar covers none of it; paper is untouched.
  // The rule stands inside the bar's element and goes away with it.
  var room = document.createElement("style");
  function keepRoom() {
    room.textContent =
      "@media screen{html{padding-bottom:" + host.offsetHeight + "px!important}}";
  }
  host.append(room);
  // Beside the body, so the page's layout does not change.
  document.documentElement.append(host);
  keepRoom();
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(keepRoom).observe(host);
  }
})();
