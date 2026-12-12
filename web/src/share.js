// The members screen: "Chia sẻ…" (Web Share API) for a link just made, and
// the ⋯ row menus (<details>, which work without JavaScript; with it, one
// stays open at a time and a click elsewhere closes it).

/** Whether this browser has the share sheet. */
export function canShare(nav) {
  return Boolean(nav && typeof nav.share === "function");
}

/** What `navigator.share` gets for a link `url` with an optional `title`. */
export function shareData(url, title) {
  return title ? { url, title } : { url };
}

/** Close every menu in `menus` except `keep` (none when `keep` is null). */
export function closeOtherMenus(menus, keep) {
  Array.prototype.forEach.call(menus, (menu) => {
    if (menu !== keep) menu.open = false;
  });
}

/** Wire the share buttons and row menus found in `doc`. */
export function initShare(doc, nav) {
  if (canShare(nav)) {
    doc.querySelectorAll("button[data-share]").forEach((button) => {
      button.hidden = false;
      button.addEventListener("click", () => {
        const data = shareData(button.getAttribute("data-share"), button.getAttribute("data-share-title"));
        // A dismissed sheet rejects; nothing to say then.
        nav.share(data).catch(() => {});
      });
    });
  }
  const menus = doc.querySelectorAll("details.row-menu");
  if (!menus.length) return;
  menus.forEach((menu) => {
    menu.addEventListener("toggle", () => {
      if (menu.open) closeOtherMenus(menus, menu);
    });
  });
  doc.addEventListener("click", (event) => {
    const inside = event.target instanceof Element && event.target.closest("details.row-menu");
    closeOtherMenus(menus, inside || null);
  });
  doc.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeOtherMenus(menus, null);
  });
}
