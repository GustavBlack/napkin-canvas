#!/bin/sh
# `napkin serve` ends in order on SIGTERM, as Docker and systemd send it: exit code 0, and what was
# changed just before is on disk. Needs target/release/napkin: scripts/build.sh
set -eu
cd "$(dirname "$0")/.."
port="${1:-4419}"
dir=$(mktemp -d)
pid=""
trap '[ -z "$pid" ] || kill -9 "$pid" 2>/dev/null || true; rm -rf "$dir"' EXIT
call() { curl -fsS -X POST -H 'Content-Type: application/json' -d "$2" "http://127.0.0.1:$port/api/$1"; }
for round in 1 2 3 4; do
	mkdir -p "$dir/$round"
	NAPKIN_HOME="$dir/home" target/release/napkin serve "$dir/$round" --port "$port" >"$dir/log" 2>&1 &
	pid=$!
	for _ in $(seq 100); do
		curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1 && break
		sleep 0.1
	done
	if [ "$round" -gt 1 ]; then
		call artboard.create '{"title":"Last","body":"<h1>The last change</h1>"}' >/dev/null
	fi
	if [ "$round" -gt 2 ]; then
		call artboard.shot '{"cardId":"1A","scale":0.5}' >/dev/null
	fi
	kill -TERM "$pid"
	code=0
	wait "$pid" || code=$?
	pid=""
	if [ "$code" != 0 ] || { [ "$round" -gt 1 ] && ! grep -rqs "Last" "$dir/$round/.canvas-data"; }; then
		echo "round $round: exit code $code, or the last change is not on disk" >&2
		cat "$dir/log" >&2
		exit 1
	fi
done
echo "ok: stops in order"
