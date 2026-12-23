#!/bin/sh
# Runs the tests of every package, or of the ones named: scripts/test.sh src model
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH" BLOOD_DEV_JIT=0
[ $# -gt 0 ] || set -- $(ls pkg)
failed=""
for name in "$@"; do
	[ -f "pkg/$name/package.blood" ] || continue
	echo "== $name"
	blood test "pkg/$name" || failed="$failed $name"
done
[ -z "$failed" ] || {
	echo "failed:$failed" >&2
	exit 1
}
