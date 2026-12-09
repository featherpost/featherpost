// Formats <time datetime data-format="date|datetime"> in the browser's locale
// and time zone. The server-rendered UTC text stays when JavaScript is off.
import { formatTime } from "./time_format.js";

(function () {
  var lang = document.documentElement.lang || undefined;
  var nodes = document.querySelectorAll("time[datetime][data-format]");
  Array.prototype.forEach.call(nodes, function (node) {
    var text = formatTime(node.getAttribute("datetime"), node.getAttribute("data-format"), { lang: lang });
    if (text !== null) node.textContent = text;
  });
})();

// A <select data-auto-submit> sends its form when the choice changes; the
// form's own button does the same without JavaScript.
(function () {
  var selects = document.querySelectorAll("select[data-auto-submit]");
  Array.prototype.forEach.call(selects, function (select) {
    if (!select.form) return;
    select.form.classList.add("is-auto");
    select.addEventListener("change", function () {
      select.form.submit();
    });
  });
})();
