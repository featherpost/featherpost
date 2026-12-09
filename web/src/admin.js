// Formats <time datetime data-format="date|datetime"> in the browser's locale
// and time zone. The server-rendered UTC text stays when JavaScript is off.
(function () {
  var lang = document.documentElement.lang || undefined;
  var options = {
    date: { year: "numeric", month: "short", day: "numeric" },
    datetime: {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    },
  };
  var nodes = document.querySelectorAll("time[datetime][data-format]");
  Array.prototype.forEach.call(nodes, function (node) {
    var opts = options[node.getAttribute("data-format")];
    var date = new Date(node.getAttribute("datetime"));
    if (!opts || isNaN(date.getTime())) return;
    try {
      node.textContent = new Intl.DateTimeFormat(lang, opts).format(date);
    } catch (e) {
      // Keep the server-rendered text.
    }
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
