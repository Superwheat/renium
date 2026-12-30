#!/bin/sh
# pack-tests.sh BUILT.JSON ARCHIVE: what tools/renium/tests/compiled.mjs needs to
# run the tests on another machine, packed from the place they were compiled in.
# BUILT.JSON is what cargo said about that build.
set -eu
jq -s --arg here "$PWD/" '
  def path: ltrimstr($here);
  {
    tests: [.[] | select(.executable != null and .profile.test).executable | path],
    renium: ([.[] | select(.executable != null and .target.name == "renium" and (.profile.test | not)).executable] | last | path),
    built: ([.[] | select(.reason == "build-script-executed").out_dir | select(test("/build/renium-[0-9a-f]+/out$"))] | last | path)
  }' "$1" > tests.json
renium=$(jq -r .renium tests.json)
{
  echo tests.json
  echo "$renium"
  for program in $(jq -r '.tests[]' tests.json); do
    echo "$program"
    [ ! -e "${program%.exe}.pdb" ] || echo "${program%.exe}.pdb"
  done
  find "$(jq -r .built tests.json)" -type f \( -name '*.exe' -o -name '*.dll' -o -name '*.dylib' -o -name 'renium-*' ! -name '*.*' \)
} > packed.txt
case $2 in
  *.xz) tar -cf - -T packed.txt | xz -T0 -1 > "$2" ;;
  *) tar -cf - -T packed.txt | zstd -q -f -T0 -3 -o "$2" ;;
esac
