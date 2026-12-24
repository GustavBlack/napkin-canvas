#!/bin/sh
# Runs the tests of every package, or of the ones named: scripts/test.sh src model
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH" BLOOD_DEV_JIT=0
scripts/native.sh
[ $# -gt 0 ] || set -- $(ls pkg)
failed=""
for name in "$@"; do
	ls "pkg/$name"/*_tests.blood >/dev/null 2>&1 || continue
	echo "== $name"
	blood test "pkg/$name" || failed="$failed $name"
done
[ -z "$failed" ] || {
	echo "failed:$failed" >&2
	exit 1
}
