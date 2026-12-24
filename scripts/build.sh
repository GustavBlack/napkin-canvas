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
scripts/native.sh
mkdir -p target/release
# Fetched packages are kept by their hash.
for hash in $(sed -n 's/.*hash: "blake3:\([0-9a-f]*\)".*/\1/p' package.lock); do
	[ -d ".blood/pkgs/$hash" ] || {
		blood pkg fetch
		break
	}
done
blood build --release pkg/napkin -o target/release/napkin
