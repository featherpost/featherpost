#!/bin/sh
# Which checks a pull request needs. Reads the changed paths on stdin, one per
# line, and prints `rust=true|false` and `web=true|false` for ci.yml.
# Anything not named here needs the Rust checks.
set -eu

rust=false
web=false
while IFS= read -r path; do
    case "$path" in
        web/* | .github/workflows/web.yml | .github/workflows/ci.yml) web=true ;;
    esac
    case "$path" in
        # Embedded in fpost-theme, its README.md included.
        crates/fp-theme-kit/starter/*) rust=true ;;
        # Embedded by src/render/doc.rs; a Rust test checks the font list.
        web/schema.json | web/src/editor.css) rust=true ;;
        docs/* | *.md | LICENSE-* | web/*) ;;
        .github/dependabot.yml) ;;
        .github/workflows/web.yml | .github/workflows/docker.yml | .github/workflows/release-image.yml) ;;
        *) rust=true ;;
    esac
done
echo "rust=$rust"
echo "web=$web"
