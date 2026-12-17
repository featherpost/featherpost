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

  // Lazy images far down the page are not loaded yet: load them all now.
  // Resolves when each has loaded or failed.
  function imagesLoaded() {
    var pending = [];
    Array.prototype.forEach.call(document.images, function (image) {
      if (image.loading === "lazy") {
        image.loading = "eager";
      }
      if (!image.complete) {
        pending.push(
          new Promise(function (done) {
            image.addEventListener("load", done, { once: true });
            image.addEventListener("error", done, { once: true });
          }),
        );
      }
    });
    return Promise.all(pending);
  }

  // `promise`, or nothing after `ms`: a slow image does not hold the
  // dialog back for long.
  function atMost(promise, ms) {
    return Promise.race([
      promise,
      new Promise(function (done) {
        setTimeout(done, ms);
      }),
    ]);
  }

  window.addEventListener("beforeprint", function () {
    asked = true;
  });
  window.addEventListener(
    "load",
    function () {
      if (typeof Promise !== "function") {
        openOnce();
        return;
      }
      // Without its fonts the first print would show the fallback ones,
      // and without its images, empty boxes.
      var fonts = document.fonts && document.fonts.ready;
      atMost(Promise.all([fonts, imagesLoaded()]), 4000).then(function () {
        // The room is a nicety: the dialog opens whatever happens to it.
        try {
          keepRoom();
        } catch (error) {
          // The load listener below has already reported the same failure.
        }
        openOnce();
      }, openOnce);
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
  // The rules stand inside the bar's element and go away with it.
  var room = document.createElement("style");
  // A page that fixes the height of html or body (100%, 100vh) lets its
  // text run past the html box, below the room: this element, put after
  // the last line, makes the room there.
  var end = document.createElement("featherpost-room");
  var hidden = "featherpost-room{display:none!important}";

  // The body scrolls on its own only when html's overflow is not visible
  // (else the body's goes to the window).
  function bodyScrolls(body) {
    var own = getComputedStyle(body).overflowY;
    return (
      getComputedStyle(document.documentElement).overflowY !== "visible" &&
      (own === "auto" || own === "scroll")
    );
  }

  function keepRoom() {
    var root = document.documentElement;
    var body = document.body;
    var bar = host.offsetHeight;
    var top = window.pageYOffset || 0;
    var rules = "html{padding-bottom:" + bar + "px!important}";
    if (body && bodyScrolls(body)) {
      // Its own scrolling ends above the bar. In pixels of the visible
      // window (100vh is the larger one on phones), less what lies around
      // the content box: margin, and padding and border unless the page
      // counts them in.
      var css = getComputedStyle(body);
      var px = function (name) {
        return parseFloat(css[name]) || 0;
      };
      var around = bar + body.getBoundingClientRect().top + top + px("marginBottom");
      if (css.boxSizing !== "border-box") {
        around +=
          px("paddingTop") + px("paddingBottom") +
          px("borderTopWidth") + px("borderBottomWidth");
      }
      rules +=
        "body{max-height:" + Math.max(0, window.innerHeight - around) + "px!important}";
    }
    room.textContent = hidden + "@media screen{" + rules + "}";
    // Measured without the end element.
    var last = root.scrollHeight;
    if (last > root.getBoundingClientRect().bottom + top + 1) {
      rules +=
        "featherpost-room{display:block!important;position:absolute!important;" +
        "left:0!important;top:" + last + "px!important;width:1px!important;" +
        "height:" + bar + "px!important;margin:0!important;padding:0!important;" +
        "border:0!important;visibility:hidden!important}";
      room.textContent = hidden + "@media screen{" + rules + "}";
    }
  }
  host.append(room);
  // Beside the body, so the page's layout does not change.
  document.documentElement.append(host, end);
  keepRoom();
  window.addEventListener("load", keepRoom);
  window.addEventListener("resize", keepRoom);
  if (typeof ResizeObserver === "function") {
    var watch = new ResizeObserver(keepRoom);
    watch.observe(host);
    if (document.body) {
      watch.observe(document.body);
    }
  }
})();
