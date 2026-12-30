#!/usr/bin/env bash
# Writes the signed update feed for the files in a folder. Installed servers and apps read it.
# Usage: tools/make-feed.sh VERSION FOLDER BASE_URL KEY.pem [NOTES]
set -euo pipefail
version=$1 dir=$2 base=$3 key=$4 notes=${5:-}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$dir"
for f in sonora-*; do
  jq -n --arg name "$f" --arg url "$base/$f" --arg sha256 "$(sha256sum "$f" | cut -d' ' -f1)" --argjson size "$(stat -c %s "$f")" \
    '{($name): {url: $url, sha256: $sha256, size: $size}}'
done | jq -cs --arg version "$version" --arg notes "$notes" --arg date "$(date -u +%F)" \
  '{version: $version, notes: $notes, date: $date, files: add}' > "$tmp/json"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$tmp/json" -out "$tmp/sig"
{ od -An -vtx1 "$tmp/sig" | tr -d " \n"; echo; cat "$tmp/json"; } > latest
