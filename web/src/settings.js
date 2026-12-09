// The post settings card: status select and primary button, schedule time,
// tag chips, the phone bottom sheet and the word count.
import { el } from "./toolbar.js";

const WORDS_PER_MINUTE = 200;
const PHONE = "(max-width: 640px)";

/** Words in plain text. */
export function countWords(text) {
  const words = String(text).trim().split(/\s+/u);
  return words[0] === "" ? 0 : words.length;
}

/** Minutes to read `words` at 200 words a minute, rounded up, at least 1. */
export function readingMinutes(words) {
  return Math.max(1, Math.ceil(words / WORDS_PER_MINUTE));
}

/** "YYYY-MM-DDTHH:MM" in the browser's time zone, for <input type="datetime-local">. */
export function toLocalInput(iso) {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Tag names from the comma-separated field, without blanks or repeats. */
export function splitTags(value) {
  const seen = new Set();
  const tags = [];
  for (const raw of String(value).split(",")) {
    const tag = raw.trim();
    if (tag && !seen.has(tag.toLowerCase())) {
      seen.add(tag.toLowerCase());
      tags.push(tag);
    }
  }
  return tags;
}

export function mountSettings({ form, t }) {
  const panel = document.getElementById("post-settings");
  const status = document.getElementById("post-status");
  const primary = document.getElementById("primary-action");
  const timeField = document.getElementById("publish-time-field");
  const time = document.getElementById("publish-time");
  const publishAt = form.elements.namedItem("publish_at");
  const tz = document.getElementById("tz-name");
  const tags = document.getElementById("post-tags");
  const wordCount = document.getElementById("word-count");

  // Time zone name and the stored schedule time in local time.
  try {
    if (tz) tz.textContent = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    // Keep "UTC".
  }
  if (time && time.dataset.utc && !time.value) time.value = toLocalInput(time.dataset.utc);

  // The primary button follows the status select.
  function syncStatus() {
    if (!status || !primary) return;
    const option = status.selectedOptions[0];
    if (!option) return;
    const label = option.dataset.label || option.textContent;
    primary.value = option.value;
    primary.setAttribute("aria-label", label);
    const text = primary.querySelector(".button-label");
    if (text) text.textContent = label;
    if (timeField) timeField.hidden = option.value !== "schedule";
  }
  status?.addEventListener("change", syncStatus);
  syncStatus();

  // Desktop: the card is an <aside> beside the text. Phones: the same
  // <aside> is moved into a <dialog> bottom sheet opened by the settings
  // button, so no element carries a role its tag does not allow.
  const phone = window.matchMedia(PHONE);
  let sheet = null;
  function layout() {
    if (!panel) return;
    if (phone.matches) {
      sheet ??= el("dialog", { class: "settings-sheet", "aria-labelledby": "settings-heading" });
      if (panel.parentElement !== sheet) {
        panel.before(sheet);
        sheet.append(panel);
      }
    } else if (sheet && panel.parentElement === sheet) {
      if (sheet.open) sheet.close();
      sheet.before(panel);
      sheet.remove();
    }
  }
  phone.addEventListener("change", layout);
  layout();
  const openSheet = () => {
    if (sheet && sheet.isConnected && !sheet.open) sheet.showModal();
  };
  document.querySelector(".settings-button")?.addEventListener("click", openSheet);
  panel?.querySelector("[data-close]")?.addEventListener("click", () => sheet?.close());
  // A form that came back with an error in the settings opens them.
  if (phone.matches && panel?.querySelector('[aria-invalid="true"]')) openSheet();

  // Tag chips under the comma-separated field.
  if (tags) {
    const chips = el("ul", { class: "tag-chips" });
    tags.closest(".field")?.append(chips);
    const render = () => {
      chips.replaceChildren(
        ...splitTags(tags.value).map((tag) =>
          el(
            "li",
            { class: "tag-chip" },
            el("span", {}, tag),
            el(
              "button",
              {
                type: "button",
                class: "tag-chip-remove",
                "aria-label": t("tag_remove", { tag }),
                onclick: () => {
                  tags.value = splitTags(tags.value)
                    .filter((x) => x !== tag)
                    .join(", ");
                  // As if typed: redraws the chips and marks the form changed.
                  tags.dispatchEvent(new Event("input", { bubbles: true }));
                  tags.focus();
                },
              },
              "×",
            ),
          ),
        ),
      );
    };
    tags.addEventListener("input", render);
    render();
  }

  return {
    /** Show the word count of `text`. */
    words(text) {
      if (!wordCount) return;
      const words = countWords(text);
      wordCount.textContent = t(words === 1 ? "word_count_one" : "word_count", {
        words: words.toLocaleString(document.documentElement.lang || undefined),
        minutes: readingMinutes(words),
      });
    },

    /** Fill the hidden publish_at before the form is sent. */
    beforeSubmit(submitter) {
      const action = submitter?.value ?? primary?.value;
      if (action !== "schedule" || !time || !publishAt) return;
      const at = time.value ? new Date(time.value) : null;
      publishAt.value = at && !Number.isNaN(at.getTime()) ? at.toISOString() : "";
    },
  };
}
