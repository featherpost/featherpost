//! The About page in the editor and on the HTML post page: it is a page,
//! not a post, and its buttons say what Blog › About says.

use std::collections::BTreeMap;

use crate::render::i18n::{self, Locale};

/// The catalog key to show for `key`: the About page's own text where an
/// ordinary post's would not fit, else `key` itself.
pub(super) fn text_key(about: bool, key: &'static str) -> &'static str {
    if !about {
        return key;
    }
    match key {
        "editor.title_placeholder" => "about.title_placeholder",
        "editor.content_label" => "about.content_label",
        "editor.needs_js" => "about.needs_js",
        "editor.publish" | "editor.choice_publish" => "about.publish",
        "editor.unpublish" | "editor.choice_unpublish" => "about.unpublish",
        "editor.saved_published" => "about.saved_published",
        "editor.saved_unpublished" => "about.saved_unpublished",
        "editor.notice_already_published" => "about.notice_already_published",
        "editor.notice_not_published" => "about.notice_not_published",
        "editor.stop_conflict" => "about.stop_conflict",
        "error.post_content_too_large" => "about.content_too_large",
        other => other,
    }
}

/// The texts of editor.js, with the About page's own where it has them.
pub(super) fn editor_texts(locale: Locale, about: bool) -> BTreeMap<&'static str, &'static str> {
    let mut texts = i18n::with_prefix(locale, "editor.");
    for (key, text) in &mut texts {
        if let Some(own) = i18n::translate(locale, text_key(about, key)) {
            *text = own;
        }
    }
    texts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_about_page_has_its_own_texts() {
        for locale in [Locale::En, Locale::Vi] {
            assert_eq!(
                editor_texts(locale, false),
                i18n::with_prefix(locale, "editor.")
            );
            let own = editor_texts(locale, true);
            assert_eq!(
                own.get("editor.stop_conflict").copied(),
                i18n::translate(locale, "about.stop_conflict")
            );
        }
        assert_eq!(text_key(true, "editor.save_draft"), "editor.save_draft");
        assert_eq!(text_key(false, "editor.publish"), "editor.publish");
    }
}
