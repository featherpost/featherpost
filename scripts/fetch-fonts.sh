#!/bin/sh
# Fetch the app fonts from Fontsource into assets/fonts/<family-id>/.
# Rerunnable: the output directory is rebuilt from the pinned packages.
#   usage: scripts/fetch-fonts.sh
set -eu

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

rm -rf "$out"
mkdir -p "$out"
echo "$FAMILIES" | while read -r id version faces; do
    [ -n "$id" ] || continue
    dir="$work/$id"
    mkdir -p "$dir" "$out/$id"
    (cd "$dir" && npm pack --silent "@fontsource/$id@$version" >/dev/null && tar -xzf ./*.tgz)
    for face in $faces; do
        weight=${face%%:*}
        style=${face##*:}
        for subset in $SUBSETS; do
            file="$id-$subset-$weight-$style.woff2"
            if [ -f "$dir/package/files/$file" ]; then
                cp "$dir/package/files/$file" "$out/$id/$file"
            else
                echo "missing: $file" >&2
            fi
        done
    done
    cp "$dir/package/LICENSE" "$out/$id/OFL.txt"
    echo "$id $version ok"
done
