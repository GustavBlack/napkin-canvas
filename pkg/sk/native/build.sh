#!/bin/sh
# Builds pkg/sk/lib: the prebuilt Skia m157 libraries of rust-skia 0.157.0 and the C wrapper.
# Set NAPKIN_CACHE to share downloads between checkouts.
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
lib="$here/../lib"
cache="${NAPKIN_CACHE:-$HOME/.cache/napkin-build}"
tag=0.157.0
skia_tag=m157.2
hb=14.5.1

case "$(uname -sm)" in
  "Darwin arm64") target=aarch64-apple-darwin; features=ganesh-jpegd-jpege-metal-pdf-textlayout ;;
  "Linux x86_64") target=x86_64-unknown-linux-gnu; features=jpegd-jpege-pdf-textlayout ;;
  "Linux aarch64") target=aarch64-unknown-linux-gnu; features=jpegd-jpege-pdf-textlayout ;;
  *) echo "no prebuilt Skia for $(uname -sm)" >&2; exit 1 ;;
esac
name="skia-binaries-30669978c3f39a73e8a7-$target-$features.tar.gz"
mkdir -p "$cache" "$lib"

get() { # url file
  [ -s "$2" ] && return 0
  curl -fsSL --retry 3 -o "$2.part" "$1" && mv "$2.part" "$2"
}
get "https://github.com/rust-skia/skia-binaries/releases/download/$tag/$name" "$cache/$name"
if [ ! -s "$cache/skia-$skia_tag/include/core/SkCanvas.h" ]; then
  rm -rf "$cache/skia-$skia_tag"
  git clone -q --depth 1 --filter=blob:none --sparse --branch "$skia_tag" https://github.com/rust-skia/skia "$cache/skia-$skia_tag"
  git -C "$cache/skia-$skia_tag" sparse-checkout set include modules/skunicode/include modules/skcms src/base src/core src/shaders
fi
[ -d "$cache/skia-$skia_tag/src/shaders" ] || git -C "$cache/skia-$skia_tag" sparse-checkout add src/shaders
if [ ! -s "$cache/harfbuzz-$hb/hb.h" ]; then
  get "https://github.com/harfbuzz/harfbuzz/releases/download/$hb/harfbuzz-$hb.tar.xz" "$cache/harfbuzz-$hb.tar.xz"
  mkdir -p "$cache/harfbuzz-$hb"
  tar xJf "$cache/harfbuzz-$hb.tar.xz" -C "$cache/harfbuzz-$hb" --strip-components=2 "harfbuzz-$hb/src/hb.h" "harfbuzz-$hb/src/hb-*.h" 2>/dev/null ||
    tar xJf "$cache/harfbuzz-$hb.tar.xz" -C "$cache/harfbuzz-$hb" --strip-components=2 --wildcards "harfbuzz-$hb/src/hb*.h"
fi

if [ ! -s "$lib/libskia.a" ]; then
  tmp=$(mktemp -d "$lib/.unpack.XXXXXX")
  tar xzf "$cache/$name" -C "$tmp"
  find "$tmp" -name 'libsk*.a' ! -name 'libskia-bindings.a' -exec mv -f {} "$lib/" \;
  rm -rf "$tmp"
fi

flags="-std=c++20 -O2 -DNDEBUG -fvisibility=hidden -fno-rtti -Wall"
[ "$(uname -s)" = Darwin ] && flags="$flags -DSK_GANESH -DSK_METAL -mmacosx-version-min=15.0"
# shellcheck disable=SC2086
${CXX:-clang++} $flags -I"$cache/skia-$skia_tag" -I"$cache/harfbuzz-$hb" -c "$here/nk_skia.cpp" -o "$lib/nk_skia.o"
rm -f "$lib/libnkskia.a"
ar rcs "$lib/libnkskia.a" "$lib/nk_skia.o"
rm -f "$lib/nk_skia.o"
