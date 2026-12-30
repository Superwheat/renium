#!/bin/sh
# On a Mac: macos-parts.sh FOLDER makes there what only Apple's tools make of a
# build, for cargo-macos.sh: the programs of build.rs and the C libraries of the
# crates, for both kinds of Mac.
set -eu
mkdir -p "$1"
parts=$(cd "$1" && pwd)
cd "$(dirname "$0")/renium"

# All build scripts run. The compiler for Renium itself, which takes minutes and
# gigabytes, does not: cargo ends there.
cat > "$parts/rustc" <<'EOF'
#!/bin/sh
case " $* " in *" --crate-name renium "*) exit 1 ;; esac
exec "$@"
EOF
chmod +x "$parts/rustc"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  RUSTC_WORKSPACE_WRAPPER="$parts/rustc" cargo check --locked --profile fast --target "$target" \
    --message-format=json-render-diagnostics > "$parts/built.json" || true
  native="$parts/native/$target"
  libraries="$parts/lib/$target"
  rm -rf "$native" "$libraries"
  mkdir -p "$native" "$libraries"
  jq -r 'select(.reason == "build-script-executed").out_dir' "$parts/built.json" |
    while read -r out; do
      case $out in
        */build/renium-[0-9a-f]*) find "$out" -type f ! -name '.*' ! -name '*.rs' -exec cp {} "$native" \; ;;
        *) find "$out" -name '*.a' -exec cp -n {} "$libraries" \; ;;
      esac
    done
  [ -s "$native/renium-studio-helper.dylib" ]
done
rm "$parts/rustc" "$parts/built.json"
