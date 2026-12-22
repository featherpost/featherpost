// Quick colour picks beside a theme's colour option: each swatch sets the
// <input type="color"> it belongs to. Without JavaScript the swatches stay
// hidden and the colour field alone is used.

/** The swatch colour that `value` matches, case ignored, or null. */
export function matchingSwatch(value, colors) {
  var v = String(value || "").toLowerCase();
  for (var i = 0; i < colors.length; i++) {
    if (String(colors[i]).toLowerCase() === v) return colors[i];
  }
  return null;
}

/** Wire every `[data-swatches]` group on `doc` to its colour field. */
export function initThemeSwatches(doc) {
  doc.querySelectorAll("[data-swatches]").forEach(function (group) {
    var input = doc.getElementById(group.getAttribute("data-swatches"));
    if (!input) return;
    var buttons = Array.prototype.slice.call(group.querySelectorAll("[data-color]"));
    var colors = buttons.map(function (b) {
      return b.getAttribute("data-color");
    });
    function sync() {
      var match = matchingSwatch(input.value, colors);
      buttons.forEach(function (b) {
        b.setAttribute("aria-pressed", String(b.getAttribute("data-color") === match));
      });
    }
    buttons.forEach(function (b) {
      b.addEventListener("click", function () {
        input.value = b.getAttribute("data-color");
        input.dispatchEvent(new Event("input", { bubbles: true }));
        input.dispatchEvent(new Event("change", { bubbles: true }));
        sync();
      });
    });
    input.addEventListener("input", sync);
    group.hidden = false;
    sync();
  });
}
