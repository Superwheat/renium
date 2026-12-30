#!/bin/sh
# fetch-artifact.sh NAME
# Downloads an artifact of this workflow run and unpacks it here, with GH_TOKEN.
# For the maintainer's Mac: actions/download-artifact gives up when GitHub does
# not answer for half a minute, and one connection alone is slow there.
set -eu
fetch() {
  curl -fsS --connect-timeout 20 --speed-limit 1000 --speed-time 30 --retry 30 --retry-delay 5 --retry-all-errors --retry-max-time 900 "$@"
}
ask() {
  printf 'Authorization: Bearer %s\n' "$GH_TOKEN" | fetch -H @- "$@"
}
parts=$(mktemp -d)
trap 'rm -rf "$parts"' EXIT
artifact=$(ask "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/artifacts?name=$1" | jq -er '.artifacts | max_by(.created_at).archive_download_url')
url=$(ask -o "$parts/none" -w '%{redirect_url}' "$artifact")
size=$(fetch -r 0-0 -o "$parts/none" -D - "$url" | tr -d '\r' | sed -n 's|^[Cc]ontent-[Rr]ange: bytes 0-0/||p')
step=$((size / 8 + 1))
downloads=
for part in 0 1 2 3 4 5 6 7; do
  fetch -r $((part * step))-$((part * step + step - 1)) -o "$parts/$part" "$url" &
  downloads="$downloads $!"
done
for download in $downloads; do
  wait "$download"
done
cat "$parts"/[0-7] > "$parts/artifact.zip"
unzip -q -o "$parts/artifact.zip"
