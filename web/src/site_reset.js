// Settings › System › Reset to defaults: the reset button opens once the
// blog name is typed back (trimmed, case-sensitive), unless the page says
// the reset must wait (a backup to make first, a run in progress). The
// server renders the button shut only while the reset must wait and checks
// the name again; without JavaScript a wrong name is refused there.

/** Whether `typed` is the blog name `title`: spaces around it do not
 * count, case does. */
export function titleMatches(typed, title) {
  return String(typed).trim() === String(title);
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
    submit.disabled = blocked || !match;
    // While blocked the hint says why; otherwise whether the name matches.
    if (hint && !blocked) {
      hint.textContent = hint.getAttribute(match ? "data-text-match" : "data-text-case");
    }
  }
  input.addEventListener("input", update);
  update();
}
