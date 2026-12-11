//! Every setting key the code writes is classified: it either counts as a
//! content change for the backup counter (a trigger in
//! `migrations/0012_backups.sql` bumps it) or it is one of the noisy keys
//! the triggers skip. A new key fails this test until it is added to one of
//! the two lists below, and, when noisy, to the triggers' `WHEN` clause.

use std::fs;
use std::path::Path;

/// Keys (or prefixes ending in `.`/`_`) whose change must count.
const CONTENT_KEYS: &[&str] = &[
    "site_title",
    "site_description",
    "site_language",
    "site_timezone",
    "active_theme",
    "font_",
    "alert_email_",
    "alert_telegram_",
    "update_check",
    // Built with `format!("theme_options.{name}")` in services::themes.
    "theme_options.",
];

/// Keys the triggers skip: the app rewrites them on its own.
const NOISY_PREFIXES: &[&str] = &["storage_snapshot", "alert_disk_", "update_", "backup_"];

/// Exceptions to the noisy prefixes that still count (listed in the
/// content list above): `update_check` is a user choice.
/// Calls whose key is a variable: (file, argument, a key it takes).
/// Listed by hand; any other variable key fails the test.
const DYNAMIC: &[(&str, &str, &str)] = &[
    // The loop over ("font_heading", "font_body").
    ("services/fonts.rs", "key", "font_heading"),
    // This module's own tests, looping over noisy keys.
    ("repo/backups.rs", "key", "backup_keep"),
];

fn classified(key: &str) -> bool {
    if CONTENT_KEYS.iter().any(|c| key.starts_with(c)) {
        return true;
    }
    NOISY_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `"key"` literals: the text between the first pair of quotes after `from`.
fn first_literal(text: &str) -> Option<&str> {
    let start = text.find('"')? + 1;
    let len = text[start..].find('"')?;
    Some(&text[start..start + len])
}

#[test]
fn every_written_setting_key_is_classified() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);

    // `const NAME: &str = "literal";` anywhere in src/, to resolve the
    // names passed to settings::set/delete.
    let mut consts: std::collections::HashMap<String, String> = Default::default();
    let mut texts = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        for line in text.lines() {
            let line = line.trim().trim_start_matches("pub ");
            if let Some(rest) = line.strip_prefix("const ")
                && let Some((name, value)) = rest.split_once(": &str = ")
                && let Some(value) = first_literal(value)
            {
                consts.insert(name.to_string(), value.to_string());
            }
        }
        texts.push((
            file.strip_prefix(&root).unwrap().display().to_string(),
            text,
        ));
    }

    // The key argument of every settings::set / settings::delete call: a
    // literal, or a constant resolved above. Anything else is a failure,
    // so a key built another way cannot slip past unclassified.
    let mut keys: Vec<(String, String)> = Vec::new();
    for (name, text) in &texts {
        let mut rest = text.as_str();
        while let Some(at) = ["settings::set(", "settings::delete("]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| i + p.len()))
            .min()
        {
            let call = &rest[at..];
            let end = call.find(").await").unwrap_or(call.len());
            if let Some((_, second)) = call[..end].split_once(", ") {
                let arg = second.split(',').next().unwrap().trim();
                if arg.starts_with('"') {
                    keys.push((name.clone(), first_literal(arg).unwrap().to_string()));
                } else if let Some(value) = consts.get(arg) {
                    keys.push((name.clone(), value.clone()));
                } else if arg.starts_with("&options_setting(") {
                    keys.push((name.clone(), "theme_options.<name>".to_string()));
                } else if let Some((_, _, key)) = DYNAMIC
                    .iter()
                    .find(|(file, var, _)| name == file && arg == *var)
                {
                    keys.push((name.clone(), (*key).to_string()));
                } else if !arg.is_empty() {
                    keys.push((name.clone(), format!("<{arg}>")));
                }
            }
            rest = &rest[at..];
        }
    }

    // The scan must really see keys (a broken scan would pass vacuously).
    assert!(
        keys.iter().any(|(_, k)| k == "site_title")
            && keys.iter().any(|(_, k)| k == "storage_snapshot"),
        "the scan found no known keys: {keys:?}"
    );
    let unclassified: Vec<_> = keys
        .iter()
        .filter(|(file, key)| {
            // Test fixtures write invalid values on purpose.
            !classified(key) && !(file.ends_with("settings.rs") && key == "nope")
        })
        .collect();
    assert!(
        unclassified.is_empty(),
        "setting keys not classified for the backup counter (add them to CONTENT_KEYS, or \
         to the noisy list and the settings triggers): {unclassified:?}"
    );
}
