#!/bin/sh
# Builds target/release/napkin. Needs Blood (blood-lang.org) and a C++ compiler.
#
# The first run downloads the prebuilt Skia libraries (about 20 MB) to ~/.cache/napkin-build.
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
if ! command -v blood >/dev/null; then
	echo "error: Blood is not installed. See https://blood-lang.org" >&2
	exit 1
fi
lib=pkg/sk/lib/libnkskia.a
if [ ! -s "$lib" ] || [ pkg/sk/native/nk_skia.cpp -nt "$lib" ]; then
	pkg/sk/native/build.sh
fi
mkdir -p target/release
[ -d .blood/pkgs ] || blood pkg fetch
blood build --release pkg/napkin -o target/release/napkin
