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

  // The height of the content. Not documentElement.scrollHeight: that is
  // never less than the frame itself, so a short page could not shrink a
  // frame that starts taller than it. The <html> box (body margins
  // included) and whatever overflows the body are measured instead.
  function contentHeight() {
    var html = document.documentElement.getBoundingClientRect().height;
    var body = document.body ? document.body.scrollHeight : 0;
    return Math.ceil(Math.max(html, body));
  }

  function send() {
    pending = false;
    window.parent.postMessage({ featherpost: "height", value: contentHeight() }, "*");
  }

  // At most one message per frame, however often the size changes.
  function schedule() {
    if (!pending) {
      pending = true;
      window.requestAnimationFrame(send);
    }
  }

  if (typeof ResizeObserver === "function") {
    var observer = new ResizeObserver(schedule);
    observer.observe(document.documentElement);
    if (document.body) {
      observer.observe(document.body);
    }
  }
  window.addEventListener("load", schedule);
  window.addEventListener("resize", schedule);
  schedule();
})();
