#!/bin/sh
# Fetch the app fonts from Fontsource into assets/fonts/<family-id>/.
# Rerunnable: the output directory is rebuilt from the pinned packages, and
# replaced only when every face was found and every file matches
# assets/fonts/SHA256SUMS (a changed package stops the script).
#   usage: scripts/fetch-fonts.sh                 fetch and verify
#          scripts/fetch-fonts.sh --update-sums   after changing a version:
#                                                 write new sums (review them)
set -eu

update_sums=false
case "${1:-}" in
    "") ;;
    --update-sums) update_sums=true ;;
    *) echo "usage: $0 [--update-sums]" >&2; exit 2 ;;
esac

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/assets/fonts"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# id version "weight:style ..."   (subsets: latin, latin-ext, vietnamese)
FAMILIES='
literata 5.3.1 400:normal 400:italic 600:normal 700:normal
be-vietnam-pro 5.3.1 400:normal 500:normal 600:normal 700:normal
lora 5.3.1 400:normal 400:italic 700:normal
noto-serif 5.3.1 400:normal 400:italic 700:normal
inter 5.3.1 400:normal 400:italic 700:normal
source-serif-4 5.3.2 400:normal 400:italic 700:normal
merriweather 5.3.1 400:normal 400:italic 700:normal
playfair-display 5.3.1 400:normal 700:normal
montserrat 5.3.1 400:normal 400:italic 700:normal
nunito 5.3.1 400:normal 400:italic 700:normal
'
SUBSETS="latin latin-ext vietnamese"

new="$work/out"
mkdir -p "$new"
echo "$FAMILIES" | while read -r id version faces; do
    [ -n "$id" ] || continue
    dir="$work/$id"
    mkdir -p "$dir" "$new/$id"
    (cd "$dir" && npm pack --silent "@fontsource/$id@$version" >/dev/null && tar -xzf ./*.tgz)
    for face in $faces; do
        weight=${face%%:*}
        style=${face##*:}
        for subset in $SUBSETS; do
            file="$id-$subset-$weight-$style.woff2"
            if [ -f "$dir/package/files/$file" ]; then
                cp "$dir/package/files/$file" "$new/$id/$file"
            else
                echo "missing: $file (in @fontsource/$id@$version)" >&2
                exit 1
            fi
        done
    done
    cp "$dir/package/LICENSE" "$new/$id/OFL.txt"
    echo "$id $version fetched"
done

sums() {
    (cd "$1" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort |
        xargs shasum -a 256)
}
if $update_sums; then
    sums "$new" >"$new/SHA256SUMS"
    echo "new sums written; review the diff of assets/fonts/SHA256SUMS"
else
    sums "$new" >"$work/got"
    if ! cmp -s "$work/got" "$out/SHA256SUMS"; then
        echo "the fetched files differ from assets/fonts/SHA256SUMS:" >&2
        diff "$out/SHA256SUMS" "$work/got" >&2 || true
        exit 1
    fi
    cp "$out/SHA256SUMS" "$new/SHA256SUMS"
fi
rm -rf "$out"
mv "$new" "$out"
echo "assets/fonts is up to date"
