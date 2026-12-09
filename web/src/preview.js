// The Preview button: the preview shows the newest stored text, so unsaved
// typing is saved first. The preview form sends only `_csrf`; the main
// form and its save path are not involved.

/** The tab the preview opens in while unsaved text is being saved. */
export const PREVIEW_WINDOW = "featherpost-preview";

const UNSAVED = new Set(["pending", "saving", "error"]);

/**
 * Handle the preview form's `submit` event. With nothing unsaved, the
 * browser submits the form itself (new tab). Otherwise the tab is opened
 * now, during the click, so popup blockers allow it; the form is sent into
 * it once autosave has run. Resolves to true when it saved first.
 */
export function previewSubmit(event, { form, autosave, openWindow }) {
  if (!UNSAVED.has(autosave.state().kind)) return Promise.resolve(false);
  event.preventDefault();
  openWindow("", PREVIEW_WINDOW);
  return autosave.flush().then(() => {
    const target = form.target;
    form.target = PREVIEW_WINDOW;
    form.submit();
    form.target = target;
    return true;
  });
}
