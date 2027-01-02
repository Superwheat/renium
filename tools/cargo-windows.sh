#!/bin/sh
# Builds for Windows on Linux: cargo-windows.sh TARGET CARGO-ARGUMENTS...
# clang compiles against Microsoft's headers and libraries, which cargo-xwin
# downloads once into XWIN_CACHE_DIR.
set -eu
target=$1
command=$2
shift 2

export XWIN_ACCEPT_LICENSE=1 XWIN_ARCH=x86_64,aarch64
export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-$HOME/.cache/cargo-xwin}"
sdk="$XWIN_CACHE_DIR/xwin"
[ -e "$sdk/DONE" ] || cargo xwin cache xwin >&2

for tools in /usr/lib/llvm-*/bin; do
  [ ! -x "$tools/clang-cl" ] || PATH="$tools:$PATH"
done
export PATH

arch=${target%%-*}
export INCLUDE="$sdk/crt/include;$sdk/sdk/include/ucrt;$sdk/sdk/include/um;$sdk/sdk/include/shared;$sdk/sdk/include/winrt"
export LIB="$sdk/crt/lib/$arch;$sdk/sdk/lib/um/$arch;$sdk/sdk/lib/ucrt/$arch"
suffix=$(printf %s "$target" | tr - _)
flags="--target=$target -Wno-everything -fuse-ld=lld-link"
# clang-cl names the exception type of Microsoft's headers without the underscore,
# and does not know the flag that .cargo/config.toml has for ARM processors.
export "CC_$suffix=clang-cl" "CXX_$suffix=clang-cl" "AR_$suffix=llvm-lib" \
  "CFLAGS_$suffix=$flags" "CXXFLAGS_$suffix=$flags /EHsc -D_ThrowInfo=ThrowInfo /clang:-ffp-contract=off"
export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static -C linker=lld-link -C linker-flavor=lld-link"
exec cargo "$command" --target "$target" "$@"
