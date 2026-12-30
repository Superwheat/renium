#!/bin/sh
# Builds for a Mac on Linux: cargo-macos.sh PARTS TARGET CARGO-ARGUMENTS...
# PARTS is what macos-parts.sh made on a Mac. In place of Apple's compiler and
# linker stand scripts that take its C libraries and name the system's.
set -eu
parts=$(cd "$1" && pwd)
target=$2
command=$3
shift 3

for llvm in /usr/lib/llvm-*/bin; do
  [ ! -x "$llvm/ld64.lld" ] || PATH="$llvm:$PATH"
done
export PATH

tools="$parts/tools/$target"
mkdir -p "$tools/sdk"
echo | clang "--target=$target" -x c -c - -o "$tools/empty.o"

# An object only has to exist, for the finished library takes its place.
cat > "$tools/cc" <<EOF
#!/bin/sh
out= last= object=
for argument; do
  [ "\$last" != -o ] || out=\$argument
  [ "\$argument" != -c ] || object=1
  last=\$argument
done
[ -n "\$object" ] || exec clang --target=$target "\$@"
exec cp "$tools/empty.o" "\$out"
EOF

cat > "$tools/ar" <<EOF
#!/bin/sh
for argument; do
  case \$argument in *.a) exec cp "$parts/lib/$target/\${argument##*/}" "\$argument" ;; esac
done
EOF

# rustc knows by its name what to tell it. What the program takes from the system
# is looked up when it starts, so the
# linker needs the names of the libraries and nothing else.
cat > "$tools/clang" <<EOF
#!/bin/sh
sdk="$tools/sdk"
name() {
  [ -e "\$1" ] || {
    mkdir -p "\${1%/*}"
    printf -- "--- !tapi-tbd\ntbd-version: 4\ntargets: [ x86_64-macos, arm64-macos ]\ninstall-name: '%s'\n...\n" "\$2" > "\$1.\$\$"
    mv "\$1.\$\$" "\$1"
  }
}
name "\$sdk/usr/lib/libSystem.tbd" /usr/lib/libSystem.B.dylib
last=
for argument; do
  case \$last\$argument in
    -framework?*) name "\$sdk/System/Library/Frameworks/\$argument.framework/\$argument.tbd" "/System/Library/Frameworks/\$argument.framework/Versions/A/\$argument" ;;
    -lc++) name "\$sdk/usr/lib/libc++.tbd" /usr/lib/libc++.1.dylib ;;
    -liconv) name "\$sdk/usr/lib/libiconv.tbd" /usr/lib/libiconv.2.dylib ;;
    -lSystem | -lc | -lm | -ldl | -lpthread | -lproc) name "\$sdk/usr/lib/lib\${argument#-l}.tbd" /usr/lib/libSystem.B.dylib ;;
    -l*) name "\$sdk/usr/lib/lib\${argument#-l}.tbd" "/usr/lib/lib\${argument#-l}.dylib" ;;
  esac
  last=
  [ "\$argument" != -framework ] || last=-framework
done
exec clang --target=$target -mlinker-version=1053 "--ld-path=\$(command -v ld64.lld)" -isysroot "\$sdk" "\$@" -Wl,-undefined,dynamic_lookup
EOF
chmod +x "$tools/cc" "$tools/ar" "$tools/clang"

suffix=$(printf %s "$target" | tr - _)
export "CC_$suffix=$tools/cc" "CXX_$suffix=$tools/cc" "AR_$suffix=$tools/ar" "RANLIB_$suffix=true" \
  "CARGO_TARGET_$(printf %s "$suffix" | tr '[:lower:]' '[:upper:]')_LINKER=$tools/clang" \
  "SDKROOT=$tools/sdk" "RENIUM_MACOS_PARTS=$parts/native"
exec cargo "$command" --target "$target" "$@"
