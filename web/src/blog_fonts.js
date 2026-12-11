// Blog > Fonts: the preview follows the selects, the size and the sample text.

var FALLBACK = "Literata";

// The state of the preview from the chosen values. `form` is
// { fonts: [{ name, class, italic }], heading, body, scale }; an empty
// heading or body means the theme's font, previewed as Literata.
// Enter in the sample box is swallowed so it cannot submit the save form,
// unless it is the key that commits an IME composition.
export function blocksEnter(e) {
  return e.key === "Enter" && !e.isComposing && e.keyCode !== 229;
}

export function previewState(form) {
  var fonts = form.fonts || [];
  function find(name) {
    for (var i = 0; i < fonts.length; i++) if (fonts[i].name === name) return fonts[i];
    return null;
  }
  function role(value) {
    var chosen = value ? find(value) : null;
    var shown = chosen || find(FALLBACK) || { name: FALLBACK, class: "font-literata", italic: true };
    return { name: shown.name, cls: shown.class, italic: !!shown.italic, note: chosen ? "" : "theme-default" };
  }
  var scale = form.scale === "small" || form.scale === "large" ? form.scale : "normal";
  return { heading: role(form.heading), body: role(form.body), scaleClass: "scale-" + scale };
}

function setFontClass(node, cls) {
  Array.prototype.slice.call(node.classList).forEach(function (c) {
    if (c.indexOf("font-") === 0) node.classList.remove(c);
  });
  node.classList.add(cls);
}

function readForm(form) {
  var checked = form.querySelector("input[name=scale]:checked");
  return {
    fonts: JSON.parse(form.getAttribute("data-fonts") || "[]"),
    heading: form.elements.heading.value,
    body: form.elements.body.value,
    scale: checked ? checked.value : "normal",
  };
}

export function initBlogFonts(root) {
  var form = root.querySelector("form[data-blog-fonts]");
  if (!form) return;
  var sample = form.querySelector("[data-sample-input]");
  function render() {
    var state = previewState(readForm(form));
    ["heading", "body"].forEach(function (name) {
      var s = state[name];
      var block = form.querySelector('[data-role="' + name + '"]');
      if (block) {
        block.querySelector("[data-name]").textContent = s.name;
        block.querySelector("[data-note]").hidden = s.note === "";
        block.querySelectorAll("[data-font]").forEach(function (node) {
          setFontClass(node, s.cls);
        });
        var italic = block.querySelector('[data-line="italic"]');
        italic.hidden = !s.italic;
        italic.classList.toggle("preview-italic", s.italic);
      }
      var used = form.querySelector('[data-role-class="' + name + '"]');
      if (used) setFontClass(used, s.cls);
    });
    var together = form.querySelector("[data-scale]");
    if (together) {
      together.classList.remove("scale-small", "scale-normal", "scale-large");
      together.classList.add(state.scaleClass);
    }
    if (sample) {
      form.querySelectorAll("[data-sample]").forEach(function (node) {
        node.textContent = sample.value;
      });
    }
  }
  form.addEventListener("change", render);
  form.addEventListener("input", render);
  if (sample) {
    // Enter in the sample text must not save the form, but an Enter that
    // commits an IME composition (Telex/VNI on Safari) must go through.
    sample.addEventListener("keydown", function (e) {
      if (blocksEnter(e)) e.preventDefault();
    });
  }
  render();
}
