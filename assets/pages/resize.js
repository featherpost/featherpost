// Featherpost: tells the page that embeds this HTML post how tall it is,
// so the frame can grow to fit and need no scroll bar of its own.
//
// The server adds this file to every HTML page of an HTML post. It sends
// { featherpost: "height", value: <pixels> } to the parent window. The
// target origin is "*" because the frame has no origin the parent could
// name (sandboxed); the parent accepts the message only from its own frame
// and clamps the value.
(function () {
  "use strict";
  if (window.parent === window) {
    return; // Opened on its own: nobody to tell.
  }
  var pending = false;

  function send() {
    pending = false;
    var height = document.documentElement.scrollHeight;
    window.parent.postMessage({ featherpost: "height", value: height }, "*");
  }

  // At most one message per frame, however often the size changes.
  function schedule() {
    if (!pending) {
      pending = true;
      window.requestAnimationFrame(send);
    }
  }

  if (typeof ResizeObserver === "function") {
    new ResizeObserver(schedule).observe(document.documentElement);
  }
  window.addEventListener("load", schedule);
  window.addEventListener("resize", schedule);
  schedule();
})();
