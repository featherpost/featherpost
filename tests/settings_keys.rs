//! Every setting key the code writes is classified: it either counts as a
//! content change for the backup counter (a trigger in
//! `migrations/0012_backups.sql` bumps it) or it is one of the noisy keys
//! the triggers skip. A new key fails this test until it is added to one of
//! the two lists below, and, when noisy, to the triggers' `WHEN` clause.

use std::fs;
use std::path::Path;

/// Keys (or prefixes) whose change must count. `update_check` is not here:
/// the triggers skip every `update_*` key.
const CONTENT_KEYS: &[&str] = &[
    "site_title",
    "site_description",
    "site_language",
    "site_timezone",
    "site_cover_position",
    "active_theme",
    // Rises only when somebody opens the store after a new publish.
    "theme_store_sequence",
    "font_",
    "alert_email_",
    "alert_telegram_",
    // Built with `format!("theme_options.{name}")` in services::themes.
    "theme_options.",
];

/// Calls whose key is a variable: (file, argument, a key it takes).
/// Listed by hand; any other variable key fails the test.
const DYNAMIC: &[(&str, &str, &str)] = &[
    // The loop over ("font_heading", "font_body").
    ("services/fonts.rs", "key", "font_heading"),
    // This module's own tests, looping over noisy keys.
    ("repo/backups.rs", "key", "backup_keep"),
    // The flag a backup alert sets with its notification
    // (backup_stale_notified or backup_unset_notified).
    ("services/backup/alerts.rs", "key", "backup_stale_notified"),
    // The backup job's tests, setting backup keys.
    ("jobs/backup.rs", "key", "backup_last_scheduled_at"),
    // The reset's tests, setting keys it clears and keys it keeps.
    ("repo/site_reset.rs", "key", "site_description"),
];

/// Written by a test on purpose with an invalid value.
const TEST_ONLY: &[(&str, &str)] = &[
    ("repo/settings.rs", "nope"),
    // Looks like a font key to a careless prefix match; the reset keeps it.
    ("repo/site_reset.rs", "fontXbody"),
];

/// The noisy keys, read from the settings triggers in the migration so the
/// two cannot drift: `(exact keys, prefixes)`.
fn noisy_from_migration() -> (Vec<String>, Vec<String>) {
    let sql = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations/0012_backups.sql"),
    )
    .unwrap();
    let mut found: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for line in sql
        .lines()
        .filter(|l| l.starts_with("WHEN ") && l.contains(".key"))
    {
        let (mut exact, mut prefixes) = (Vec::new(), Vec::new());
        for (i, part) in line.split('\'').enumerate() {
            if i % 2 == 0 {
                continue;
            }
            match part.strip_suffix('%') {
                Some(prefix) => prefixes.push(prefix.to_string()),
                None => exact.push(part.to_string()),
            }
        }
        found.push((exact, prefixes));
    }
    assert_eq!(
        found.len(),
        3,
        "expected one WHEN clause per settings trigger"
    );
    assert!(
        found.iter().all(|f| f == &found[0]),
        "the settings triggers disagree on the noisy keys"
    );
    found.remove(0)
}

fn is_noisy(key: &str, noisy: &(Vec<String>, Vec<String>)) -> bool {
    noisy.0.iter().any(|k| k == key) || noisy.1.iter().any(|p| key.starts_with(p.as_str()))
}

fn is_content(key: &str) -> bool {
    CONTENT_KEYS.iter().any(|c| key.starts_with(c))
}

/// The arguments of a call whose text starts just after its `(`: split at
/// the top-level commas up to the matching `)`, each trimmed.
fn call_args(text: &str) -> Vec<String> {
    let (mut depth, mut in_str, mut prev) = (0_i32, false, ' ');
    let (mut args, mut current) = (Vec::new(), String::new());
    for c in text.chars() {
        if in_str {
            if c == '"' && prev != '\\' {
                in_str = false;
            }
        } else {
            match c {
                '"' => in_str = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => break,
                ')' | ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    args.push(std::mem::take(&mut current).trim().to_string());
                    prev = c;
                    continue;
                }
                _ => {}
            }
        }
        current.push(c);
        prev = c;
    }
    let last = current.trim();
    if !last.is_empty() {
        args.push(last.to_string());
    }
    args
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
    // literal, or a constant resolved above. Any other form is reported as
    // unclassified, so a key built another way cannot slip past.
    //
    // Limits (not scanned): a function imported by name (`use ...::set;`
    // then `set(..)`), and raw SQL that writes `settings` (for instance the
    // test fixture in src/services/settings.rs). Triggers still count both.
    let mut keys: Vec<(String, String)> = Vec::new();
    for (name, text) in &texts {
        let mut rest = text.as_str();
        while let Some(at) = ["settings::set(", "settings::delete("]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| i + p.len()))
            .min()
        {
            let args = call_args(&rest[at..]);
            // Arguments are split on commas and trimmed, so a call that
            // rustfmt wrapped over several lines reads the same.
            if let Some(arg) = args.get(1) {
                if arg.starts_with('"') {
                    keys.push((name.clone(), first_literal(arg).unwrap().to_string()));
                } else if let Some(value) = consts.get(arg.as_str()) {
                    keys.push((name.clone(), value.clone()));
                } else if arg.starts_with("&options_setting(") {
                    keys.push((name.clone(), "theme_options.<name>".to_string()));
                } else if let Some((_, _, key)) = DYNAMIC
                    .iter()
                    .find(|(file, var, _)| name == file && arg == var)
                {
                    keys.push((name.clone(), (*key).to_string()));
                } else {
                    keys.push((name.clone(), format!("<{arg}>")));
                }
            } else {
                keys.push((
                    name.clone(),
                    format!("<call with {} arguments>", args.len()),
                ));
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
    let noisy = noisy_from_migration();
    for key in CONTENT_KEYS {
        assert!(
            !is_noisy(key, &noisy),
            "{key} is listed as content but the triggers skip it"
        );
    }
    let unclassified: Vec<_> = keys
        .iter()
        .filter(|(file, key)| {
            !(is_content(key)
                || is_noisy(key, &noisy)
                || TEST_ONLY.contains(&(file.as_str(), key.as_str())))
        })
        .collect();
    assert!(
        unclassified.is_empty(),
        "setting keys not classified for the backup counter (add them to CONTENT_KEYS, or \
         to the settings triggers' WHEN clause): {unclassified:?}"
    );
}
