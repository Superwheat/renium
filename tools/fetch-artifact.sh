#!/bin/sh
# fetch-artifact.sh NAME
# Downloads an artifact of this workflow run and unpacks it here, with GH_TOKEN.
# actions/download-artifact gives up when GitHub does not answer for half a
# minute, which happens on the network of the maintainer's Mac.
set -eu
fetch() {
  printf 'Authorization: Bearer %s\n' "$GH_TOKEN" | curl -fsSL -H @- --connect-timeout 20 --speed-limit 1000 --speed-time 30 --retry 30 --retry-delay 5 --retry-all-errors --retry-max-time 900 "$@"
}
archive=$(mktemp -d)
trap 'rm -rf "$archive"' EXIT
fetch -o "$archive/list.json" "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/artifacts?name=$1"
fetch -o "$archive/artifact.zip" "$(jq -er '.artifacts | max_by(.created_at).archive_download_url' "$archive/list.json")"
unzip -q -o "$archive/artifact.zip"
