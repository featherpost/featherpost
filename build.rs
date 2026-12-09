//! Copies the editor bundle (built by `npm --prefix web run build`) into
//! `OUT_DIR` so it can be embedded. Without Node the build still works: a
//! stub that says the bundle is missing is embedded instead.

use std::env;
use std::fs;
use std::path::Path;

const FILES: [&str; 3] = ["admin.js", "editor.js", "editor.css"];

fn main() {
    let out = Path::new(&env::var("OUT_DIR").expect("OUT_DIR")).join("web");
    fs::create_dir_all(&out).expect("create OUT_DIR/web");
    for file in FILES {
        let source = format!("web/dist/{file}");
        println!("cargo:rerun-if-changed={source}");
        let target = out.join(file);
        if fs::copy(&source, &target).is_err() {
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
    }
}
