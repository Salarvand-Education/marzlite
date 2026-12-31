#!/usr/bin/env bash
# Refill assets/ from one of:
#   update-assets.sh --from-source <Marzban checkout>   build the frontend with npm (needs node + npm)
#   update-assets.sh --from-build  <build dir>          copy an existing app/dashboard/build
# Then precompress text files and write MANIFEST.sha256.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
mode=${1:-} src=${2:-}
[[ -n $src && ( $mode == --from-source || $mode == --from-build ) ]] || { sed -n '2,5p' "$0"; exit 2; }
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
if [[ $mode == --from-source ]]; then
  dash=$(cd "$src/app/dashboard" && pwd)
  ( cd "$dash" && npm ci --no-audit --no-fund && VITE_BASE_API="${VITE_BASE_API:-/api/}" npx vite build --outDir "$tmp/build" --assetsDir statics )
else
  cp -R "$src" "$tmp/build"
fi
b=$tmp/build
# Refuse a partial or foreign build.
[[ -f $b/index.html ]] || { echo "no index.html in $b" >&2; exit 1; }
for ref in $(grep -oE '/statics/[^"]+' "$b/index.html"); do
  [[ -f $b$ref ]] || { echo "index.html points to a missing file: $ref" >&2; exit 1; }
done
ls "$b"/statics/locales/*.json >/dev/null
cp "$b/index.html" "$b/404.html"
find "$b" -name '*.gz' -delete
find "$b" -type f \( -name '*.js' -o -name '*.css' -o -name '*.html' -o -name '*.json' -o -name '*.svg' \) -size +1k -exec gzip -9 -n -k {} +
rm -rf "$here/assets"; cp -R "$b" "$here/assets"
( cd "$here/assets" && find . -type f ! -name '*.gz' -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) > "$here/MANIFEST.sha256"
echo "assets updated: $(find "$here/assets" -type f | wc -l) files, $(du -sh "$here/assets" | cut -f1)"
