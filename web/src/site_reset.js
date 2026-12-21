// Settings › System › Reset to defaults: the reset button opens once the
// confirmation word (the blog name in capitals, without accents or spaces)
// is typed back exactly, spaces included, unless the page says
// the reset must wait (a backup to make first, a run in progress). The
// server renders the button shut only while the reset must wait and checks
// the word again; without JavaScript a wrong word is refused there.

/** Whether `typed` is exactly the confirmation `word`: spaces and case
 * count. */
export function titleMatches(typed, word) {
  return String(typed) === String(word);
}

/** Whether `typed` has already gone wrong: something typed that is not
 * the start of `word` (a word still being typed is not wrong yet). */
export function typedWrong(typed, word) {
  typed = String(typed);
  return typed !== "" && !String(word).startsWith(typed);
}

/** Wire the confirm form on `doc` when the page shows it. */
export function initSiteReset(doc) {
  var input = doc.querySelector("[data-reset-title]");
  var submit = doc.querySelector("[data-reset-submit]");
  if (!input || !submit || !input.form) return;
  var blocked = input.form.getAttribute("data-blocked") === "true";
  var hint = doc.querySelector("[data-reset-hint]");
  var title = input.getAttribute("data-reset-title");
  function update() {
    var match = titleMatches(input.value, title);
    var wrong = typedWrong(input.value, title);
    submit.disabled = blocked || !match;
    if (wrong) input.setAttribute("aria-invalid", "true");
    else input.removeAttribute("aria-invalid");
    // While blocked the hint says why; otherwise whether the word matches.
    if (hint && !blocked) {
      var key = match ? "data-text-match" : wrong ? "data-text-wrong" : "data-text-case";
      hint.textContent = hint.getAttribute(key);
      hint.classList.toggle("is-wrong", wrong);
    }
  }
  input.addEventListener("input", update);
  update();
}
