#!/bin/sh
# fetch-artifact.sh NAME
# Downloads an artifact of this workflow run and unpacks it here, with GH_TOKEN.
# For the maintainer's Mac: actions/download-artifact gives up when GitHub does
# not answer for half a minute, and one connection alone is slow there.
set -eu
end=$(($(date +%s) + 900))
fetch() {
  curl -fsS --connect-timeout 20 --speed-limit 1000 --speed-time 30 --retry 30 --retry-delay 5 --retry-all-errors --retry-max-time 240 "$@"
}
ask() {
  printf 'Authorization: Bearer %s\n' "$GH_TOKEN" | fetch -H @- "$@"
}
parts=$(mktemp -d)
trap 'rm -rf "$parts"' EXIT

until ask -o "$parts/told" "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/artifacts?name=$1"; do
  [ "$(date +%s)" -lt "$end" ] || exit 1
  sleep 5
done
jq -e '.artifacts | max_by(.created_at)' "$parts/told" > "$parts/artifact"
artifact=$(jq -r .archive_download_url "$parts/artifact")
step=$(($(jq .size_in_bytes "$parts/artifact") / 8 + 1))

# The address behind an artifact is good for ten minutes, so each attempt asks
# for a new one.
piece() {
  until url=$(ask -o /dev/null -w '%{redirect_url}' "$artifact") &&
    fetch -r $(($1 * step))-$(($1 * step + step - 1)) -o "$parts/$1" "$url"; do
    [ "$(date +%s)" -lt "$end" ] || return 1
    sleep 5
  done
}
downloads=
for part in 0 1 2 3 4 5 6 7; do
  piece $part &
  downloads="$downloads $!"
done
failed=
for download in $downloads; do
  wait "$download" || failed=1
done
[ -z "$failed" ]
cat "$parts"/[0-7] > "$parts/artifact.zip"
unzip -q -o "$parts/artifact.zip"
