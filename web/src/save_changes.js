// Settings forms: a <button data-save-changes> is off until a field of its
// form differs from what the server wrote, and off again when the change is
// undone. Without JavaScript the button always works.

/** Whether `field` holds something else than the page came with. Fields that
 * are not sent, and those marked data-save-ignore, do not count. */
export function fieldChanged(field) {
  if (!field.name || field.disabled) return false;
  if (field.hasAttribute && field.hasAttribute("data-save-ignore")) return false;
  switch (field.type) {
    case "hidden":
    case "submit":
    case "button":
    case "reset":
    case "fieldset":
      return false;
    case "checkbox":
    case "radio":
      return field.checked !== field.defaultChecked;
    case "select-one":
    case "select-multiple":
      // With no option marked, the saved value is not in the list and the
      // browser shows the first one: that is a change too.
      return Array.prototype.some.call(field.options, function (o) {
        return o.selected !== o.defaultSelected;
      });
    case "color":
      return field.value.toLowerCase() !== field.defaultValue.toLowerCase();
    default:
      return field.value !== field.defaultValue;
  }
}

/** Whether `form` has something to save. A form the server refused comes back
 * with an error and the typed values, which are not saved yet. */
export function formChanged(form) {
  return (
    form.hasAttribute("data-unsaved") ||
    form.querySelector(".alert, .field-error, [aria-invalid=true]") !== null ||
    Array.prototype.some.call(form.elements, fieldChanged)
  );
}

/** Wire every `button[data-save-changes]` on `doc` to its form. */
export function initSaveChanges(doc, win) {
  Array.prototype.forEach.call(doc.querySelectorAll("button[data-save-changes]"), function (button) {
    var form = button.form;
    if (!form) return;
    function sync() {
      button.disabled = !formChanged(form);
    }
    form.addEventListener("input", sync);
    form.addEventListener("change", sync);
    // The browser may put typed values back after a reload or "Back".
    win.addEventListener("pageshow", sync);
    sync();
  });
}
