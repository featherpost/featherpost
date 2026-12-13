//! Copies the admin bundles (built by `npm --prefix web run build`) into
//! `OUT_DIR` so they can be embedded. Without Node the build still works: a
//! stub that says the bundle is missing is embedded instead.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const FILES: [&str; 4] = ["admin.js", "editor.js", "editor.css", "import.js"];

fn main() {
    // Set for release builds (the Dockerfile): a missing bundle stops the
    // build instead of shipping the stub.
    println!("cargo:rerun-if-env-changed=FPOST_REQUIRE_WEB_BUNDLE");
    let required = env::var_os("FPOST_REQUIRE_WEB_BUNDLE").is_some_and(|v| v == "1");
    let out = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("web");
    fs::create_dir_all(&out).expect("create OUT_DIR/web");
    for file in FILES {
        let source = format!("web/dist/{file}");
        println!("cargo:rerun-if-changed={source}");
        let target = out.join(file);
        match fs::copy(&source, &target) {
            Ok(_) => {}
            // Not built (no Node): embed a stub that says so.
            Err(err) if err.kind() == ErrorKind::NotFound && required => {
                panic!("web/dist/{file} missing and FPOST_REQUIRE_WEB_BUNDLE=1");
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                println!(
                    "cargo:warning=web/dist/{file} missing; run npm --prefix web ci && npm --prefix web run build"
                );
                let stub = if file.ends_with(".js") {
                    "console.warn(\"Featherpost: editor bundle not built\")"
                } else {
                    ""
                };
                fs::write(&target, stub).expect("write stub");
            }
            // A bundle that exists but cannot be read must not be replaced
            // by the stub silently.
            Err(err) => panic!("cannot copy {source} to {}: {err}", target.display()),
        }
    }
}
