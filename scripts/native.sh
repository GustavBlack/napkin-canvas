#!/bin/sh
# Builds the C++ wrapper of Skia when it is missing or older than its source, as it is after a merge.
set -eu
cd "$(dirname "$0")/.."
lib=pkg/sk/lib/libnkskia.a
if [ ! -s "$lib" ] || [ -n "$(find pkg/sk/native -newer "$lib" -type f)" ]; then
	pkg/sk/native/build.sh
fi
