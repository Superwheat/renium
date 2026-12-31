#!/usr/bin/env bash
# Renews Renium's list of Roblox's classes, properties, methods and enums from
# the Studio in FOLDER, the one that holds ReflectionMetadata.xml:
#   tools/renew-classes.sh FOLDER
# It needs rbx, cargo and node, and a signed-in Studio of that version: that one
# saves a place with one instance of each class, which has the defaults.
set -euo pipefail

studio=$(cd "$1" && pwd)
metadata=$studio/ReflectionMetadata.xml
[ -f "$metadata" ] || { echo "$metadata is missing" >&2; exit 1; }
tools=$(cd "$(dirname "$0")" && pwd)
rbx_dom=$tools/vendor/rbx-dom
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

curl -fsS --compressed -o "$work/dump.json" \
  "https://setup.rbxcdn.com/$(basename "$studio")-Full-API-Dump.json"

reflector() { cargo run --locked --manifest-path "$rbx_dom/Cargo.toml" -p rbx_reflector -- "$@"; }
reflector defaults-place "$work/dump.json" "$work/defaults.rbxlx"
version=$(
  cd "$work"
  rbx init . >&2
  rbx so --headless defaults.rbxlx >&2
  rbx l 'return version()'
  rbx save >&2
  rbx sx --terminate >&2
)
reflector generate --studio "$version" --api-dump "$work/dump.json" \
  --defaults-place "$work/defaults.rbxlx" --patches "$rbx_dom/patches" \
  "$rbx_dom/rbx_reflection_database/database.msgpack" \
  "$rbx_dom/rbx_dom_lua/src/database.json" \
  "$tools/renium/src/roblox/members.txt"
node "$tools/renium-vscode-extension/scripts/generate-properties-metadata.mjs" "$work/dump.json" "$metadata"
